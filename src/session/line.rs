use std::io;
use tokio::sync::oneshot;

#[derive(Clone, Copy)]
pub(super) enum Prompt {
    Menu,
    Command,
}

impl Prompt {
    pub(super) fn read(self, reply: &oneshot::Sender<io::Result<String>>) -> io::Result<String> {
        if reply.is_closed() {
            return Ok(String::new());
        }
        // Only a connected prompt can be abandoned and replaced while waiting for a line.
        #[cfg(target_os = "linux")]
        if matches!(self, Self::Command) {
            return read_command(reply);
        }
        let mut line = String::new();
        io::stdin().read_line(&mut line).map(|_| line)
    }
}

#[cfg(target_os = "linux")]
fn read_command(reply: &oneshot::Sender<io::Result<String>>) -> io::Result<String> {
    use std::{fs::OpenOptions, os::unix::fs::OpenOptionsExt};

    // A pending Linux canonical read can outlive a switch to drain mode.
    // Reopen the tty so nonblocking reads leave inherited stdin flags alone.
    // Linux UAPI asm-generic/fcntl.h with the MIPS and SPARC overrides.
    let (nonblock, noctty) = match std::env::consts::ARCH {
        "mips" | "mips32r6" | "mips64" | "mips64r6" => (0x80, 0x800),
        "sparc" | "sparc64" => (0x4000, 0x8000),
        _ => (0x800, 0x100),
    };
    let tty = OpenOptions::new()
        .read(true)
        .custom_flags(nonblock | noctty)
        .open("/proc/self/fd/0")?;
    read_until_closed(tty, || reply.is_closed())
}

#[cfg(any(target_os = "linux", test))]
fn read_until_closed(mut input: impl io::Read, closed: impl Fn() -> bool) -> io::Result<String> {
    let mut line = Vec::new();
    let mut byte = [0];
    // Never read ahead into the next prompt. Keep partial UTF-8 across waits.
    loop {
        if closed() {
            return Ok(String::new());
        }
        match input.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                line.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // Recheck cancellation well inside the 250 ms drain deadline.
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
    String::from_utf8(line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_one_line_and_preserves_partial_eof() {
        let mut input = "café  \nnext".as_bytes();
        assert_eq!(read_until_closed(&mut input, || false).unwrap(), "café  \n");
        assert_eq!(read_until_closed(&mut input, || false).unwrap(), "next");
        assert_eq!(read_until_closed(&mut input, || false).unwrap(), "");
    }

    #[test]
    fn discards_a_draft_if_the_prompt_closes_while_waiting() {
        use std::io::Read;

        struct Cancel(Option<oneshot::Receiver<()>>);
        impl Read for Cancel {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                self.0.take().expect("read after cancellation").close();
                Err(io::ErrorKind::WouldBlock.into())
            }
        }

        let (tx, rx) = oneshot::channel();
        let input = b"unsent".as_slice().chain(Cancel(Some(rx)));
        assert_eq!(read_until_closed(input, || tx.is_closed()).unwrap(), "");
    }
}
