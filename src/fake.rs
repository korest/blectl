mod bench;

use crate::{
    backend::{
        Advertisement, DiscoveryError, GattBackend, Outcome, ReadError, ScanBackend, ScanOutcome,
        run_gatt,
    },
    devices::Selector,
    gatt::{Characteristic, Service},
    notification::{Events, NotificationBackend, Value},
    runtime,
    session::Invalidation,
};
use std::{collections::VecDeque, future::pending, sync::Arc, time::Duration};
use tokio::sync::Notify;

#[derive(Clone, Copy, Debug)]
pub enum Scenario {
    Empty,
    Bench,
    Populated,
    Session,
    SessionLive,
    SessionRescan,
    SessionLost,
    SessionLossOnSignal,
    SessionFlapping,
    SessionReadLost,
    SessionReadInterrupted,
    SessionInventory,
    SessionServices,
    SessionInvalidated,
    SessionAdapterUnavailable,
    SessionStreamEnded,
    SessionWriteLost,
    SessionListenLost,
    SessionRetry,
    SessionReconnectTimeout,
    SessionReconnectWait,
    SessionReconnectCollision,
    SessionGone,
    EmptyServices,
    ConnectError,
    ConnectTimeout,
    DiscoveryError,
    DiscoveryTimeout,
    DiscoveryCollision,
    CancelDiscovery,
    DisconnectError,
    WriteTrace,
    WriteError,
    WriteTimeout,
    CancelWrite,
    WithResponseOnly,
    WithoutResponseOnly,
    ReadEmpty,
    ReadAttError,
    ReadError,
    ReadTimeout,
    CancelRead,
    Notify,
    NotifyQuiet,
    NotifyError,
    NotifyEnd,
    NotifyUnsupported,
    NotifySignal,
    SubscribeError,
    SubscribeTimeout,
    UnsubscribeError,
    UnsubscribeTimeout,
    CrossService,
    DuplicateService,
    DuplicateCharacteristic,
    ManufacturerHints,
    LateNameDuplicate,
    SetupDelay,
    PopulatedCleanupError,
    StartError,
    ScanError,
    StartTimeout,
    Cancel,
    CleanupError,
    CleanupTimeout,
    TimeoutCleanupError,
    CancelCleanupError,
    CancelDuringCleanup,
    NoAdapter,
    MultipleAdapters,
    PoweredOff,
    PermissionDenied,
    WaitForSignal,
    SignalRegistrationFailure,
}

pub const SIGNAL_READY: &str = "fixture: scan ready";
pub const SIGNAL_CLEANUP: &str = "fixture: scan stopped";

