mod history;
mod key_mode;
mod line;
mod live;
mod recovery;
mod selection;

use self::{
    history::History,
    key_mode::KeyMode,
    live::Listener,
    selection::{Choice, Event, Selection},
};
use crate::{
    backend::{self, Advertisement, Outcome, ScanError, active},
    devices,
    diagnostics::{self, Event as Diagnostic},
    gatt::Service,
    notification::{self, NotificationBackend},
    prompt::{self, Command},
};
use std::{
    collections::HashSet,
    fmt::Write as _,
    future::Future,
    io::{self, IsTerminal, Read, Write},
    sync::mpsc,
    time::Duration,
};
use tokio::{sync::oneshot, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalidation {
    Disconnected,
    ServicesChanged,
    AdapterUnavailable,
    EventStreamEnded,
    Other,
}

pub trait SessionBackend: NotificationBackend {
    /// Watch the current inventory independently of mutable GATT operations.
    fn invalidated(&self) -> impl Future<Output = Invalidation> + 'static;
    /// Obtain a fresh peripheral for this exact ID after disconnect cleanup.
    fn reconnect(&mut self, id: &str) -> impl Future<Output = Result<(), String>>;
}

fn terminal_error(error: impl ToString) -> ScanError {
    ScanError::Backend {
        operation: "terminal",
        message: error.to_string(),
    }
}

fn show(text: &str) -> Result<(), ScanError> {
    let mut err = io::stderr().lock();
    err.write_all(text.as_bytes())
        .and_then(|()| err.flush())
        .map_err(terminal_error)
}

// Poll the same operation throughout. Once started, an animation output
// failure must not drop the operation or bypass its cancellation and cleanup.
async fn progress<T>(
    stage: &str,
    start: Instant,
    limit: Option<Duration>,
    work: impl Future<Output = Result<T, ScanError>>,
) -> Result<T, ScanError> {
    if std::env::var("TERM").as_deref() == Ok("dumb") {
        show(&format!("{stage}…\n"))?;
        return work.await;
    }
    // Keep redraws short. The scan introduces Ctrl-C, then show the shared limit.
    let suffix = limit.map_or_else(
        || " · Ctrl-C to cancel".to_owned(),
        |d| format!(" / {}s", d.as_secs()),
    );
    let mut frames = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏".chars().cycle();
    let mut frame = || -> Result<usize, ScanError> {
        let icon = frames.next().unwrap();
        let elapsed = start.elapsed().as_secs();
        let line = format!("{icon} {stage}… {elapsed}s{suffix}");
        show(&format!("\r{line}"))?;
        Ok(line.chars().count())
    };
    let mut width = frame()?;
    tokio::pin!(work);
    let result = loop {
        tokio::select! {
            biased;
            result = &mut work => break result,
            _ = tokio::time::sleep(Duration::from_millis(100)) => {
                let Ok(next_width) = frame() else { break work.await };
                width = next_width;
            }
        }
    };
    let _ = show(&format!("\r{}\r", " ".repeat(width)));
    result
}

pub(crate) async fn standalone_scan(
    backend: &mut impl backend::ScanBackend,
    window: Duration,
    cancellation: impl Future<Output = ()>,
) -> backend::ScanOutcome {
    let scan = backend::scan(backend, window, cancellation);
    if io::stdout().is_terminal() && io::stderr().is_terminal() {
        scanning(scan).await
    } else {
        scan.await
    }
}

async fn scanning(work: impl Future<Output = backend::ScanOutcome>) -> backend::ScanOutcome {
    let mut cleanup_error = None;
    let result = progress("Scanning", Instant::now(), None, async {
        let scan = work.await;
        cleanup_error = scan.cleanup_error;
        scan.result
    })
    .await;
    Outcome {
        result,
        cleanup_error,
    }
}

// Request input only at a prompt. A blocked terminal read must not
// hold up Ctrl-C, disconnect or runtime shutdown in this single-session CLI.
enum Request {
    Line(line::Prompt, oneshot::Sender<io::Result<String>>),
    Key(oneshot::Sender<io::Result<u8>>),
    Drain(mpsc::Sender<io::Result<()>>),
}

struct Input(mpsc::Sender<Request>);

impl Input {
    fn new() -> Result<Self, ScanError> {
        let (tx, requests) = mpsc::channel();
        std::thread::Builder::new()
            .name("terminal".into())
            .spawn(move || {
                for request in requests {
                    match request {
                        Request::Line(prompt, reply) => {
                            let result = prompt.read(&reply);
                            let _ = reply.send(result);
                        }
                        Request::Key(reply) => {
                            let mut buf = [0];
                            while !reply.is_closed() {
                                match io::stdin().read(&mut buf) {
                                    Ok(0)
                                        if cfg!(target_os = "linux")
                                            && io::stdin().is_terminal() =>
                                    {
                                        continue;
                                    }
                                    result => {
                                        let _ = reply
                                            .send(result.map(|n| if n == 0 { 4 } else { buf[0] }));
                                        break;
                                    }
                                }
                            }
                        }
                        Request::Drain(reply) => {
                            // Limit input flooding. Never expose a partial drain as success.
                            let limit = 64 * 1024;
                            let result = io::copy(&mut io::stdin().take(limit), &mut io::sink())
                                .and_then(|n| {
                                    if n == limit {
                                        Err(io::Error::other("too much pending terminal input"))
                                    } else {
                                        Ok(())
                                    }
                                });
                            let _ = reply.send(result);
                        }
                    }
                }
            })
            .map_err(terminal_error)?;
        Ok(Self(tx))
    }

    async fn discard_pending(&self) -> Result<(), ScanError> {
        // A dropped input future can leave a read in progress. Have the same
        // worker drain both stdin's buffer and the kernel queue, and wait for
        // acknowledgement before permitting another prompt.
        let mut mode = KeyMode::drain().map_err(terminal_error)?;
        let (tx, rx) = mpsc::channel();
        self.0.send(Request::Drain(tx)).map_err(terminal_error)?;
        let drained =
            tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_millis(250)))
                .await
                .map_err(terminal_error)?;
        mode.restore().map_err(terminal_error)?;
        drained.map_err(terminal_error)?.map_err(terminal_error)
    }

    async fn line(&self, prompt: &str, kind: line::Prompt) -> Result<Option<String>, ScanError> {
        let mut line = loop {
            show(prompt)?;
            let (tx, rx) = oneshot::channel();
            self.0
                .send(Request::Line(kind, tx))
                .map_err(terminal_error)?;
            match rx.await.map_err(terminal_error)? {
                Ok(line) => break line,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    show("Invalid UTF-8 input. Enter the command again.\n")?;
                }
                Err(error) => return Err(terminal_error(error)),
            }
        };
        if !line.ends_with('\n') {
            return Ok(None);
        }
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
        Ok(Some(line))
    }

    async fn key(&self) -> Result<u8, ScanError> {
        let (tx, rx) = oneshot::channel();
        self.0.send(Request::Key(tx)).map_err(terminal_error)?;
        rx.await.map_err(terminal_error)?.map_err(terminal_error)
    }

    async fn pick(&self, devices: &[Advertisement]) -> Result<Choice, ScanError> {
        let Some(mut mode) = KeyMode::enter().map_err(terminal_error)? else {
            show(&devices::format_picker(devices))?;
            let prompt = "Choose device [number, r=rescan, q=quit]> ";
            while let Some(line) = self.line(prompt, line::Prompt::Menu).await? {
                if let Some(choice) = Choice::parse(&line, devices.len()) {
                    return Ok(choice);
                }
                show("Choose a listed number, r or q.\n")?;
            }
            return Ok(Choice::Quit);
        };
        let columns = mode.columns - 1; // Avoid wrapping at the right margin.
        let table = devices::live_picker(devices, columns);
        let mut view = PickerRows::open(&table, devices.len(), mode.rows)?;
        let hint = match columns {
            72.. => "Choose device [↑/↓ or number, Enter=connect, r=rescan, q=quit]> ",
            38.. => "Choose device [↑/↓, Enter, r, q]> ",
            _ => "↑/↓ r q> ",
        };
        // Save the input position once. Row updates always return here.
        show(&format!("{hint}\x1b7"))?;
        let room = columns - hint.chars().count();
        let mut selection = Selection::default();
        let choice = loop {
            let key = self.key().await?;
            let (row, input) = match selection.push(key, devices.len()) {
                Event::Pending => continue,
                Event::Submit(Some(choice)) => break choice,
                Event::Submit(None) => (None, format!("\r\x1b[2K{hint}")),
                Event::Edited(value) => (None, value.chars().take(room).collect()),
                Event::Highlight(n) => (Some(n - 1), String::new()),
            };
            view.select(row, &input)?;
        };
        mode.restore().map_err(terminal_error)?;
        show("\n")?;
        Ok(choice)
    }
}

