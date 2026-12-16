//! Opt-in diagnostics for a single CLI invocation. Only this module formats
//! report lines. Never forward terminal output, caller strings or Debug errors.
use crate::backend::{ReadError, ScanError};
use std::{
    cell::RefCell,
    fs::{File, OpenOptions},
    io::{self, Write},
    time::Instant,
};

// The CLI and its BLE coordinator use a current-thread runtime. Keep the
// report out of native callback threads and unrelated library calls.
thread_local! {
    static REPORT: RefCell<Option<Report>> = const { RefCell::new(None) };
}

struct Report {
    file: File,
    start: Instant,
    remaining: usize,
}

const EVENT_LIMIT: usize = 1024;

fn operation(name: &str) -> &'static str {
    match name {
        "scan" => "scan",
        "stop scan" => "stop_scan",
        "inspect" => "inspect",
        "connect" => "connect",
        "discover services" => "discovery",
        "read" => "read",
        "write" => "write",
        "notify" => "notify",
        "subscribe" => "subscribe",
        "unsubscribe" => "unsubscribe",
        "disconnect" => "disconnect",
        "recovery" => "recovery",
        _ => "other",
    }
}

/// Called after argument validation and before any device operations.
pub fn start(command: &str) -> io::Result<String> {
    if !cfg!(unix) {
        // Fail closed where we cannot request owner-only file access.
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let backend = if cfg!(feature = "test-backend") {
        "simulated"
    } else {
        "native"
    };
    for index in 0..100 {
        let name = if index == 0 {
            "blectl-debug.log".to_owned()
        } else {
            format!("blectl-debug-{index}.log")
        };
        let mut file = match options.open(&name) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        writeln!(
            file,
            "blectl={} os={} arch={} backend={backend} command={}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            operation(command)
        )?;
        REPORT.set(Some(Report {
            file,
            start: Instant::now(),
            remaining: EVENT_LIMIT,
        }));
        return Ok(name);
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

#[derive(Clone, Copy)]
pub(crate) enum Event {
    Start,
    Ok,
    Failed,
    Timeout,
    Cancelled,
    Selection,
    Unsupported,
    Lost,
    ServicesChanged,
    AdapterUnavailable,
    StreamEnded,
    Invalidated,
    Retrying,
    Restored,
    InventoryChanged,
    Att(u8),
}

impl std::fmt::Display for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Start => "start",
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Selection => "selection_error",
            Self::Unsupported => "unsupported",
            Self::Lost => "link_lost",
            Self::ServicesChanged => "services_changed",
            Self::AdapterUnavailable => "adapter_unavailable",
            Self::StreamEnded => "event_stream_ended",
            Self::Invalidated => "invalidated",
            Self::Retrying => "reconnecting",
            Self::Restored => "reconnected",
            Self::InventoryChanged => "inventory_changed",
            Self::Att(code) => return write!(f, "rejected att=0x{code:02X}"),
        })
    }
}

impl Report {
    fn record(&mut self, name: &str, event: Event) -> io::Result<()> {
        if self.remaining > 0 {
            writeln!(
                self.file,
                "+{}ms {} {event}",
                self.start.elapsed().as_millis(),
                operation(name)
            )?;
            self.remaining -= 1;
            if self.remaining == 0 {
                writeln!(self.file, "event_limit_reached")?;
            }
        }
        Ok(())
    }
}

fn warn() {
    let _ = writeln!(
        io::stderr(),
        "Warning: debug report incomplete. Logging stopped."
    );
}

pub(crate) fn event(name: &str, event: Event) {
    REPORT.with_borrow_mut(|slot| {
        if let Some(report) = slot
            && report.record(name, event).is_err()
        {
            *slot = None;
            warn();
        }
    });
}

pub(crate) fn outcome(name: &str, error: Option<&ScanError>) {
    event(
        name,
        match error {
            None => Event::Ok,
            Some(ScanError::Timeout(_) | ScanError::WriteTimedOut(_)) => Event::Timeout,
            Some(ScanError::Cancelled(_) | ScanError::WriteCancelled(_)) => Event::Cancelled,
            Some(ScanError::Selection(_) | ScanError::GattSelection(_)) => Event::Selection,
            Some(ScanError::Backend { .. }) => Event::Failed,
        },
    );
}

pub(crate) fn read(error: Option<&ReadError>) {
    event(
        "read",
        match error {
            None => Event::Ok,
            Some(ReadError::Att { code, .. }) => Event::Att(*code),
            Some(ReadError::Failed(_)) => Event::Failed,
        },
    );
}

pub fn finish(code: u8) {
    if let Some(mut report) = REPORT.take()
        && writeln!(report.file, "exit={code}").is_err()
    {
        warn();
    }
}
