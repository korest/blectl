#[derive(Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Quit,
    Rescan,
    Connect(usize),
}

impl Choice {
    pub(super) fn parse(value: &str, count: usize) -> Option<Self> {
        match value {
            "q" => Some(Self::Quit),
            "r" => Some(Self::Rescan),
            n if n.bytes().all(|b| b.is_ascii_digit()) => {
                let number = n.parse().ok()?;
                (1..=count)
                    .contains(&number)
                    .then_some(Self::Connect(number))
            }
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Pending,
    Highlight(usize),
    Edited(String),
    Submit(Option<Choice>),
}

#[derive(Default)]
enum State {
    #[default]
    Ready,
    Escape,
    Arrow,
    Invalid,
}

#[derive(Default)]
pub(super) struct Selection {
    state: State,
    row: Option<usize>,
    typed: String,
}

impl Selection {
    pub(super) fn push(&mut self, byte: u8, count: usize) -> Event {
        use State::*;
        match (&self.state, byte) {
            (_, 4) => return Event::Submit(Some(Choice::Quit)),
            (_, b'\r' | b'\n') => {
                let input = std::mem::take(self);
                return Event::Submit(match (input.state, input.row) {
                    (Ready, Some(n)) => Some(Choice::Connect(n)),
                    (Ready, None) => Choice::parse(&input.typed, count),
                    _ => None,
                });
            }
            (Invalid, _) => return Event::Pending,
            (Ready, 0x1b) => self.state = Escape,
            (Escape, b'[' | b'O') => self.state = Arrow,
            (Arrow, b'A' | b'B') => {
                self.state = Ready;
                self.typed.clear();
                if count == 0 {
                    self.row = None;
                    return Event::Edited(String::new());
                }
                let next = match (byte, self.row) {
                    (b'A', Some(n)) if n > 1 => n - 1,
                    (b'A', _) => count,
                    (_, Some(n)) if n < count => n + 1,
                    _ => 1,
                };
                self.row = Some(next);
                return Event::Highlight(next);
            }
            (Ready, 8 | 127) => {
                self.row = None;
                self.typed.pop();
                return Event::Edited(self.typed.clone());
            }
            (Ready, b'0'..=b'9' | b'q' | b'r')
                if self.typed.is_empty()
                    || (byte.is_ascii_digit()
                        && self.typed.len() < 20
                        && self.typed.as_bytes()[0].is_ascii_digit()) =>
            {
                self.row = None;
                self.typed.push(byte as char);
                return Event::Edited(self.typed.clone());
            }
            _ => {
                // Never interpret the tail of an unknown escape sequence as a row.
                self.state = Invalid;
                return Event::Edited("Invalid input".into());
            }
        }
        Event::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::{Event::*, *};

    fn feed(selection: &mut Selection, keys: &[u8]) -> Event {
        keys.iter().fold(Pending, |_, &key| selection.push(key, 3))
    }

    #[test]
    fn arrows_wrap_and_enter_confirms_only_the_highlighted_row() {
        let mut s = Selection::default();
        assert_eq!(s.push(b'\n', 1), Submit(None));
        assert_eq!(feed(&mut s, b"\x1b["), Pending);
        assert_eq!(feed(&mut s, b"B"), Highlight(1));
        assert_eq!(feed(&mut s, b"\x1bOA"), Highlight(3));
        assert_eq!(feed(&mut s, b"\x1bOB"), Highlight(1));
        assert_eq!(feed(&mut s, b"\r"), Submit(Some(Choice::Connect(1))));
        assert_eq!(feed(&mut s, b"\x1b[A"), Highlight(3));
        assert_eq!(feed(&mut s, b"12\x7f\n"), Submit(Some(Choice::Connect(1))));
        assert_eq!(feed(&mut s, b"\x1b[Bq\n"), Submit(Some(Choice::Quit)));
        assert_eq!(feed(&mut s, b"\x1b[Br\n"), Submit(Some(Choice::Rescan)));
    }

    #[test]
    fn invalid_or_partial_keys_cannot_confirm_a_previous_row() {
        let mut s = Selection::default();
        let long = "0".repeat(21);
        for tail in ["\x1b", "\x1b[", "\x1b[C2", "x1", "1r", "q1", &long] {
            feed(&mut s, b"\x1b[B");
            feed(&mut s, tail.as_bytes());
            assert_eq!(s.push(b'\n', 3), Submit(None), "{tail:?}");
        }
        for &key in b"\x1b[A" {
            assert!(!matches!(s.push(key, 0), Highlight(_)));
        }
        assert_eq!(s.push(b'\n', 0), Submit(None));
        assert_eq!(feed(&mut s, b"\x1b[\x04"), Submit(Some(Choice::Quit)));
    }
}