impl Scenario {
    pub fn parse(name: &str) -> Result<Self, &'static str> {
        match name {
            "empty" => Ok(Self::Empty),
            "bench" => Ok(Self::Bench),
            "populated" => Ok(Self::Populated),
            "session" => Ok(Self::Session),
            "session-live" => Ok(Self::SessionLive),
            "session-rescan" => Ok(Self::SessionRescan),
            "session-lost" => Ok(Self::SessionLost),
            #[cfg(unix)]
            "session-loss-on-signal" => Ok(Self::SessionLossOnSignal),
            "session-flapping" => Ok(Self::SessionFlapping),
            "session-read-lost" => Ok(Self::SessionReadLost),
            "session-read-interrupted" => Ok(Self::SessionReadInterrupted),
            "session-inventory" => Ok(Self::SessionInventory),
            "session-services" => Ok(Self::SessionServices),
            "session-invalidated" => Ok(Self::SessionInvalidated),
            "session-adapter-unavailable" => Ok(Self::SessionAdapterUnavailable),
            "session-stream-ended" => Ok(Self::SessionStreamEnded),
            "session-write-lost" => Ok(Self::SessionWriteLost),
            "session-listen-lost" => Ok(Self::SessionListenLost),
            "session-retry" => Ok(Self::SessionRetry),
            "session-reconnect-timeout" => Ok(Self::SessionReconnectTimeout),
            "session-reconnect-wait" => Ok(Self::SessionReconnectWait),
            "session-reconnect-collision" => Ok(Self::SessionReconnectCollision),
            "session-gone" => Ok(Self::SessionGone),
            "empty-services" => Ok(Self::EmptyServices),
            "connect-error" => Ok(Self::ConnectError),
            "connect-timeout" => Ok(Self::ConnectTimeout),
            "discovery-error" => Ok(Self::DiscoveryError),
            "discovery-timeout" => Ok(Self::DiscoveryTimeout),
            "discovery-collision" => Ok(Self::DiscoveryCollision),
            "cancel-discovery" => Ok(Self::CancelDiscovery),
            "disconnect-error" => Ok(Self::DisconnectError),
            "write-trace" => Ok(Self::WriteTrace),
            "write-error" => Ok(Self::WriteError),
            "write-timeout" => Ok(Self::WriteTimeout),
            "cancel-write" => Ok(Self::CancelWrite),
            "with-response-only" => Ok(Self::WithResponseOnly),
            "without-response-only" => Ok(Self::WithoutResponseOnly),
            "read-empty" => Ok(Self::ReadEmpty),
            "read-att-error" => Ok(Self::ReadAttError),
            "read-error" => Ok(Self::ReadError),
            "read-timeout" => Ok(Self::ReadTimeout),
            "cancel-read" => Ok(Self::CancelRead),
            "notify" => Ok(Self::Notify),
            "notify-quiet" => Ok(Self::NotifyQuiet),
            "notify-error" => Ok(Self::NotifyError),
            "notify-end" => Ok(Self::NotifyEnd),
            "notify-unsupported" => Ok(Self::NotifyUnsupported),
            "notify-signal" => Ok(Self::NotifySignal),
            "subscribe-error" => Ok(Self::SubscribeError),
            "subscribe-timeout" => Ok(Self::SubscribeTimeout),
            "unsubscribe-error" => Ok(Self::UnsubscribeError),
            "unsubscribe-timeout" => Ok(Self::UnsubscribeTimeout),
            "cross-service" => Ok(Self::CrossService),
            "duplicate-service" => Ok(Self::DuplicateService),
            "duplicate-characteristic" => Ok(Self::DuplicateCharacteristic),
            "manufacturer-hints" => Ok(Self::ManufacturerHints),
            "late-name-duplicate" => Ok(Self::LateNameDuplicate),
            "setup-delay" => Ok(Self::SetupDelay),
            "populated-cleanup-error" => Ok(Self::PopulatedCleanupError),
            "start-error" => Ok(Self::StartError),
            "scan-error" => Ok(Self::ScanError),
            "start-timeout" => Ok(Self::StartTimeout),
            "cancel" => Ok(Self::Cancel),
            "cleanup-error" => Ok(Self::CleanupError),
            "cleanup-timeout" => Ok(Self::CleanupTimeout),
            "timeout-cleanup-error" => Ok(Self::TimeoutCleanupError),
            "cancel-cleanup-error" => Ok(Self::CancelCleanupError),
            "cancel-during-cleanup" => Ok(Self::CancelDuringCleanup),
            "no-adapter" => Ok(Self::NoAdapter),
            "multiple-adapters" => Ok(Self::MultipleAdapters),
            "powered-off" => Ok(Self::PoweredOff),
            "permission-denied" => Ok(Self::PermissionDenied),
            "wait-for-signal" => Ok(Self::WaitForSignal),
            "signal-registration-failure" => Ok(Self::SignalRegistrationFailure),
            _ => Err("unknown test scenario"),
        }
    }

    fn traces_session(self) -> bool {
        matches!(
            self,
            Self::Session
                | Self::ReadAttError
                | Self::SessionLive
                | Self::SessionRescan
                | Self::SessionLost
                | Self::SessionLossOnSignal
                | Self::SessionFlapping
                | Self::SessionReadLost
                | Self::SessionReadInterrupted
                | Self::SessionInventory
                | Self::SessionServices
                | Self::SessionInvalidated
                | Self::SessionAdapterUnavailable
                | Self::SessionStreamEnded
                | Self::SessionWriteLost
                | Self::SessionListenLost
                | Self::SessionRetry
                | Self::SessionReconnectTimeout
                | Self::SessionReconnectWait
                | Self::SessionReconnectCollision
                | Self::SessionGone
        )
    }

    fn traces_writes(self) -> bool {
        matches!(
            self,
            Self::WriteTrace
                | Self::WriteError
                | Self::WriteTimeout
                | Self::CancelWrite
                | Self::WithResponseOnly
                | Self::WithoutResponseOnly
        ) || self.traces_session()
    }

    pub fn run(self, window: Duration) -> std::io::Result<ScanOutcome> {
        self.runtime().and_then(|runtime| {
            runtime.block_on(async {
                let mut failure = None;
                let outcome = crate::session::standalone_scan(
                    &mut FakeBackend::new(self),
                    window,
                    self.cancellation(window, &mut failure),
                )
                .await;
                failure.map_or(Ok(outcome), Err)
            })
        })
    }

    pub fn run_gatt(
        self,
        selector: Selector<'_>,
        budget: Duration,
        window: Duration,
        action: crate::backend::GattAction<'_>,
    ) -> std::io::Result<Outcome<String>> {
        self.runtime()?.block_on(async {
            let mut failure = None;
            let mut backend = FakeBackend::new(self);
            let outcome = run_gatt(
                &mut backend,
                selector,
                budget,
                window,
                action,
                self.cancellation(window, &mut failure),
            )
            .await;
            if backend.read_calls > 1 || (backend.read_calls > 0 && outcome.exit_code() != 0) {
                eprintln!("fixture: read attempts: {}", backend.read_calls);
            }
            failure.map_or(Ok(outcome), Err)
        })
    }

    pub fn session(
        self,
        budget: Duration,
        window: Duration,
        fixture: &str,
    ) -> std::io::Result<Outcome<()>> {
        // Let the terminal harness interrupt a pending connection or write with a real SIGINT.
        let runtime = if matches!(
            self,
            Self::ConnectTimeout
                | Self::CancelWrite
                | Self::SessionLive
                | Self::SessionReconnectWait
        ) {
            runtime::build()?
        } else {
            self.runtime()?
        };
        runtime.block_on(async {
            let mut failure = None;
            let mut backend = FakeBackend::new(self);
            // The spinner leaves the cursor at the end of its frame on stderr.
            if std::env::var("TERM").as_deref() != Ok("dumb") {
                backend.stage_break = "\n";
            }
            let outcome = crate::session::run(
                &mut backend,
                budget,
                window,
                fixture,
                runtime::interrupt(runtime::session_signal(), &mut failure),
            )
            .await;
            failure.map_or(Ok(outcome), Err)
        })
    }

    fn runtime(self) -> std::io::Result<tokio::runtime::Runtime> {
        if matches!(self, Self::WaitForSignal | Self::NotifySignal) {
            return runtime::build();
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .start_paused(true)
            .build()
    }

    async fn cancellation(self, window: Duration, failure: &mut Option<std::io::Error>) {
        if matches!(self, Self::WaitForSignal | Self::NotifySignal) {
            return runtime::interrupt(tokio::signal::ctrl_c(), failure).await;
        }
        if matches!(self, Self::SignalRegistrationFailure) {
            return runtime::interrupt(
                async { Err(std::io::Error::other("fixture signal registration failed")) },
                failure,
            )
            .await;
        }
        let delay = match self {
            Self::Cancel | Self::CancelCleanupError => Duration::from_secs(1),
            Self::CancelDuringCleanup
            | Self::CancelDiscovery
            | Self::CancelRead
            | Self::CancelWrite => window + Duration::from_secs(1),
            _ => return pending().await,
        };
        tokio::time::sleep(delay).await;
    }
}