struct PickerRows<'a> {
    rows: Vec<&'a str>,
    first: usize,
    visible: usize,
    bottom_border: usize,
    selected: Option<usize>,
}

impl<'a> PickerRows<'a> {
    fn open(table: &'a str, count: usize, height: usize) -> Result<Self, ScanError> {
        let mut lines = table.lines();
        // A framed table has three header lines and one bottom border.
        // Keep a row and the prompt visible even in a very short pane.
        let framed = height >= 6;
        for header in lines.by_ref().take(3) {
            if framed || count == 0 {
                show(&format!("{header}\n"))?;
            }
        }
        let rows: Vec<_> = lines.by_ref().take(count).collect();
        let capacity = height - if framed { 5 } else { 1 };
        let visible = capacity.min(count);
        for row in &rows[..visible] {
            show(&format!("{row}\n"))?;
        }
        if framed && let Some(border) = lines.next() {
            show(&format!("{border}\n"))?;
        }
        Ok(Self {
            rows,
            first: 0,
            visible,
            bottom_border: usize::from(framed),
            selected: None,
        })
    }

    fn select(&mut self, row: Option<usize>, input: &str) -> Result<(), ScanError> {
        let previous = self.first;
        if let Some(index) = row {
            self.first = self
                .first
                .clamp((index + 1).saturating_sub(self.visible), index);
        }
        let mut output = String::new();
        for slot in 0..self.visible {
            let index = self.first + slot;
            if self.first == previous && Some(index) != self.selected && Some(index) != row {
                continue;
            }
            let up = self.visible - slot + self.bottom_border;
            let text = self.rows[index];
            write!(output, "\r\x1b[{up}A\x1b[2K").unwrap();
            if Some(index) == row {
                let text = text.strip_prefix('│').unwrap_or(text);
                write!(output, "\x1b[7m❯{text}\x1b[0m").unwrap();
            } else {
                output.push_str(text);
            }
            output.push_str("\x1b8");
        }
        self.selected = row;
        write!(output, "\x1b8\x1b[K{input}").unwrap();
        show(&output)
    }
}

