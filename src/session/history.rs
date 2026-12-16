use std::collections::VecDeque;

const LIMIT: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Event {
    Pending,
    Changed,
    Appended,
    Submit(String),
    InvalidUtf8,
    Eof,
}

#[derive(Default)]
enum Escape {
    #[default]
    None,
    Start,
    Arrow,
    Skip,
}

#[derive(Default)]
pub(super) struct History {
    entries: VecDeque<String>,
    // Zero is the draft. One is the most recent submission.
    depth: usize,
    draft: Vec<u8>,
    line: Vec<u8>,
    escape: Escape,
}

impl History {
    pub(super) fn bytes(&self) -> &[u8] {
        &self.line
    }

    pub(super) fn discard_draft(&mut self) {
        self.line.clear();
        self.draft.clear();
        self.depth = 0;
        self.escape = Escape::None;
    }

    fn recall(&mut self, older: bool) -> Event {
        if older {
            if self.depth == self.entries.len() {
                return Event::Pending;
            }
            if self.depth == 0 {
                self.draft = std::mem::take(&mut self.line);
            }
            self.depth += 1;
        } else if self.depth == 0 {
            return Event::Pending;
        } else {
            self.depth -= 1;
        }
        self.line = if self.depth == 0 {
            std::mem::take(&mut self.draft)
        } else {
            self.entries[self.entries.len() - self.depth]
                .as_bytes()
                .to_vec()
        };
        Event::Changed
    }

    fn submit(&mut self) -> Event {
        self.depth = 0;
        self.draft.clear();
        let Ok(line) = String::from_utf8(std::mem::take(&mut self.line)) else {
            return Event::InvalidUtf8;
        };
        if !line.trim().is_empty() && self.entries.back() != Some(&line) {
            if self.entries.len() == LIMIT {
                self.entries.pop_front();
            }
            self.entries.push_back(line.clone());
        }
        Event::Submit(line)
    }

    pub(super) fn push(&mut self, key: u8) -> Event {
        match (std::mem::take(&mut self.escape), key) {
            (_, 4) => {
                self.discard_draft();
                return Event::Eof;
            }
            (_, 21) => self.line.clear(),
            (_, 0x1b) => self.escape = Escape::Start,
            (Escape::Start, b'[' | b'O') => self.escape = Escape::Arrow,
            (Escape::Arrow, b'A' | b'B') => return self.recall(key == b'A'),
            // Discard parameters and the final byte of unsupported terminal keys.
            (Escape::Arrow | Escape::Skip, 0x20..=0x3f) => self.escape = Escape::Skip,
            (Escape::None, b'\r' | b'\n') => return self.submit(),
            (Escape::None, 8 | 127) => {
                let last = std::str::from_utf8(&self.line)
                    .ok()
                    .and_then(|s| s.char_indices().next_back())
                    .map_or(self.line.len().saturating_sub(1), |(i, _)| i);
                self.line.truncate(last);
            }
            (Escape::None, _) => {
                self.line.push(key);
                return Event::Appended;
            }
            _ => return Event::Pending,
        }
        if matches!(self.escape, Escape::None) {
            Event::Changed
        } else {
            Event::Pending
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Event::*, *};

    fn feed(history: &mut History, keys: &[u8]) -> Event {
        keys.iter().fold(Pending, |_, &key| history.push(key))
    }

    #[test]
    fn navigation_stops_at_both_ends_and_preserves_the_draft() {
        let mut h = History::default();
        assert_eq!(feed(&mut h, b"\x1b[A"), Pending);
        feed(&mut h, b"read 5\nlisten 5\nunlisten 5\nsta");
        assert_eq!(feed(&mut h, b"\x1b["), Pending);
        assert_eq!(h.push(b'A'), Changed);
        assert_eq!(h.bytes(), b"unlisten 5");
        feed(&mut h, b"\x7f\x7f\x1bOA\x1bOA\x1b[A");
        assert_eq!(h.bytes(), b"read 5");
        feed(&mut h, b"\x1bOB\x1b[B");
        assert_eq!(h.bytes(), b"unlisten 5");
        feed(&mut h, b"\x1b[B\x1b[Btus");
        assert_eq!(h.push(b'\r'), Submit("status".into()));
    }

    #[test]
    fn recall_keeps_utf8_and_payload_spacing_until_explicit_submission() {
        let mut h = History::default();
        let command = "write-text 2 with-response   \"café\"  ";
        feed(&mut h, command.as_bytes());
        assert_eq!(h.push(b'\n'), Submit(command.into()));
        feed(&mut h, b"\x1b[A\x1b[C\x1bOD\x1b[1;5D");
        assert_eq!(h.bytes(), command.as_bytes());
        feed(&mut h, b"\x7f\x7f\x08\x08");
        assert_eq!(h.bytes(), b"write-text 2 with-response   \"caf");
        feed(&mut h, b"\x15");
        assert!(h.bytes().is_empty());
        assert_eq!(feed(&mut h, b"\x1b[B\x1b[A\x04"), Eof);
        assert!(h.bytes().is_empty());
    }

    #[test]
    fn loss_keeps_submissions_but_clears_edits_and_partial_escape_sequences() {
        let mut h = History::default();
        feed(&mut h, b"read 1\nwrite 2 with-response ab\x1b[A\x1b[");
        h.discard_draft();
        assert_eq!(h.bytes(), b"");
        assert_eq!(feed(&mut h, b"\x1b[A"), Changed);
        assert_eq!(h.bytes(), b"read 1");
        feed(&mut h, b"\x1b[B");
        assert_eq!(h.bytes(), b"");
    }

    #[test]
    fn history_is_bounded_and_skips_blank_duplicate_and_invalid_lines() {
        let mut h = History::default();
        for i in 0..=LIMIT {
            feed(&mut h, format!("read {i}\n").as_bytes());
        }
        feed(&mut h, b"read 100\n   \n\n");
        assert_eq!(feed(&mut h, b"bad\xff\n"), InvalidUtf8);
        for i in (1..=LIMIT).rev() {
            feed(&mut h, b"\x1b[A");
            assert_eq!(h.bytes(), format!("read {i}").as_bytes());
        }
        assert_eq!(feed(&mut h, b"\x1b[A"), Pending);
        assert_eq!(h.bytes(), b"read 1");
    }
}