struct FakeBackend {
    scenario: Scenario,
    lamp: Option<bench::Lamp>,
    stage_break: &'static str,
    scanned: bool,
    observations: VecDeque<Advertisement>,
    read_calls: usize,
    connections: usize,
    loss: Arc<Notify>,
    events: Option<tokio::sync::mpsc::Sender<Result<Value, String>>>,
    listening: Option<(String, String)>,
}

impl FakeBackend {
    fn new(scenario: Scenario) -> Self {
        Self {
            scenario,
            lamp: None,
            stage_break: "",
            scanned: false,
            observations: VecDeque::new(),
            read_calls: 0,
            connections: 0,
            loss: Arc::default(),
            events: None,
            listening: None,
        }
    }

    fn observations(scenario: Scenario) -> VecDeque<Advertisement> {
        if matches!(scenario, Scenario::Bench) {
            return bench::observations();
        }
        if matches!(
            scenario,
            Scenario::Populated
                | Scenario::SetupDelay
                | Scenario::PopulatedCleanupError
                | Scenario::EmptyServices
                | Scenario::ConnectError
                | Scenario::ConnectTimeout
                | Scenario::DiscoveryError
                | Scenario::DiscoveryTimeout
                | Scenario::DiscoveryCollision
                | Scenario::CancelDiscovery
                | Scenario::DisconnectError
                | Scenario::ReadError
                | Scenario::ReadTimeout
                | Scenario::CancelRead
                | Scenario::ReadEmpty
                | Scenario::Notify
                | Scenario::NotifyQuiet
                | Scenario::NotifyError
                | Scenario::NotifyEnd
                | Scenario::NotifyUnsupported
                | Scenario::NotifySignal
                | Scenario::SubscribeError
                | Scenario::SubscribeTimeout
                | Scenario::UnsubscribeError
                | Scenario::UnsubscribeTimeout
                | Scenario::CrossService
                | Scenario::DuplicateService
                | Scenario::DuplicateCharacteristic
        ) || scenario.traces_writes()
        {
            [
                ("z-device", Some("Original"), Some(-80)),
                ("a-device", Some("Twin"), None),
                ("z-device", Some("Updated"), None),
                ("a-device", None, Some(-55)),
                ("b-device", Some("Twin"), Some(-60)),
                ("unnamed", None, None),
                (
                    "id\\line\n\t",
                    Some("sensor\\path\n\t\u{1b}[31m"),
                    Some(-42),
                ),
                ("z-device", None, Some(-30)),
            ]
            .into_iter()
            .map(|(id, name, rssi)| Advertisement {
                id: id.into(),
                name: name.map(str::to_owned),
                rssi,
                manufacturer_ids: Vec::new(),
            })
            .collect()
        } else if matches!(scenario, Scenario::ManufacturerHints) {
            [
                ("a-unnamed", None, Some(-42), vec![0x004c]),
                ("b-unknown", None, None, vec![0xabcd]),
                ("c-named", Some("Sensor"), Some(-60), vec![0x0075]),
                ("d-missing", None, None, Vec::new()),
                ("a-unnamed", None, None, vec![0x004c, 0x0006]),
                ("a-unnamed", None, None, Vec::new()),
            ]
            .into_iter()
            .map(|(id, name, rssi, manufacturer_ids)| Advertisement {
                id: id.into(),
                name: name.map(str::to_owned),
                rssi,
                manufacturer_ids,
            })
            .collect()
        } else if matches!(scenario, Scenario::LateNameDuplicate) {
            ["z-late", "a\nlate"]
                .into_iter()
                .map(|id| Advertisement {
                    id: id.into(),
                    name: Some("Late".into()),
                    rssi: None,
                    manufacturer_ids: Vec::new(),
                })
                .collect()
        } else {
            VecDeque::new()
        }
    }
}