pub async fn run(
    backend: &mut impl SessionBackend,
    budget: Duration,
    window: Duration,
    #[cfg(feature = "test-backend")] fixture: &str,
    cancellation: impl Future<Output = ()>,
) -> Outcome<()> {
    tokio::pin!(cancellation);
    let mut cleanup_error = None;
    let result = async {
        let input = Input::new()?;
        let mut rescan = false;
        loop {
            let scan = scanning(backend::session_scan(
                backend,
                budget,
                window,
                &mut cancellation,
            ))
            .await;
            cleanup_error = scan.cleanup_error;
            let devices = devices::aggregate(&scan.result?);
            let choice = tokio::select! {
                biased;
                _ = &mut cancellation => {
                    let _ = show("\n");
                    return Err(ScanError::Cancelled("selection"));
                }
                choice = async {
                    if rescan && KeyMode::available() {
                        input.discard_pending().await?;
                    }
                    input.pick(&devices).await
                } => choice?,
            };
            rescan = true;
            let number = match choice {
                Choice::Quit => return Ok(()),
                Choice::Rescan => continue,
                Choice::Connect(n) => n,
            };
            let mut selected = Selected {
                auto_retry: true,
                history: History::default(),
                number,
                device: &devices[number - 1],
                budget,
                #[cfg(feature = "test-backend")]
                fixture,
            };
            if selected
                .drive(backend, &input, &mut cancellation, &mut cleanup_error)
                .await?
                == recovery::Next::Quit
            {
                return Ok(());
            }
        }
    }
    .await;
    Outcome {
        result,
        cleanup_error,
    }
}

