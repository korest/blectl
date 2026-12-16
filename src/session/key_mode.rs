use std::{
    io::{self, Read},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

pub(super) struct KeyMode {
    saved: String,
    pub(super) rows: usize,
    pub(super) columns: usize,
}

impl KeyMode {
    pub(super) fn available() -> bool {
        cfg!(unix) && stty_path().exists()
    }

    /// Expose even incomplete canonical lines for a nonblocking drain.
    /// Keep signal handling active and restore the exact previous settings.
    pub(super) fn drain() -> io::Result<Self> {
        let mut mode = Self {
            saved: stty(&["-g"])?,
            rows: 0,
            columns: 0,
        };
        if mode.saved.is_empty() {
            return Err(io::Error::other("missing terminal settings"));
        }
        if let Err(error) = stty(&["-icanon", "-echo", "-echonl", "min", "0", "time", "0"]) {
            mode.restore()?;
            return Err(error);
        }
        Ok(mode)
    }

    pub(super) fn enter() -> io::Result<Option<Self>> {
        if !cfg!(unix) || std::env::var("TERM").as_deref() == Ok("dumb") {
            return Ok(None);
        }
        let Ok(saved) = stty(&["-g"]) else {
            return Ok(None);
        };
        if saved.is_empty() {
            return Ok(None);
        }
        let size = stty(&["size"]).unwrap_or_default();
        let mut dimensions = size.split_whitespace().map(|s| s.parse().unwrap_or(0));
        let rows = dimensions.next().filter(|&n| n > 0).unwrap_or(24);
        let columns = dimensions.next().filter(|&n| n > 0).unwrap_or(80);
        // The live picker needs both a device row with an identifier and a prompt.
        if rows < 2 || columns < 20 {
            return Ok(None);
        }
        let mut mode = Self {
            saved,
            rows,
            columns,
        };
        // On Darwin changing modes wakes pending reads. Keep zero bytes
        // unambiguously EOF there, even after a PTY loses its master.
        let (min, time) = if cfg!(target_os = "linux") {
            ("0", "1")
        } else {
            ("1", "0")
        };
        if stty(&["-icanon", "-echo", "-echonl", "min", min, "time", time]).is_err() {
            mode.restore()?;
            return Ok(None);
        }
        Ok(Some(mode))
    }

    pub(super) fn restore(&mut self) -> io::Result<()> {
        if !self.saved.is_empty() {
            stty(&[&self.saved])?;
            self.saved.clear();
        }
        Ok(())
    }
}

impl Drop for KeyMode {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn stty_path() -> &'static Path {
    if Path::new("/bin/stty").exists() {
        Path::new("/bin/stty")
    } else {
        Path::new("/usr/bin/stty")
    }
}

fn stty(args: &[&str]) -> io::Result<String> {
    let mut child = Command::new(stty_path())
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let status = wait(&mut child);
    if status.is_err() {
        let _ = child.kill();
        let _ = wait(&mut child);
    }
    if !status?.success() {
        return Err(io::Error::other("stty failed to access terminal settings"));
    }
    // Only the short settings or size query writes output. The child has exited.
    let mut output = String::new();
    child.stdout.take().unwrap().read_to_string(&mut output)?;
    Ok(output.trim().to_owned())
}

fn wait(child: &mut Child) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "stty timed out"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}