impl ScanBackend for FakeBackend {
    async fn start_scan(&mut self) -> Result<(), String> {
        self.observations = Self::observations(self.scenario);
        if self.scanned && matches!(self.scenario, Scenario::SessionRescan) {
            self.observations.retain(|device| device.id == "z-device");
        }
        self.scanned = true;
        if self.scenario.traces_session() {
            eprintln!("{}fixture: start", self.stage_break);
        }
        match self.scenario {
            Scenario::NoAdapter => Err("No Bluetooth adapter is available; enable Bluetooth and retry".into()),
            Scenario::MultipleAdapters => Err("Found 2 Bluetooth adapters; exactly one adapter is supported".into()),
            Scenario::PoweredOff => Err("Bluetooth is powered off; turn it on and retry".into()),
            Scenario::PermissionDenied => Err("Bluetooth permission denied; grant Bluetooth access to this terminal or application".into()),
            Scenario::WaitForSignal | Scenario::SignalRegistrationFailure => {
                eprintln!("{SIGNAL_READY}");
                Ok(())
            }
            Scenario::StartError => Err("fixture adapter unavailable".into()),
            Scenario::StartTimeout | Scenario::TimeoutCleanupError => pending().await,
            Scenario::SetupDelay => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn next_advertisement(&mut self) -> Result<Advertisement, String> {
        if matches!(self.scenario, Scenario::LateNameDuplicate) && self.observations.len() == 1 {
            tokio::time::sleep(Duration::from_secs(4)).await;
        }
        if let Some(observation) = self.observations.pop_front() {
            return Ok(observation);
        }
        match self.scenario {
            Scenario::ScanError => Err("fixture scan failed".into()),
            _ => pending().await,
        }
    }

    async fn stop_scan(&mut self) -> Result<(), String> {
        if self.scenario.traces_session() {
            eprintln!("{}fixture: stop", self.stage_break);
        }
        match self.scenario {
            Scenario::WaitForSignal | Scenario::SignalRegistrationFailure => {
                eprintln!("{SIGNAL_CLEANUP}");
                Ok(())
            }
            Scenario::CleanupError
            | Scenario::PopulatedCleanupError
            | Scenario::TimeoutCleanupError
            | Scenario::CancelCleanupError => Err("fixture cleanup failed".into()),
            Scenario::CleanupTimeout | Scenario::CancelDuringCleanup => pending().await,
            _ => Ok(()),
        }
    }
}

impl GattBackend for FakeBackend {
    async fn connect(&mut self, id: &str) -> Result<(), String> {
        self.connections += 1;
        if self.scenario.traces_session() {
            eprintln!("{}fixture: connect {}", self.stage_break, id.escape_debug());
        }
        match self.scenario {
            Scenario::Bench => {
                self.lamp = Some(bench::Lamp::connect(id)?);
                Ok(())
            }
            Scenario::SessionGone => Err("device disappeared".into()),
            Scenario::SessionRetry if self.connections == 2 => Err("connection refused".into()),
            Scenario::SessionReconnectWait if self.connections == 2 => pending().await,
            Scenario::SessionReconnectTimeout if self.connections == 2 => {
                // Together with discovery this exceeds a shared one-second deadline.
                tokio::time::sleep(Duration::from_millis(700)).await;
                Ok(())
            }
            Scenario::ConnectError => Err("connection refused".into()),
            Scenario::ConnectTimeout => pending().await,
            _ => Ok(()),
        }
    }

    async fn discover(&mut self) -> Result<Vec<Service>, DiscoveryError> {
        if self.scenario.traces_session() {
            eprintln!("{}fixture: discover", self.stage_break);
        }
        match self.scenario {
            Scenario::Bench => return Ok(bench::services()),
            Scenario::SessionReconnectTimeout if self.connections == 2 => {
                tokio::time::sleep(Duration::from_millis(700)).await;
            }
            Scenario::EmptyServices => return Ok(Vec::new()),
            Scenario::DiscoveryError => {
                return Err(DiscoveryError::Failed("permission denied".into()));
            }
            Scenario::DiscoveryTimeout | Scenario::CancelDiscovery => return pending().await,
            Scenario::DiscoveryCollision => {
                return Err(DiscoveryError::Collision(
                    "duplicate service 0000180f-0000-1000-8000-00805f9b34fb".into(),
                ));
            }
            _ => {}
        }
        let mut services = vec![
            Service {
                uuid: "0000180f-0000-1000-8000-00805f9b34fb".into(),
                characteristics: vec![Characteristic {
                    uuid: "00002a19-0000-1000-8000-00805f9b34fb".into(),
                    read: true,
                    notify: !matches!(self.scenario, Scenario::NotifyUnsupported),
                    ..Default::default()
                }],
            },
            Service {
                uuid: "00001810-0000-1000-8000-00805f9b34fb".into(),
                characteristics: vec![Characteristic {
                    uuid: "00002a35-0000-1000-8000-00805f9b34fb".into(),
                    write: !matches!(self.scenario, Scenario::WithoutResponseOnly),
                    write_without_response: !matches!(self.scenario, Scenario::WithResponseOnly),
                    indicate: true,
                    ..Default::default()
                }],
            },
            Service {
                uuid: "00001811-0000-1000-8000-00805f9b34fb".into(),
                characteristics: vec![],
            },
        ];
        let level = services[0].characteristics[0].clone();
        match self.scenario {
            Scenario::ReadAttError => services[1].characteristics[0].read = true,
            Scenario::SessionInventory if self.connections == 2 => {
                services[0].characteristics[0].notify = false;
            }
            Scenario::SessionReconnectCollision if self.connections == 2 => {
                services.push(services[0].clone());
            }
            Scenario::DuplicateService => services.push(services[0].clone()),
            Scenario::DuplicateCharacteristic => services[0].characteristics.push(level),
            Scenario::CrossService => services[1].characteristics.push(level),
            _ => {}
        }
        Ok(services)
    }

    async fn read(&mut self, service: &str, characteristic: &str) -> Result<Vec<u8>, ReadError> {
        if let Some(lamp) = &self.lamp {
            return lamp
                .read(service, characteristic)
                .map_err(ReadError::Failed);
        }
        self.read_calls += 1;
        if self.scenario.traces_session() {
            eprintln!("fixture: read {service} {characteristic}");
        }
        match self.scenario {
            Scenario::SessionReadInterrupted if self.connections == 1 => {
                self.loss.notify_one();
                return Err("request interrupted".into());
            }
            Scenario::SessionReadLost | Scenario::SessionInventory if self.connections == 1 => {
                self.loss.notify_one();
            }
            Scenario::ReadEmpty => return Ok(vec![]),
            Scenario::ReadAttError if characteristic == "00002a19-0000-1000-8000-00805f9b34fb" => {
                return Err(ReadError::Att {
                    domain: "CBATTErrorDomain".into(),
                    code: 0x80,
                    message: "Unknown ATT error.".into(),
                });
            }
            Scenario::ReadAttError if characteristic == "00002a35-0000-1000-8000-00805f9b34fb" => {
                return Ok(b"ok".to_vec());
            }
            Scenario::ReadError => return Err("fixture read failed".into()),
            Scenario::ReadTimeout | Scenario::CancelRead => return pending().await,
            _ => {}
        }
        if characteristic == "00002a19-0000-1000-8000-00805f9b34fb" {
            match service {
                "0000180f-0000-1000-8000-00805f9b34fb" if self.scenario.traces_session() => {
                    return Ok(b"ok".to_vec());
                }
                "0000180f-0000-1000-8000-00805f9b34fb" => return Ok(vec![0, 10, 255]),
                "00001810-0000-1000-8000-00805f9b34fb"
                    if matches!(self.scenario, Scenario::CrossService) =>
                {
                    return Ok(vec![254, 1]);
                }
                _ => {}
            }
        }
        Err("unexpected fixture read".into())
    }

    async fn write(
        &mut self,
        service: &str,
        characteristic: &str,
        mode: crate::gatt::WriteMode,
        value: &[u8],
    ) -> Result<(), String> {
        if let Some(lamp) = &mut self.lamp {
            let changed = lamp.write(service, characteristic, mode, value)?;
            if changed
                && let Some((s, c)) = &self.listening
                && bench::is_state(s, c)
            {
                self.emit(s, c, value)?;
            }
            return Ok(());
        }
        if self.scenario.traces_writes() {
            eprintln!("fixture: write {service} {characteristic} {mode} {value:?}");
        }
        if service != "00001810-0000-1000-8000-00805f9b34fb"
            || characteristic != "00002a35-0000-1000-8000-00805f9b34fb"
        {
            return Err("unexpected fixture write".into());
        }
        match self.scenario {
            Scenario::SessionWriteLost if self.connections == 1 => {
                self.loss.notify_one();
                pending().await
            }
            Scenario::WriteError => Err("value too long".into()),
            Scenario::WriteTimeout | Scenario::CancelWrite => pending().await,
            _ => self
                .listening
                .as_ref()
                .map_or(Ok(()), |(s, c)| self.emit(s, c, value)),
        }
    }

    async fn disconnect(&mut self) -> Result<(), String> {
        if matches!(
            self.scenario,
            Scenario::ConnectError
                | Scenario::ConnectTimeout
                | Scenario::DiscoveryError
                | Scenario::DiscoveryTimeout
                | Scenario::DiscoveryCollision
                | Scenario::CancelDiscovery
                | Scenario::DisconnectError
                | Scenario::ReadError
                | Scenario::ReadTimeout
                | Scenario::CancelRead
                | Scenario::NotifyEnd
                | Scenario::NotifyUnsupported
        ) || self.scenario.traces_writes()
            || (self.events.is_some() && self.lamp.is_none())
        {
            eprintln!("fixture: disconnect");
        }
        self.listening = None;
        self.events = None;
        if matches!(self.scenario, Scenario::DisconnectError) {
            return Err("fixture disconnect failed".into());
        }
        Ok(())
    }
}

impl FakeBackend {
    fn emit(&self, service: &str, characteristic: &str, value: &[u8]) -> Result<(), String> {
        self.events
            .as_ref()
            .ok_or("missing notification stream")?
            .try_send(Ok(Value {
                service: service.into(),
                characteristic: characteristic.into(),
                value: value.into(),
            }))
            .map_err(|e| e.to_string())
    }
}

impl NotificationBackend for FakeBackend {
    async fn notifications(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> Result<Events, String> {
        if !matches!(self.scenario, Scenario::NotifySignal | Scenario::Bench) {
            eprintln!("fixture: notifications");
        }
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        self.events = Some(tx);
        let mut ticks = matches!(self.scenario, Scenario::SessionLive)
            .then(|| tokio::time::interval(Duration::from_secs(1)));
        let (service, characteristic) = (service.to_owned(), characteristic.to_owned());
        let mut counter = 0u8;
        Ok(Box::new(move |cx| {
            if let Some(timer) = &mut ticks
                && timer.poll_tick(cx).is_ready()
            {
                counter = counter.wrapping_add(1);
                return std::task::Poll::Ready(Ok(Value {
                    service: service.clone(),
                    characteristic: characteristic.clone(),
                    value: vec![counter],
                }));
            }
            rx.poll_recv(cx)
                .map(|item| item.unwrap_or_else(|| Err("notification stream ended".into())))
        }))
    }

    async fn subscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
        use Scenario::*;
        if !matches!(self.scenario, NotifySignal | Bench) {
            eprintln!("fixture: subscribe {service} {characteristic}");
        }
        self.listening = Some((service.into(), characteristic.into()));
        let tx = self.events.as_ref().ok_or("subscribe before stream")?;
        match self.scenario {
            Bench => {
                let lamp = self.lamp.as_mut().ok_or("No connected lamp")?;
                for level in lamp.samples(service, characteristic)? {
                    self.emit(service, characteristic, &[level])?;
                }
            }
            SubscribeError => return Err("fixture subscribe failed".into()),
            SubscribeTimeout => return pending().await,
            SessionListenLost if self.connections == 1 => self.loss.notify_one(),
            SessionLive | NotifyQuiet | UnsubscribeError | UnsubscribeTimeout => (),
            NotifySignal => eprintln!("fixture: subscribed"),
            NotifyEnd => self.events = None,
            _ => {
                // Queue early and unrelated values before setup returns.
                self.emit(service, characteristic, &[0, 10, 255])?;
                if matches!(self.scenario, NotifyError) {
                    return tx
                        .try_send(Err("fixture notification failed".into()))
                        .map_err(|e| e.to_string());
                }
                let other = match service {
                    "0000180f-0000-1000-8000-00805f9b34fb" => {
                        "00001810-0000-1000-8000-00805f9b34fb"
                    }
                    _ => "0000180f-0000-1000-8000-00805f9b34fb",
                };
                self.emit(other, characteristic, &[0xcc])?;
                self.emit(service, characteristic, &[])?;
                self.emit(service, "00002aff-0000-1000-8000-00805f9b34fb", &[0xdd])?;
                self.emit(service, characteristic, &[254, 1])?;
            }
        }
        Ok(())
    }

    async fn unsubscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
        if !matches!(self.scenario, Scenario::Bench) {
            eprintln!("fixture: unsubscribe {service} {characteristic}");
        }
        if self.listening.take() != Some((service.into(), characteristic.into())) {
            return Err("unexpected fixture unsubscribe".into());
        }
        match self.scenario {
            Scenario::UnsubscribeError => Err("fixture unsubscribe failed".into()),
            Scenario::UnsubscribeTimeout => pending().await,
            _ => Ok(()),
        }
    }
}

impl crate::session::SessionBackend for FakeBackend {
    async fn reconnect(&mut self, id: &str) -> Result<(), String> {
        self.connect(id).await
    }