struct Selected<'a> {
    auto_retry: bool,
    history: History,
    budget: Duration,
    number: usize,
    device: &'a Advertisement,
    #[cfg(feature = "test-backend")]
    fixture: &'a str,
}

fn validate_inventory(device: &Advertisement, services: &[Service]) -> Result<(), ScanError> {
    let mut seen = HashSet::new();
    for service in services {
        if !seen.insert(&service.uuid) {
            return Err(ScanError::GattSelection(format!(
                "device {:?}: duplicate service {}",
                device.id, service.uuid
            )));
        }
        let mut children = HashSet::new();
        for c in &service.characteristics {
            if !children.insert(&c.uuid) {
                return Err(ScanError::GattSelection(format!(
                    "device {:?}: duplicate characteristic {} in service {}",
                    device.id, c.uuid, service.uuid
                )));
            }
        }
    }
    Ok(())
}

async fn converse(
    backend: &mut impl SessionBackend,
    input: &Input,
    selected: &mut Selected<'_>,
    services: &[Service],
    live: &mut Listener,
    show_inventory: bool,
    cancel: &mut (impl Future<Output = ()> + Unpin),
) -> Result<(), ScanError> {
    let device = selected.device;
    let budget = selected.budget;
    let rows: Vec<_> = services
        .iter()
        .flat_map(|s| s.characteristics.iter().map(move |c| (s, c)))
        .collect();
    let identity = prompt::identity(device);
    let prompt = prompt::device_prompt(selected.number, device);
    let list = format!("{identity}\n{}", prompt::inventory(services));
    let mut mode = KeyMode::enter().map_err(terminal_error)?;
    if show_inventory {
        show(&list)?;
        #[cfg(all(target_os = "macos", not(feature = "test-backend")))]
        if rows
            .iter()
            .any(|(_, c)| c.write || c.write_without_response)
        {
            show("macOS discovery can merge repeated UUIDs. Verify the target before writing.\n")?;
        }
        if mode.is_some() {
            show("↑/↓ history   ? help   ls rows   listen N   copy read N   exit\n")?;
        } else {
            show("Type ? for help, ls for rows, listen N, copy read N, or exit to disconnect.\n")?;
        }
    }
    loop {
        let line = tokio::select! {
            biased;
            _ = &mut *cancel => {
                let _ = show("\n");
                return Err(ScanError::Cancelled("session"));
            }
            line = live.line(input, &prompt, &mut selected.history, mode.as_ref()) => line?,
        };
        let Some(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let cmd = match prompt::parse(&line) {
            Ok(cmd) => cmd,
            Err(message) => {
                show(&format!("{message}\n"))?;
                continue;
            }
        };
        // A device that repeatedly drops an idle connection must not
        // trigger an endless loop. A new command arms one more attempt.
        selected.auto_retry = true;
        let row = match cmd {
            Command::Copy(action) => {
                #[cfg(feature = "test-backend")]
                let fixture = Some(selected.fixture);
                #[cfg(not(feature = "test-backend"))]
                let fixture = None;
                match prompt::copy::generate(&action, &device.id, &rows, fixture) {
                    Ok(command) => show(&format!("{command}\n"))?,
                    Err(message) => show(&format!("{message}\n"))?,
                }
                continue;
            }
            Command::Quit => break,
            Command::Help => {
                show(prompt::HELP)?;
                continue;
            }
            Command::List => {
                show(&list)?;
                continue;
            }
            Command::Status => {
                let count = |n, unit| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
                show(&format!(
                    "{identity}\n{} · {}\n",
                    count(services.len(), "service"),
                    count(rows.len(), "characteristic")
                ))?;
                if live.subscription.is_some() {
                    show(&format!("Listening on row {}.\n", live.row))?;
                }
                continue;
            }
            Command::Unlisten => {
                if live.subscription.is_some() {
                    notification::stop(
                        &mut live.subscription,
                        backend,
                        Instant::now() + budget,
                        &mut *cancel,
                    )
                    .await?;
                    show("Stopped listening.\n")?;
                } else {
                    show("Not listening. Use listen N to start.\n")?;
                }
                continue;
            }
            Command::Listen { row, .. }
            | Command::Read { row, .. }
            | Command::Write { row, .. } => row,
        };
        let Some(&(service, c)) = rows.get(row - 1) else {
            show("Unknown characteristic row. Type list to see available rows.\n")?;
            continue;
        };
        let context = format!(
            "device {:?}, service {}, characteristic {}",
            device.id, service.uuid, c.uuid
        );
        let deadline = Instant::now() + budget;
        match cmd {
            Command::Listen { format, .. } => {
                if live.subscription.is_some() {
                    show("Already listening. Use unlisten first.\n")?;
                    continue;
                }
                if !c.notify && !c.indicate {
                    diagnostics::event("subscribe", Diagnostic::Unsupported);
                    show(&format!("Row {row} does not support notify or indicate.\n"))?;
                    continue;
                }
                notification::start(
                    backend,
                    &mut live.subscription,
                    &device.id,
                    &service.uuid,
                    c,
                    deadline,
                    &mut *cancel,
                )
                .await?;
                live.row = row;
                live.format = format;
                show(&format!("Listening on row {row}. Type unlisten to stop.\n"))?;
            }
            Command::Read { format, .. } => {
                if !c.read {
                    diagnostics::event("read", Diagnostic::Unsupported);
                    show(&format!("Row {row} does not support read.\n"))?;
                    continue;
                }
                // The command loop only resumes after unsubscription succeeds.
                if live.subscription.is_some() && live.row == row {
                    show(&format!(
                        "Cannot read row {row} while listening to it. Type unlisten first.\n"
                    ))?;
                    continue;
                }
                // Only the completed read can be a recoverable ATT rejection.
                // Failures from the concurrent notification stream stay fatal.
                let reply = backend::read_once(&context, deadline, &mut *cancel, async {
                    live.during(backend.read(&service.uuid, &c.uuid), None)
                        .await
                        .map_err(|e| backend::ReadError::Failed(e.to_string()))?
                })
                .await?;
                let bytes = match reply {
                    Ok(bytes) => bytes,
                    Err(error) if error.recoverable() => {
                        show(&format!("Read failed on row {row}: {error}\n"))?;
                        continue;
                    }
                    Err(error) => {
                        return Err(ScanError::Backend {
                            operation: "read",
                            message: format!("{context}: {error}"),
                        });
                    }
                };
                let (value, warn) = prompt::value(
                    &bytes,
                    format,
                    &service.uuid,
                    &c.uuid,
                    io::stdout().is_terminal(),
                );
                if warn {
                    show("Invalid UTF-8, displaying hex.\n")?;
                }
                let mut out = io::stdout().lock();
                out.write_all(value.as_bytes())
                    .and_then(|()| out.flush())
                    .map_err(terminal_error)?;
            }
            Command::Write { mode, value, .. } => {
                if !mode.supported(c) {
                    diagnostics::event("write", Diagnostic::Unsupported);
                    show(&format!("Row {row} does not support {mode}.\n"))?;
                    continue;
                }
                backend::write_once(
                    format!("{context}, mode {mode}"),
                    deadline,
                    &mut *cancel,
                    async {
                        live.during(backend.write(&service.uuid, &c.uuid, mode, &value), None)
                            .await
                            .map_err(|e| e.to_string())?
                    },
                )
                .await?;
                show(&format!("{}\n", mode.status()))?;
            }
            _ => unreachable!(),
        }
    }
    if let Some(mode) = &mut mode {
        mode.restore().map_err(terminal_error)?;
    }
    Ok(())
}
