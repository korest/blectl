use crate::devices::{SelectionError, Selector, select};
use crate::diagnostics::{self, Event};
use crate::gatt::{self, Service, WriteMode};
use crate::notification::{self, NotificationBackend};
use std::{fmt, future::Future, time::Duration};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advertisement {
    pub id: String,
    pub name: Option<String>,
    pub rssi: Option<i16>,
    pub manufacturer_ids: Vec<u16>,
}

/// Operations must be cooperative and must not block the async runtime.
pub trait ScanBackend {
    fn start_scan(&mut self) -> impl Future<Output = Result<(), String>>;
    /// Quiet scanning remains pending; only the coordinator ends the window.
    fn next_advertisement(&mut self) -> impl Future<Output = Result<Advertisement, String>>;
    /// Must tolerate a partially completed start attempt.
    fn stop_scan(&mut self) -> impl Future<Output = Result<(), String>>;
}

pub trait GattBackend: ScanBackend {
    fn connect(&mut self, id: &str) -> impl Future<Output = Result<(), String>>;
    fn discover(&mut self) -> impl Future<Output = Result<Vec<Service>, DiscoveryError>>;
    fn read(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> impl Future<Output = Result<Vec<u8>, ReadError>>;
    fn write(
        &mut self,
        service: &str,
        characteristic: &str,
        mode: WriteMode,
        value: &[u8],
    ) -> impl Future<Output = Result<(), String>>;
    /// Must tolerate a partially completed connect attempt.
    fn disconnect(&mut self) -> impl Future<Output = Result<(), String>>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadError {
    Att {
        domain: String,
        code: u8,
        message: String,
    },
    Failed(String),
}

impl ReadError {
    pub(crate) fn recoverable(&self) -> bool {
        // Invalid handle, attribute not found and database out of sync can
        // mean that our row mapping is stale. Zero is not an ATT rejection.
        matches!(self, Self::Att { code, .. } if !matches!(code, 0 | 0x01 | 0x0a | 0x12))
    }
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Att {
                domain,
                code,
                message,
            } => {
                write!(
                    f,
                    "{} ({}, 0x{code:02X})",
                    message.escape_debug(),
                    domain.escape_debug()
                )
            }
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<String> for ReadError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

impl From<&str> for ReadError {
    fn from(message: &str) -> Self {
        Self::Failed(message.to_owned())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DiscoveryError {
    Collision(String),
    Failed(String),
}

impl From<String> for DiscoveryError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ScanError {
    Backend {
        operation: &'static str,
        message: String,
    },
    Timeout(String),
    Cancelled(&'static str),
    WriteTimedOut(String),
    WriteCancelled(String),
    GattSelection(String),
    Selection(SelectionError),
}

const WRITE_WARNING: &str = "The write may already have taken effect";

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend { operation, message } => write!(f, "{operation}: {message}"),
            Self::Timeout(operation) => write!(f, "{operation}: timed out"),
            Self::Cancelled(operation) => write!(f, "{operation} cancelled"),
            Self::WriteCancelled(context) => {
                write!(f, "write cancelled: {context}. {WRITE_WARNING}")
            }
            Self::WriteTimedOut(context) => {
                write!(f, "write timed out: {context}. {WRITE_WARNING}")
            }
            Self::GattSelection(message) => f.write_str(message),
            Self::Selection(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ScanError {}

#[derive(Debug, PartialEq, Eq)]
pub struct Outcome<T> {
    pub result: Result<T, ScanError>,
    pub cleanup_error: Option<ScanError>,
}

pub type ScanOutcome = Outcome<Vec<Advertisement>>;

impl<T> Outcome<T> {
    pub fn exit_code(&self) -> u8 {
        match &self.result {
            Err(ScanError::Timeout(_) | ScanError::WriteTimedOut(_)) => 5,
            Err(ScanError::Cancelled(_) | ScanError::WriteCancelled(_)) => 130,
            Err(ScanError::Selection(_) | ScanError::GattSelection(_)) => 3,
            Err(ScanError::Backend { .. }) => 4,
            Ok(_) if self.cleanup_error.is_some() => 4,
            Ok(_) => 0,
        }
    }
}

fn backend_error(operation: &'static str, message: String) -> ScanError {
    ScanError::Backend { operation, message }
}

/// Collect raw observations without choosing or collapsing device identities.
pub async fn scan(
    backend: &mut impl ScanBackend,
    window: Duration,
    cancellation: impl Future<Output = ()>,
) -> ScanOutcome {
    collect(backend, window, ScanPurpose::Scan, cancellation, Ok).await
}

pub(crate) async fn session_scan(
    backend: &mut impl ScanBackend,
    budget: Duration,
    window: Duration,
    cancellation: impl Future<Output = ()>,
) -> ScanOutcome {
    tokio::pin!(cancellation);
    let purpose = ScanPurpose::Session(budget);
    let scan = collect(backend, window, purpose, &mut cancellation, Ok).await;
    if scan.result.is_ok()
        && let Some(failure) =
            active_stop(backend, None, Instant::now() + budget, cancellation).await
    {
        return failure;
    }
    scan
}

pub async fn resolve(
    backend: &mut impl ScanBackend,
    selector: Selector<'_>,
    work_timeout: Duration,
    window: Duration,
    cancellation: impl Future<Output = ()>,
) -> Outcome<Advertisement> {
    collect(
        backend,
        window,
        ScanPurpose::Resolve(Instant::now() + work_timeout),
        cancellation,
        |observations| select(&observations, selector).map_err(ScanError::Selection),
    )
    .await
}

/// Picking and connecting both require a successful stop within the active budget.
enum ScanPurpose {
    Scan,
    Session(Duration),
    Resolve(Instant),
    Connect(Instant),
}

#[derive(Clone, Copy)]
pub enum GattAction<'a> {
    Inspect,
    Notify {
        service: Option<&'a str>,
        characteristic: &'a str,
        duration: Duration,
    },
    Read {
        service: Option<&'a str>,
        characteristic: &'a str,
    },
    Write {
        service: Option<&'a str>,
        characteristic: &'a str,
        mode: WriteMode,
        value: &'a [u8],
    },
}

pub async fn run_gatt(
    backend: &mut impl NotificationBackend,
    selector: Selector<'_>,
    work_timeout: Duration,
    window: Duration,
    action: GattAction<'_>,
    cancellation: impl Future<Output = ()>,
) -> Outcome<String> {
    let deadline = Instant::now() + work_timeout;
    tokio::pin!(cancellation);
    let selection = collect(
        backend,
        window,
        ScanPurpose::Connect(deadline),
        &mut cancellation,
        |observations| select(&observations, selector).map_err(ScanError::Selection),
    )
    .await;
    let device = match selection.result {
        Ok(device) => device,
        Err(error) => {
            return Outcome {
                result: Err(error),
                cleanup_error: selection.cleanup_error,
            };
        }
    };
    let id = device.id.as_str();
    let target = format!("device {id:?}");

    if let Some(failure) = active_stop(backend, Some(id), deadline, &mut cancellation).await {
        return failure;
    }

    let mut subscription = None;
    let mut attempted = false;
    let mut result = async {
        active("connect", &target, deadline, &mut cancellation, async {
            attempted = true;
            backend.connect(id).await
        })
        .await?;
        let services = active(
            "discover services",
            &target,
            deadline,
            &mut cancellation,
            async { backend.discover().await },
        )
        .await?;
        match action {
            GattAction::Inspect => Ok(gatt::format_inspect(id, &services)),
            GattAction::Notify {
                service,
                characteristic,
                duration,
            } => {
                let (s, c) =
                    gatt::select(&services, service, characteristic).map_err(|message| {
                        ScanError::GattSelection(format!("notify: {target}: {message}"))
                    })?;
                notification::start(
                    backend,
                    &mut subscription,
                    id,
                    &s.uuid,
                    c,
                    deadline,
                    &mut cancellation,
                )
                .await?;
                subscription
                    .as_mut()
                    .expect("successful subscription")
                    .receive(duration, &mut cancellation, std::io::stdout())
                    .await?;
                Ok(String::new())
            }
            GattAction::Read {
                service,
                characteristic,
            } => {
                let (s, c) =
                    gatt::select(&services, service, characteristic).map_err(|message| {
                        ScanError::GattSelection(format!("read: {target}: {message}"))
                    })?;
                let context = format!("{target}, service {}, characteristic {}", s.uuid, c.uuid);
                if !c.read {
                    diagnostics::event("read", Event::Unsupported);
                    return Err(backend_error(
                        "read",
                        format!("{context}: characteristic does not support read"),
                    ));
                }
                let bytes = read_once(
                    &context,
                    deadline,
                    &mut cancellation,
                    backend.read(&s.uuid, &c.uuid),
                )
                .await?
                .map_err(|error| backend_error("read", format!("{context}: {error}")))?;
                Ok(gatt::format_value(&bytes))
            }
            GattAction::Write {
                service,
                characteristic,
                mode,
                value,
            } => {
                let (s, c) =
                    gatt::select(&services, service, characteristic).map_err(|message| {
                        ScanError::GattSelection(format!("write {mode}: {target}: {message}"))
                    })?;
                let context = format!(
                    "{target}, service {}, characteristic {}, mode {mode}",
                    s.uuid, c.uuid
                );
                if !mode.supported(c) {
                    diagnostics::event("write", Event::Unsupported);
                    return Err(backend_error(
                        "write",
                        format!("{context}: characteristic does not support {mode}"),
                    ));
                }
                write_once(context, deadline, &mut cancellation, async {
                    backend.write(&s.uuid, &c.uuid, mode, value).await
                })
                .await?;
                Ok(String::new())
            }
        }
    }
    .await;
    let cleanup_error = if attempted {
        notification::close(backend, subscription, &mut result, id, &mut cancellation).await
    } else {
        None
    };
    Outcome {
        result,
        cleanup_error,
    }
}

pub(crate) async fn write_once(
    context: String,
    deadline: Instant,
    cancel: impl Future<Output = ()>,
    work: impl Future<Output = Result<(), String>>,
) -> Result<(), ScanError> {
    let mut submitted = false;
    let result = active("write", &context, deadline, cancel, async {
        submitted = true;
        work.await
            .map_err(|message| format!("{message}. {WRITE_WARNING}"))
    })
    .await;
    match result {
        Err(ScanError::Cancelled(_)) if submitted => Err(ScanError::WriteCancelled(context)),
        Err(ScanError::Timeout(_)) if submitted => Err(ScanError::WriteTimedOut(context)),
        other => other,
    }
}

// Resume an interrupted stop under the cleanup deadline instead of starting another one.
async fn active_stop<T>(
    backend: &mut impl ScanBackend,
    id: Option<&str>,
    deadline: Instant,
    cancellation: impl Future<Output = ()>,
) -> Option<Outcome<T>> {
    let target = id.map_or_else(|| "device picker".into(), |id| format!("device {id:?}"));
    let stop = async { backend.stop_scan().await };
    tokio::pin!(stop, cancellation);
    let error = active("stop scan", &target, deadline, &mut cancellation, &mut stop)
        .await
        .err()?;
    let mut result = Err(error);
    let cleanup_error = if matches!(result, Err(ScanError::Cancelled(_) | ScanError::Timeout(_))) {
        cleanup(&mut result, "stop scan", id, cancellation, stop).await
    } else {
        None
    };
    Some(Outcome {
        result,
        cleanup_error,
    })
}

pub(crate) async fn active<T, E: Into<DiscoveryError>>(
    operation: &'static str,
    target: &str,
    deadline: Instant,
    cancellation: impl Future<Output = ()>,
    work: impl Future<Output = Result<T, E>>,
) -> Result<T, ScanError> {
    let result = timed(operation, target, deadline, cancellation, work)
        .await?
        .map_err(|error| match error.into() {
            DiscoveryError::Failed(message) => {
                backend_error(operation, format!("{target}: {message}"))
            }
            DiscoveryError::Collision(message) => ScanError::GattSelection(format!(
                "{operation}: {target}: ambiguous GATT inventory: {message}"
            )),
        });
    diagnostics::outcome(operation, result.as_ref().err());
    result
}

// Retain the typed read reply until the caller chooses whether to stay connected.
pub(crate) async fn read_once(
    target: &str,
    deadline: Instant,
    cancellation: impl Future<Output = ()>,
    work: impl Future<Output = Result<Vec<u8>, ReadError>>,
) -> Result<Result<Vec<u8>, ReadError>, ScanError> {
    let result = timed("read", target, deadline, cancellation, work).await?;
    diagnostics::read(result.as_ref().err());
    Ok(result)
}

async fn timed<T>(
    operation: &'static str,
    target: &str,
    deadline: Instant,
    cancellation: impl Future<Output = ()>,
    work: impl Future<Output = T>,
) -> Result<T, ScanError> {
    diagnostics::event(operation, Event::Start);
    // Even a ready operation must not be started once the work budget is exhausted.
    let expired = async {
        if Instant::now() < deadline {
            sleep_until(deadline).await;
        }
    };
    let error = tokio::select! {
        biased;
        _ = cancellation => ScanError::Cancelled(operation),
        _ = expired => ScanError::Timeout(format!("{operation}: {target}")),
        result = work => return Ok(result),
    };
    diagnostics::outcome(operation, Some(&error));
    Err(error)
}

// Only one resource is held at a time: the scanner or the connection.
pub(crate) async fn cleanup<T>(
    result: &mut Result<T, ScanError>,
    operation: &'static str,
    id: Option<&str>,
    cancellation: impl Future<Output = ()>,
    work: impl Future<Output = Result<(), String>>,
) -> Option<ScanError> {
    diagnostics::event(operation, Event::Start);
    let cleanup = timeout(Duration::from_secs(2), work);
    tokio::pin!(cleanup);
    let completed = tokio::select! {
        biased;
        _ = cancellation, if !matches!(result, Err(ScanError::Cancelled(_) | ScanError::WriteCancelled(_))) => {
            if result.is_ok() {
                *result = Err(ScanError::Cancelled(if id.is_some() { operation } else { "scan" }));
            }
            cleanup.await
        }
        completed = &mut cleanup => completed,
    };
    let error = match completed {
        Ok(Ok(())) => None,
        Ok(Err(message)) => Some(backend_error(
            operation,
            match id {
                Some(id) => format!("device {id:?}: {message}"),
                None => message,
            },
        )),
        Err(_) => Some(ScanError::Timeout(id.map_or_else(
            || operation.to_owned(),
            |id| format!("{operation}: device {id:?}"),
        ))),
    };
    diagnostics::outcome(operation, error.as_ref());
    error
}

async fn collect<T>(
    backend: &mut impl ScanBackend,
    window: Duration,
    purpose: ScanPurpose,
    cancellation: impl Future<Output = ()>,
    finish: impl FnOnce(Vec<Advertisement>) -> Result<T, ScanError>,
) -> Outcome<T> {
    let (work_deadline, setup_deadline) = match purpose {
        ScanPurpose::Scan => (None, Instant::now() + window),
        ScanPurpose::Session(budget) => (None, Instant::now() + budget),
        ScanPurpose::Resolve(deadline) | ScanPurpose::Connect(deadline) => {
            (Some(deadline), deadline)
        }
    };
    tokio::pin!(cancellation);
    diagnostics::event("scan", Event::Start);
    let mut started = false;
    let mut result = tokio::select! {
        biased;
        _ = &mut cancellation => Err(ScanError::Cancelled("scan")),
        setup = async {
            started = true;
            timeout_at(setup_deadline, backend.start_scan()).await
        } => match setup {
            Ok(Ok(())) => Ok(Vec::new()),
            Ok(Err(message)) => Err(backend_error("start scan", message)),
            Err(_) => Err(ScanError::Timeout("start scan".into())),
        },
    };
    if result.is_ok() {
        result = async {
            let end = Instant::now() + window;
            let complete = work_deadline.is_none_or(|limit| end <= limit);
            let deadline = sleep_until(work_deadline.map_or(end, |limit| limit.min(end)));
            tokio::pin!(deadline);
            let mut advertisements = Vec::new();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut cancellation => return Err(ScanError::Cancelled("scan")),
                    _ = &mut deadline => return if complete { Ok(advertisements) } else { Err(ScanError::Timeout("device resolution".into())) },
                    event = async { backend.next_advertisement().await } => {
                        advertisements.push(event.map_err(|message| backend_error("scan", message))?);
                        tokio::task::consume_budget().await;
                    }
                }
            }
        }.await;
    }
    let mut result = result.and_then(finish);
    diagnostics::outcome("scan", result.as_ref().err());
    let handoff =
        matches!(purpose, ScanPurpose::Connect(_) | ScanPurpose::Session(_)) && result.is_ok();
    let cleanup_error = if started && !handoff {
        cleanup(&mut result, "stop scan", None, cancellation, async {
            backend.stop_scan().await
        })
        .await
    } else {
        None
    };
    Outcome {
        result,
        cleanup_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notification::{self, Events, NotificationBackend, Value};
    use std::{collections::VecDeque, future::pending, io};
    use tokio::time::{Instant, sleep};

    const WINDOW: Duration = Duration::from_secs(5);

    #[derive(Clone, Copy, Default)]
    enum Step {
        #[default]
        Ready,
        Fail(&'static str),
        Wait(Duration),
        Hang,
    }

    async fn step(step: Step) -> Result<(), String> {
        match step {
            Step::Ready => Ok(()),
            Step::Fail(message) => Err(message.into()),
            Step::Wait(delay) => {
                sleep(delay).await;
                Ok(())
            }
            Step::Hang => pending().await,
        }
    }

    #[derive(Default)]
    struct Fixture {
        start: Step,
        stop: Step,
        events: VecDeque<Result<Advertisement, String>>,
        starts: usize,
        stops: usize,
        stop_finished: bool,
        connect: Step,
        discover: Step,
        services: Vec<Service>,
        read: Step,
        write: Step,
        stream: Step,
        notifications: Option<tokio::sync::mpsc::Sender<Value>>,
        subscribe: Step,
        unsubscribe: Step,
        disconnect: Step,
        collision: bool,
        calls: Vec<&'static str>,
    }

    impl ScanBackend for Fixture {
        async fn start_scan(&mut self) -> Result<(), String> {
            self.starts += 1;
            step(self.start).await
        }
        async fn next_advertisement(&mut self) -> Result<Advertisement, String> {
            match self.events.pop_front() {
                Some(event) => event,
                None => pending().await,
            }
        }
        async fn stop_scan(&mut self) -> Result<(), String> {
            self.calls.push("stop");
            self.stops += 1;
            let result = step(self.stop).await;
            self.stop_finished = true;
            result
        }
    }

    const ID: &str = "dev\nid";
    const BUDGET: Duration = Duration::from_secs(10);

    fn target() -> Fixture {
        Fixture {
            events: VecDeque::from([Ok(Advertisement {
                id: ID.into(),
                name: Some("Sensor".into()),
                rssi: None,
                manufacturer_ids: Vec::new(),
            })]),
            ..Fixture::default()
        }
    }

    impl GattBackend for Fixture {
        async fn connect(&mut self, id: &str) -> Result<(), String> {
            assert_eq!(id, ID);
            assert!(self.stop_finished);
            self.calls.push("connect");
            step(self.connect).await
        }

        async fn discover(&mut self) -> Result<Vec<Service>, DiscoveryError> {
            self.calls.push("discover");
            step(self.discover).await?;
            if self.collision {
                return Err(DiscoveryError::Collision("duplicate service".into()));
            }
            Ok(std::mem::take(&mut self.services))
        }

        async fn read(
            &mut self,
            service: &str,
            characteristic: &str,
        ) -> Result<Vec<u8>, ReadError> {
            self.calls.push("read");
            assert_eq!((service, characteristic), ("a", "c"));
            step(self.read).await?;
            Ok(vec![0, 0xaf])
        }

        async fn write(
            &mut self,
            service: &str,
            characteristic: &str,
            mode: WriteMode,
            value: &[u8],
        ) -> Result<(), String> {
            self.calls.push("write");
            assert_eq!((service, characteristic), ("a", "c"));
            assert_eq!(mode, WriteMode::WithoutResponse);
            assert_eq!(value, [0, 255]);
            step(self.write).await
        }

        async fn disconnect(&mut self) -> Result<(), String> {
            self.calls.push("disconnect");
            step(self.disconnect).await
        }
    }

    impl NotificationBackend for Fixture {
        async fn notifications(
            &mut self,
            service: &str,
            characteristic: &str,
        ) -> Result<Events, String> {
            self.calls.push("stream");
            assert_eq!((service, characteristic), ("a", "c"));
            step(self.stream).await?;
            let (tx, mut rx) = tokio::sync::mpsc::channel(4);
            self.notifications = Some(tx);
            Ok(Box::new(move |cx| {
                rx.poll_recv(cx).map(|v| v.ok_or("closed".into()))
            }))
        }

        async fn subscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
            self.calls.push("subscribe");
            assert_eq!((service, characteristic), ("a", "c"));
            let tx = self.notifications.as_ref().expect("stream first");
            for (s, c, value) in [
                ("b", "c", vec![1]),
                ("a", "c", vec![0, 175]),
                ("a", "d", vec![2]),
                ("a", "c", vec![]),
            ] {
                tx.try_send(Value {
                    service: s.into(),
                    characteristic: c.into(),
                    value,
                })
                .unwrap();
            }
            step(self.subscribe).await
        }

        async fn unsubscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
            self.calls.push("unsubscribe");
            assert_eq!((service, characteristic), ("a", "c"));
            step(self.unsubscribe).await
        }
    }

    #[derive(Default)]
    struct Capture {
        data: Vec<u8>,
        flushes: Vec<Instant>,
        broken: bool,
    }

    impl io::Write for Capture {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.data.write(data)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes.push(Instant::now());
            if self.broken {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            Ok(())
        }
    }

    async fn notify(
        backend: &mut Fixture,
        output: &mut Capture,
        cancel: impl Future<Output = ()>,
    ) -> Outcome<()> {
        let c = gatt::Characteristic {
            uuid: "c".into(),
            notify: true,
            ..Default::default()
        };
        let mut sub = None;
        let deadline = Instant::now() + Duration::from_secs(4);
        tokio::pin!(cancel);
        let mut result = async {
            notification::start(backend, &mut sub, ID, "a", &c, deadline, &mut cancel).await?;
            sub.as_mut()
                .unwrap()
                .receive(WINDOW, &mut cancel, output)
                .await
        }
        .await;
        let cleanup_error = notification::close(backend, sub, &mut result, ID, cancel).await;
        assert_eq!(
            backend.calls,
            ["stream", "subscribe", "unsubscribe", "disconnect"]
        );
        Outcome {
            result,
            cleanup_error,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn notify_stream_failure_timeout_or_cancellation_skips_subscription_and_disconnects() {
        let action = GattAction::Notify {
            service: Some("a"),
            characteristic: "c",
            duration: WINDOW,
        };
        for (stream, cancel_at, code, elapsed) in [
            (Step::Fail("stream unavailable"), 20, 4, 5),
            (Step::Hang, 20, 5, 10),
            (Step::Wait(Duration::from_secs(2)), 7, 130, 7),
        ] {
            let mut inventory = service("a", true);
            inventory.characteristics[0].notify = true;
            let mut backend = Fixture {
                services: vec![inventory],
                stream,
                ..target()
            };
            let start = Instant::now();
            let outcome = run_gatt(
                &mut backend,
                Selector::Id(ID),
                BUDGET,
                WINDOW,
                action,
                sleep(Duration::from_secs(cancel_at)),
            )
            .await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            assert_eq!(
                backend.calls,
                ["stop", "connect", "discover", "stream", "disconnect"]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn notify_receipt_starts_after_setup_and_flushes_each_selected_early_value() {
        let setup = Duration::from_secs(3);
        let mut backend = target();
        backend.stream = Step::Wait(Duration::from_secs(1));
        backend.subscribe = Step::Wait(Duration::from_secs(2));
        let mut output = Capture::default();
        let start = Instant::now();
        let outcome = notify(&mut backend, &mut output, pending()).await;
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(start.elapsed(), setup + WINDOW);
        assert_eq!(output.data, b"00af\n\n");
        assert_eq!(output.flushes, [start + setup; 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn notify_cancellation_wins_setup_and_receipt_ties() {
        for (seconds, flushes) in [(2, 0), (3, 0), (4, 2), (8, 2)] {
            let mut backend = target();
            backend.subscribe = Step::Wait(Duration::from_secs(3));
            let mut output = Capture::default();
            let start = Instant::now();
            let delay = Duration::from_secs(seconds);
            let outcome = notify(&mut backend, &mut output, sleep(delay)).await;
            assert_eq!(outcome.exit_code(), 130);
            assert_eq!(start.elapsed(), delay);
            assert_eq!(output.flushes.len(), flushes);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn notify_cleanup_reserves_disconnect_and_does_not_restart_on_interrupt() {
        for (setup, cancel_ms, code, elapsed) in [
            (Step::Ready, 5500, 130, 7),
            (Step::Ready, 6500, 130, 7),
            (Step::Hang, 4500, 5, 6),
        ] {
            let mut backend = Fixture {
                subscribe: setup,
                unsubscribe: Step::Hang,
                disconnect: Step::Hang,
                ..target()
            };
            let start = Instant::now();
            let cancel = sleep(Duration::from_millis(cancel_ms));
            let outcome = notify(&mut backend, &mut Capture::default(), cancel).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            let cleanup = outcome.cleanup_error.unwrap().to_string();
            assert!(cleanup.contains("unsubscribe") && cleanup.contains("disconnect"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_unlisten_still_attempts_unsubscribe_exactly_once() {
        for delay in [0, 1] {
            let mut backend = target();
            backend.unsubscribe = Step::Hang;
            let c = gatt::Characteristic {
                uuid: "c".into(),
                notify: true,
                ..Default::default()
            };
            let mut sub = None;
            let deadline = Instant::now() + BUDGET;
            notification::start(&mut backend, &mut sub, ID, "a", &c, deadline, pending())
                .await
                .unwrap();
            let cancel = async {
                if delay != 0 {
                    sleep(Duration::from_secs(delay)).await;
                }
            };
            let mut result = notification::stop(&mut sub, &mut backend, deadline, cancel).await;
            assert!(matches!(result, Err(ScanError::Cancelled("unsubscribe"))));
            let _ = notification::close(&mut backend, sub, &mut result, ID, pending()).await;
            assert_eq!(
                backend.calls,
                ["stream", "subscribe", "unsubscribe", "disconnect"]
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn notify_failed_flush_stops_streaming_and_still_cleans_up() {
        let mut output = Capture {
            broken: true,
            ..Default::default()
        };
        let outcome = notify(&mut target(), &mut output, pending()).await;
        assert_eq!(outcome.exit_code(), 4);
        assert_eq!(output.flushes.len(), 1);
        assert!(outcome.result.unwrap_err().to_string().contains("stdout"));
    }

    async fn inspect(
        backend: &mut Fixture,
        selector: Selector<'_>,
        budget: Duration,
        window: Duration,
        cancel: impl Future<Output = ()>,
    ) -> Outcome<String> {
        let action = GattAction::Inspect;
        run_gatt(backend, selector, budget, window, action, cancel).await
    }

    fn read(service: Option<&str>) -> GattAction<'_> {
        GattAction::Read {
            service,
            characteristic: "c",
        }
    }

    fn service(uuid: &str, read: bool) -> Service {
        Service {
            uuid: uuid.into(),
            characteristics: vec![gatt::Characteristic {
                uuid: "c".into(),
                read,
                ..Default::default()
            }],
        }
    }

    #[tokio::test(start_paused = true)]
    async fn read_requires_a_unique_readable_characteristic() {
        let action = read(None);
        for (services, code) in [
            (vec![], 3),
            (vec![service("a", true), service("b", true)], 3),
            (vec![service("a", false)], 4),
        ] {
            let mut backend = target();
            backend.services = services;
            let by_id = Selector::Id(ID);
            let outcome = run_gatt(&mut backend, by_id, BUDGET, WINDOW, action, pending()).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(backend.calls, ["stop", "connect", "discover", "disconnect"]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn qualified_read_uses_remaining_budget_and_always_disconnects() {
        let action = read(Some("a"));
        for (read, cancel_at, code, elapsed) in [
            (Step::Ready, 20, 0, 9),
            (Step::Hang, 20, 5, 11),
            (Step::Wait(Duration::from_secs(1)), 9, 130, 10),
        ] {
            let mut backend = Fixture {
                services: vec![service("b", true), service("a", true)],
                discover: Step::Wait(Duration::from_secs(3)),
                read,
                disconnect: Step::Wait(Duration::from_secs(1)),
                ..target()
            };
            let start = Instant::now();
            let cancel = sleep(Duration::from_secs(cancel_at));
            let by_id = Selector::Id(ID);
            let outcome = run_gatt(&mut backend, by_id, BUDGET, WINDOW, action, cancel).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            assert_eq!(
                backend.calls,
                ["stop", "connect", "discover", "read", "disconnect"]
            );
            if code == 0 {
                assert_eq!(outcome.result.unwrap(), "00af\n");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn write_never_substitutes_mode_or_retries_an_uncertain_result() {
        let action = GattAction::Write {
            service: Some("a"),
            characteristic: "c",
            mode: WriteMode::WithoutResponse,
            value: &[0, 255],
        };
        for (supported, write, cancel_at, code, elapsed) in [
            (false, Step::Ready, 20, 4, 5),
            (true, Step::Ready, 20, 0, 5),
            (true, Step::Fail("rejected"), 20, 4, 5),
            (true, Step::Hang, 20, 5, 10),
            (true, Step::Hang, 7, 130, 7),
        ] {
            let mut selected = service("a", false);
            selected.characteristics[0].write = true;
            selected.characteristics[0].write_without_response = supported;
            let mut backend = Fixture {
                services: vec![service("b", false), selected],
                write,
                ..target()
            };
            let start = Instant::now();
            let cancel = sleep(Duration::from_secs(cancel_at));
            let by_id = Selector::Id(ID);
            let outcome = run_gatt(&mut backend, by_id, BUDGET, WINDOW, action, cancel).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            let mut expected = vec!["stop", "connect", "discover"];
            if supported {
                expected.push("write");
            }
            expected.push("disconnect");
            assert_eq!(backend.calls, expected);
            match outcome.result {
                Ok(text) => assert!(text.is_empty()),
                Err(error) => assert_eq!(error.to_string().contains(WRITE_WARNING), supported),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn inspect_stops_before_connecting_and_allows_empty_services() {
        let mut backend = target();
        let outcome = inspect(
            &mut backend,
            Selector::Name("Sensor"),
            BUDGET,
            WINDOW,
            pending(),
        )
        .await;
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(outcome.result.unwrap(), format!("Device {ID:?}\n"));
        assert_eq!(backend.calls, ["stop", "connect", "discover", "disconnect"]);
    }

    #[tokio::test(start_paused = true)]
    async fn inspect_does_not_connect_after_failed_or_expired_scan_transition() {
        for (stop, budget, code, elapsed, cleanup_error) in [
            (Step::Ready, WINDOW, 5, 5, false),
            (Step::Hang, BUDGET, 5, 12, true),
            (Step::Wait(WINDOW), BUDGET, 5, 10, false),
            (Step::Fail("stop failed"), BUDGET, 4, 5, false),
        ] {
            let mut backend = Fixture { stop, ..target() };
            let start = Instant::now();
            let outcome = inspect(&mut backend, Selector::Id(ID), budget, WINDOW, pending()).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            assert_eq!(backend.calls, ["stop"]);
            assert_eq!(outcome.cleanup_error.is_some(), cleanup_error);
            let error = outcome.result.unwrap_err().to_string();
            assert!(
                error.starts_with(r#"stop scan: device "dev\nid": "#),
                "{error}"
            );
        }
        let mut backend = Fixture {
            stop: Step::Fail("secondary"),
            ..target()
        };
        let outcome = inspect(
            &mut backend,
            Selector::Id("missing"),
            BUDGET,
            WINDOW,
            pending(),
        )
        .await;
        assert_eq!(outcome.exit_code(), 3);
        assert!(outcome.cleanup_error.is_some());
        assert_eq!(backend.calls, ["stop"]);
    }

    #[tokio::test(start_paused = true)]
    async fn inspect_shares_one_active_deadline_and_disconnects_after_partial_connect() {
        let delay = Step::Wait(Duration::from_secs(1));
        for (connect, discover, operation) in [
            (Step::Hang, Step::Ready, "connect"),
            (Step::Wait(Duration::from_secs(3)), Step::Ready, "connect"),
            (delay, Step::Hang, "discover services"),
        ] {
            let mut backend = Fixture {
                start: delay,
                stop: delay,
                connect,
                discover,
                disconnect: Step::Hang,
                ..target()
            };
            let start = Instant::now();
            let outcome = inspect(&mut backend, Selector::Id(ID), BUDGET, WINDOW, pending()).await;
            assert_eq!(start.elapsed(), BUDGET + Duration::from_secs(2));
            assert_eq!(outcome.exit_code(), 5);
            assert_eq!(
                outcome.result.unwrap_err().to_string(),
                format!("{operation}: device {ID:?}: timed out")
            );
            assert_eq!(
                outcome.cleanup_error.unwrap().to_string(),
                format!("disconnect: device {ID:?}: timed out")
            );
            assert_eq!(
                backend.calls.contains(&"discover"),
                operation == "discover services"
            );
            assert_eq!(backend.calls.last(), Some(&"disconnect"));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn inspect_preserves_primary_failure_over_disconnect_failure() {
        for (connect, discover, collision, code, reason) in [
            (Step::Fail("refused"), Step::Ready, false, 4, "refused"),
            (Step::Ready, Step::Fail("denied"), false, 4, "denied"),
            (Step::Ready, Step::Ready, true, 3, "duplicate service"),
            (Step::Ready, Step::Ready, false, 4, ""),
        ] {
            let mut backend = Fixture {
                connect,
                discover,
                collision,
                disconnect: Step::Fail("secondary"),
                ..target()
            };
            let outcome = inspect(&mut backend, Selector::Id(ID), BUDGET, WINDOW, pending()).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(
                outcome.cleanup_error.unwrap().to_string(),
                format!("disconnect: device {ID:?}: secondary")
            );
            assert_eq!(backend.calls.contains(&"discover"), reason != "refused");
            if reason.is_empty() {
                assert!(outcome.result.is_ok());
            } else {
                let error = outcome.result.unwrap_err().to_string();
                assert!(
                    error.contains(reason) && error.contains(&format!("{ID:?}")),
                    "{error}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn inspect_cancellation_wins_ready_ties_at_each_phase_and_never_restarts_cleanup() {
        let delay = Step::Wait(Duration::from_secs(1));
        for (when, expected, elapsed) in [
            (6, &["stop"][..], 6),
            (7, &["stop", "connect", "disconnect"], 9),
            (8, &["stop", "connect", "discover", "disconnect"], 10),
            (9, &["stop", "connect", "discover", "disconnect"], 10),
        ] {
            let mut backend = Fixture {
                stop: delay,
                connect: delay,
                discover: delay,
                disconnect: Step::Hang,
                ..target()
            };
            let start = Instant::now();
            let outcome = inspect(
                &mut backend,
                Selector::Id(ID),
                BUDGET,
                WINDOW,
                sleep(Duration::from_secs(when)),
            )
            .await;
            assert_eq!(outcome.exit_code(), 130);
            assert_eq!(backend.calls, expected);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            assert_eq!(outcome.cleanup_error.is_some(), when != 6);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn interrupt_while_disconnecting_preserves_an_earlier_collision() {
        let mut backend = Fixture {
            collision: true,
            disconnect: Step::Hang,
            ..target()
        };
        let start = Instant::now();
        let cancel = sleep(WINDOW + Duration::from_secs(1));
        let outcome = inspect(&mut backend, Selector::Id(ID), BUDGET, WINDOW, cancel).await;
        assert_eq!(outcome.exit_code(), 3);
        assert!(outcome.cleanup_error.is_some());
        assert_eq!(start.elapsed(), WINDOW + Duration::from_secs(2));
        assert_eq!(backend.calls, ["stop", "connect", "discover", "disconnect"]);
    }

    #[tokio::test(start_paused = true)]
    async fn picker_has_independent_setup_collection_and_stop_budgets() {
        let budget = Duration::from_secs(4);
        let delay = Step::Wait(Duration::from_secs(3));
        let mut backend = Fixture {
            start: delay,
            stop: delay,
            ..target()
        };
        let first = backend.events[0].clone().unwrap();
        backend.events.push_back(Ok(first.clone()));
        let start = Instant::now();
        let outcome = session_scan(&mut backend, budget, WINDOW, pending()).await;
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(outcome.result.unwrap(), [first.clone(), first]);
        assert_eq!(start.elapsed(), Duration::from_secs(11));
        assert!(backend.stop_finished);
        assert_eq!(backend.calls, ["stop"]);
    }

    #[tokio::test(start_paused = true)]
    async fn picker_failure_preserves_primary_and_bounds_the_same_stop_attempt() {
        let budget = Duration::from_secs(3);
        for (start, stop, interrupt, code, elapsed, secondary) in [
            (Step::Hang, Step::Hang, 10, 5, 5, true),
            (Step::Ready, Step::Fail("stop failed"), 10, 4, 5, false),
            (Step::Ready, Step::Hang, 20, 5, 10, true),
            (Step::Ready, Step::Hang, 6, 130, 8, true),
            (Step::Ready, Step::Wait(budget), 6, 130, 8, false),
        ] {
            let mut backend = Fixture {
                start,
                stop,
                ..target()
            };
            let begin = Instant::now();
            let cancel = sleep(Duration::from_secs(interrupt));
            tokio::pin!(cancel);
            let outcome = session_scan(&mut backend, budget, WINDOW, &mut cancel).await;
            assert_eq!(outcome.exit_code(), code);
            assert!(outcome.result.is_err());
            assert_eq!(outcome.cleanup_error.is_some(), secondary);
            assert_eq!(begin.elapsed(), Duration::from_secs(elapsed));
            assert_eq!(backend.calls, ["stop"]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn full_window_preserves_raw_values_and_duplicate_ids() {
        let first = Advertisement {
            id: "opaque:id".into(),
            name: None,
            rssi: None,
            manufacturer_ids: Vec::new(),
        };
        let second = Advertisement {
            name: Some("Sensor".into()),
            rssi: Some(-70),
            ..first.clone()
        };
        let expected = vec![first, second];
        let mut backend = Fixture {
            start: Step::Wait(Duration::from_secs(2)),
            events: expected.clone().into_iter().map(Ok).collect(),
            ..Fixture::default()
        };
        let start = Instant::now();
        let outcome = scan(&mut backend, WINDOW, pending()).await;
        assert_eq!(outcome.exit_code(), 0);
        assert_eq!(outcome.result.unwrap(), expected);
        assert_eq!(start.elapsed(), Duration::from_secs(7));
        assert_eq!(backend.stops, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn ready_advertisements_do_not_starve_the_deadline_driver() {
        const COUNT: usize = 10_000;
        let event = Advertisement {
            id: "ready".into(),
            name: None,
            rssi: None,
            manufacturer_ids: Vec::new(),
        };
        let mut backend = Fixture {
            events: std::iter::repeat_n(Ok(event), COUNT).collect(),
            ..Fixture::default()
        };
        let advance = tokio::spawn(async { tokio::time::advance(WINDOW).await });
        let outcome = scan(&mut backend, WINDOW, pending()).await;
        advance.await.unwrap();
        assert_eq!(outcome.exit_code(), 0);
        assert!(
            outcome.result.unwrap().len() < COUNT,
            "deadline driver was starved"
        );
        assert_eq!(backend.stops, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn empty_window_succeeds_and_setup_timeout_still_cleans_up() {
        for (setup, code, elapsed) in [(Step::Ready, 0, 5), (Step::Hang, 5, 5)] {
            let mut backend = Fixture {
                start: setup,
                ..Fixture::default()
            };
            let start = Instant::now();
            let outcome = scan(&mut backend, WINDOW, pending()).await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(elapsed));
            assert_eq!((backend.starts, backend.stops), (1, 1));
            if code == 0 {
                assert_eq!(outcome.result.unwrap(), []);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn setup_and_collection_failures_keep_operation_context() {
        for (setup, events, operation) in [
            (Step::Fail("denied"), VecDeque::new(), "start scan"),
            (Step::Ready, VecDeque::from([Err("denied".into())]), "scan"),
        ] {
            let mut backend = Fixture {
                start: setup,
                events,
                ..Fixture::default()
            };
            let outcome = scan(&mut backend, WINDOW, pending()).await;
            assert_eq!(
                outcome.result,
                Err(backend_error(operation, "denied".into()))
            );
            assert_eq!(outcome.exit_code(), 4);
            assert_eq!(backend.stops, 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_failure_is_secondary_and_always_bounded() {
        for (setup, code) in [
            (Step::Ready, 4),
            (Step::Fail("primary"), 4),
            (Step::Hang, 5),
        ] {
            for stop in [Step::Fail("cleanup"), Step::Hang] {
                let mut backend = Fixture {
                    start: setup,
                    stop,
                    ..Fixture::default()
                };
                let start = Instant::now();
                let outcome = scan(&mut backend, WINDOW, pending()).await;
                assert_eq!(outcome.exit_code(), code);
                assert!(outcome.cleanup_error.is_some());
                assert!(start.elapsed() <= WINDOW + Duration::from_secs(2));
                if matches!(setup, Step::Fail(_)) {
                    assert_eq!(
                        outcome.result,
                        Err(backend_error("start scan", "primary".into()))
                    );
                }
                assert_eq!(backend.stops, 1);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancellation_wins_ready_ties_without_starting_new_work() {
        let mut backend = Fixture::default();
        let outcome = scan(&mut backend, WINDOW, async {}).await;
        assert_eq!(outcome.exit_code(), 130);
        assert_eq!((backend.starts, backend.stops), (0, 0));
        let outcome = scan(&mut backend, WINDOW, sleep(WINDOW)).await;
        assert_eq!(outcome.result, Err(ScanError::Cancelled("scan")));
        assert_eq!(backend.stops, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn one_cancellation_future_spans_setup_and_collection() {
        for setup in [Step::Hang, Step::Wait(Duration::from_secs(2))] {
            let mut backend = Fixture {
                start: setup,
                stop: Step::Fail("cleanup"),
                ..Fixture::default()
            };
            let start = Instant::now();
            let outcome = scan(&mut backend, WINDOW, sleep(Duration::from_secs(3))).await;
            assert_eq!(outcome.exit_code(), 130);
            assert_eq!(outcome.result, Err(ScanError::Cancelled("scan")));
            assert!(outcome.cleanup_error.is_some());
            assert_eq!(start.elapsed(), Duration::from_secs(3));
            assert_eq!(backend.stops, 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_cancellation_does_not_restart_stop_or_its_deadline() {
        for stop in [Step::Wait(Duration::from_millis(1500)), Step::Hang] {
            let mut backend = Fixture {
                stop,
                ..Fixture::default()
            };
            let start = Instant::now();
            let outcome = scan(&mut backend, WINDOW, sleep(Duration::from_secs(6))).await;
            assert_eq!(outcome.exit_code(), 130);
            assert_eq!(backend.stops, 1);
            assert!(start.elapsed() <= Duration::from_secs(7));
            assert_eq!(backend.stop_finished, matches!(stop, Step::Wait(_)));
        }
        let mut backend = Fixture {
            start: Step::Fail("primary"),
            stop: Step::Hang,
            ..Fixture::default()
        };
        let start = Instant::now();
        let outcome = scan(&mut backend, WINDOW, sleep(Duration::from_secs(1))).await;
        assert_eq!(
            outcome.result,
            Err(backend_error("start scan", "primary".into()))
        );
        assert_eq!(outcome.exit_code(), 4);
        assert_eq!(
            outcome.cleanup_error,
            Some(ScanError::Timeout("stop scan".into()))
        );
        assert_eq!(start.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn resolution_requires_a_complete_window_inside_the_work_budget() {
        for (setup, budget, code) in [(0, 5, 0), (2, 6, 5), (2, 7, 0)] {
            let mut backend = Fixture {
                start: Step::Wait(Duration::from_secs(setup)),
                events: VecDeque::from([Ok(Advertisement {
                    id: "id".into(),
                    name: Some("Sensor".into()),
                    rssi: None,
                    manufacturer_ids: Vec::new(),
                })]),
                ..Fixture::default()
            };
            let start = Instant::now();
            let outcome = resolve(
                &mut backend,
                Selector::Name("Sensor"),
                Duration::from_secs(budget),
                WINDOW,
                pending(),
            )
            .await;
            assert_eq!(outcome.exit_code(), code);
            assert_eq!(start.elapsed(), Duration::from_secs(budget));
            assert_eq!(backend.stops, 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn selection_failure_precedes_cleanup_failure_and_cancellation() {
        for stop in [Step::Fail("cleanup"), Step::Hang] {
            let mut backend = Fixture {
                stop,
                ..Fixture::default()
            };
            let outcome = resolve(
                &mut backend,
                Selector::Name("missing"),
                Duration::from_secs(10),
                WINDOW,
                sleep(Duration::from_secs(6)),
            )
            .await;
            assert_eq!(outcome.exit_code(), 3);
            assert!(matches!(
                outcome.result,
                Err(ScanError::Selection(SelectionError::Missing { .. }))
            ));
            assert!(outcome.cleanup_error.is_some());
            assert_eq!(backend.stops, 1);
        }
    }
}