    fn invalidated(&self) -> impl Future<Output = Invalidation> + 'static {
        use Scenario::*;
        let connection = self.connections;
        let scenario = self.scenario;
        let loss = self.loss.clone();
        async move {
            if connection != 1 && !(connection == 2 && matches!(scenario, SessionFlapping)) {
                return pending().await;
            }
            match scenario {
                #[cfg(unix)]
                SessionLossOnSignal => {
                    // The PTY test drops the link after the prompt is waiting for input.
                    use tokio::signal::unix::{SignalKind, signal};
                    let mut loss = signal(SignalKind::user_defined1()).expect("fixture SIGUSR1");
                    loss.recv().await.expect("fixture signal stream closed");
                }
                SessionReadLost
                | SessionReadInterrupted
                | SessionInventory
                | SessionWriteLost
                | SessionListenLost => {
                    loss.notified().await;
                }
                SessionLost
                | SessionFlapping
                | SessionServices
                | SessionInvalidated
                | SessionAdapterUnavailable
                | SessionStreamEnded
                | SessionRetry
                | SessionReconnectTimeout
                | SessionReconnectWait
                | SessionReconnectCollision => tokio::task::yield_now().await,
                _ => return pending().await,
            }
            match scenario {
                SessionServices => Invalidation::ServicesChanged,
                SessionInvalidated => Invalidation::Other,
                SessionAdapterUnavailable => Invalidation::AdapterUnavailable,
                SessionStreamEnded => Invalidation::EventStreamEnded,
                _ => Invalidation::Disconnected,
            }
        }
    }
}
