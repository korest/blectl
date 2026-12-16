#[cfg(target_os = "macos")]
mod link;

#[cfg(any(target_os = "macos", test))]
use crate::gatt;
use crate::{
    backend::{self, Advertisement, Outcome, ScanBackend, ScanOutcome},
    devices::Selector,
    runtime,
};
use btleplug::{
    api::{
        Central, CentralEvent, CentralState, Manager as _, Peripheral as _, PeripheralProperties,
        ScanFilter,
    },
    platform::{Adapter, Manager},
};
use std::{
    future::poll_fn,
    task::{Context, Poll},
    time::Duration,
};

pub fn run(window: Duration) -> std::io::Result<ScanOutcome> {
    runtime::build()?.block_on(async {
        let mut failure = None;
        let outcome = crate::session::standalone_scan(
            &mut NativeScan::default(),
            window,
            runtime::interrupt(tokio::signal::ctrl_c(), &mut failure),
        )
        .await;
        failure.map_or(Ok(outcome), Err)
    })
}

pub fn run_gatt(
    selector: Selector<'_>,
    budget: Duration,
    window: Duration,
    action: backend::GattAction<'_>,
) -> std::io::Result<Outcome<String>> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (selector, budget, window);
        Ok(Outcome {
            result: Err(backend::ScanError::Backend {
                operation: match action {
                    backend::GattAction::Inspect => "inspect",
                    backend::GattAction::Notify { .. } => "notify",
                    backend::GattAction::Read { .. } => "read",
                    backend::GattAction::Write { .. } => "write",
                },
                message: "GATT operations are currently supported only on macOS".into(),
            }),
            cleanup_error: None,
        })
    }
    #[cfg(target_os = "macos")]
    runtime::build()?.block_on(async {
        let mut failure = None;
        let outcome = backend::run_gatt(
            &mut NativeScan::default(),
            selector,
            budget,
            window,
            action,
            runtime::interrupt(tokio::signal::ctrl_c(), &mut failure),
        )
        .await;
        failure.map_or(Ok(outcome), Err)
    })
}

pub fn session(budget: Duration, window: Duration) -> std::io::Result<Outcome<()>> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (budget, window);
        Ok(Outcome {
            result: Err(backend::ScanError::Backend {
                operation: "connect",
                message: "Interactive connections are currently supported only on macOS".into(),
            }),
            cleanup_error: None,
        })
    }
    #[cfg(target_os = "macos")]
    runtime::build()?.block_on(async {
        let mut failure = None;
        let outcome = crate::session::run(
            &mut NativeScan::default(),
            budget,
            window,
            runtime::interrupt(runtime::session_signal(), &mut failure),
        )
        .await;
        failure.map_or(Ok(outcome), Err)
    })
}

#[cfg(target_os = "macos")]
impl crate::session::SessionBackend for NativeScan {
    fn invalidated(&self) -> impl Future<Output = crate::session::Invalidation> + 'static {
        let lost = self.link.as_ref().map(link::Link::wait);
        async move {
            match lost {
                Some(wait) => wait.await,
                None => crate::session::Invalidation::Other,
            }
        }
    }

    async fn reconnect(&mut self, id: &str) -> Result<(), String> {
        // A disconnect removes the peripheral from CoreBluetooth's adapter
        // cache. Retrieve only the identifier retained from the user's choice.
        let known = self.last_id.as_ref().ok_or("No previous device")?;
        if known.to_string() != id {
            return Err("Device ID changed".into());
        }
        let adapter = open_adapter().await?;
        let devices = adapter
            .retrieve_peripherals(btleplug::api::RetrievePeripheralsOptions {
                identifiers: Some(vec![known.clone()]),
                services: None,
            })
            .await
            .map_err(bluetooth_error)?;
        let device = exact_match(devices, known, |p| p.id())?;
        self.adapter = Some(adapter);
        self.attach(device).await
    }
}

#[cfg(target_os = "macos")]
fn exact_match<T, Id: PartialEq>(
    mut devices: Vec<T>,
    expected: &Id,
    id: impl Fn(&T) -> Id,
) -> Result<T, String> {
    if devices.len() != 1 || id(&devices[0]) != *expected {
        return Err("Could not retrieve exactly the selected device ID".into());
    }
    Ok(devices.remove(0))
}

#[cfg(target_os = "macos")]
impl NativeScan {
    async fn attach(&mut self, device: btleplug::platform::Peripheral) -> Result<(), String> {
        let adapter = self.adapter.as_ref().ok_or("No adapter")?;
        if device.is_connected().await.map_err(bluetooth_error)? {
            return Err("Device is already connected. Leaving that connection alone.".into());
        }
        self.link = Some(
            link::Link::start(adapter, device.id())
                .await
                .map_err(bluetooth_error)?,
        );
        // Keep the handle for bounded cleanup even if connect is interrupted.
        self.selected
            .insert(device)
            .connect()
            .await
            .map_err(bluetooth_error)
    }

    fn services(&self) -> Option<std::collections::BTreeSet<btleplug::api::Service>> {
        self.link.as_ref().filter(|link| link.valid())?;
        Some(self.selected.as_ref()?.services())
    }

    // Called only after resolving a real row, so an empty cache here means
    // that the backend cleared the services. The original deadline still applies.
    async fn finish_io<T>(&self, result: btleplug::Result<T>) -> btleplug::Result<T> {
        if result.is_err()
            && let (Some(link), Some(device), Some(adapter)) =
                (&self.link, &self.selected, &self.adapter)
        {
            link.check_failure(device.is_connected(), adapter.adapter_state(), || {
                device.services().is_empty()
            })
            .await;
        }
        result
    }
}

async fn open_adapter() -> Result<Adapter, String> {
    let manager = Manager::new().await.map_err(bluetooth_error)?;
    let adapter = sole_adapter(manager.adapters().await.map_err(bluetooth_error)?)?;
    powered_on(adapter.adapter_state().await.map_err(bluetooth_error)?)?;
    Ok(adapter)
}

type EventPoll = Box<dyn FnMut(&mut Context<'_>) -> Poll<Option<CentralEvent>> + Send>;

/// Construction is inert; only `start_scan` initializes Bluetooth.
#[derive(Default)]
pub struct NativeScan {
    adapter: Option<Adapter>,
    events: Option<EventPoll>,
    scan_requested: bool,
    #[cfg(target_os = "macos")]
    selected: Option<btleplug::platform::Peripheral>,
    #[cfg(target_os = "macos")]
    last_id: Option<btleplug::platform::PeripheralId>,
    #[cfg(target_os = "macos")]
    link: Option<link::Link>,
}

fn sole_adapter<T>(mut adapters: Vec<T>) -> Result<T, String> {
    match adapters.len() {
        0 => Err("No Bluetooth adapter is available; enable Bluetooth and retry".into()),
        1 => Ok(adapters.remove(0)),
        count => Err(format!(
            "Found {count} Bluetooth adapters; exactly one adapter is supported"
        )),
    }
}

fn powered_on(state: CentralState) -> Result<(), String> {
    match state {
        CentralState::PoweredOn => Ok(()),
        CentralState::PoweredOff => Err("Bluetooth is powered off; turn it on and retry".into()),
        CentralState::Unknown => Err("Bluetooth adapter is unavailable or not ready; check its power and application permission".into()),
    }
}

fn bluetooth_error(error: btleplug::Error) -> String {
    match error {
        btleplug::Error::PermissionDenied => {
            "Bluetooth permission denied; grant Bluetooth access to this terminal or application"
                .into()
        }
        error => error.to_string().escape_debug().to_string(),
    }
}

fn observation(
    id: String,
    properties: Option<PeripheralProperties>,
    rssi: Option<i16>,
) -> Advertisement {
    let properties = properties.unwrap_or_default();
    let mut manufacturer_ids: Vec<_> = properties.manufacturer_data.into_keys().collect();
    manufacturer_ids.sort_unstable();
    Advertisement {
        id,
        name: properties.advertisement_name.or(properties.local_name),
        rssi: rssi.or(properties.rssi),
        manufacturer_ids,
    }
}

impl ScanBackend for NativeScan {
    async fn start_scan(&mut self) -> Result<(), String> {
        // A new adapter isolates callbacks and the peripheral cache between scans.
        self.adapter = None;
        let adapter = self.adapter.insert(open_adapter().await?);
        let mut events = adapter.events().await.map_err(bluetooth_error)?;
        self.events = Some(Box::new(move |cx| events.as_mut().poll_next(cx)));
        self.scan_requested = true;
        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(bluetooth_error)
    }

    async fn next_advertisement(&mut self) -> Result<Advertisement, String> {
        loop {
            let poller = self
                .events
                .as_mut()
                .ok_or("Bluetooth scan is not initialized")?;
            let Some(event) = poll_fn(poller).await else {
                self.events = None;
                return Err("Bluetooth event stream ended unexpectedly".into());
            };
            tokio::task::consume_budget().await;
            let (id, rssi) = match event {
                CentralEvent::DeviceDiscovered(id)
                | CentralEvent::DeviceUpdated(id)
                | CentralEvent::ManufacturerDataAdvertisement { id, .. }
                | CentralEvent::ServiceDataAdvertisement { id, .. }
                | CentralEvent::ServicesAdvertisement { id, .. } => (id, None),
                CentralEvent::RssiUpdate { id, rssi } => (id, Some(rssi)),
                CentralEvent::StateUpdate(state) => {
                    powered_on(state)?;
                    continue;
                }
                _ => continue,
            };
            let adapter = self
                .adapter
                .as_ref()
                .ok_or("Bluetooth adapter is not initialized")?;
            let peripheral = adapter.peripheral(&id).await.map_err(bluetooth_error)?;
            let properties = peripheral.properties().await.map_err(bluetooth_error)?;
            return Ok(observation(id.to_string(), properties, rssi));
        }
    }

    async fn stop_scan(&mut self) -> Result<(), String> {
        let events = self.events.take();
        if !self.scan_requested {
            return Ok(());
        }
        // The collection deadline can win a tie with the adapter powering off.
        // Check once, without waiting or extending the observation window.
        let final_status = if cfg!(target_os = "macos")
            && let Some(mut poll) = events
        {
            let ready = poll_fn(|cx| Poll::Ready(poll(cx)));
            match tokio::task::unconstrained(ready).await {
                Poll::Ready(Some(CentralEvent::StateUpdate(state))) => powered_on(state),
                Poll::Ready(None) => Err("Bluetooth event stream ended unexpectedly".into()),
                _ => Ok(()),
            }
        } else {
            Ok(())
        };
        if let Some(adapter) = &self.adapter {
            adapter.stop_scan().await.map_err(bluetooth_error)?;
            self.scan_requested = false;
            powered_on(adapter.adapter_state().await.map_err(bluetooth_error)?)?;
        }
        final_status
    }
}

#[cfg(target_os = "macos")]
impl backend::GattBackend for NativeScan {
    async fn connect(&mut self, id: &str) -> Result<(), String> {
        let adapter = self
            .adapter
            .as_ref()
            .ok_or("Bluetooth adapter is not initialized")?;
        let mut matches = adapter
            .peripherals()
            .await
            .map_err(bluetooth_error)?
            .into_iter()
            .filter(|p| p.id().to_string() == id);
        let device = matches
            .next()
            .ok_or("Device is no longer available, scan again")?;
        if matches.next().is_some() {
            return Err("Multiple peripherals report the selected ID".into());
        }
        self.last_id = Some(device.id());
        self.attach(device).await
    }

    async fn discover(&mut self) -> Result<Vec<gatt::Service>, backend::DiscoveryError> {
        let device = self
            .selected
            .as_ref()
            .ok_or_else(|| "No device selected".to_string())?;
        device.discover_services().await.map_err(discovery_error)?;
        inventory(self.services())
    }

    async fn read(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> Result<Vec<u8>, backend::ReadError> {
        let device = self.selected.as_ref().ok_or("No device selected")?;
        let target = read_target(self.services(), service, characteristic)?;
        self.finish_io(device.read(&target).await)
            .await
            .map_err(read_error)
    }

    async fn write(
        &mut self,
        service: &str,
        characteristic: &str,
        mode: gatt::WriteMode,
        value: &[u8],
    ) -> Result<(), String> {
        let device = self.selected.as_ref().ok_or("No device selected")?;
        let target = native_target(self.services(), service, characteristic)?;
        let write_type = write_type(mode, target.properties)?;
        self.finish_io(device.write(&target, value, write_type).await)
            .await
            .map_err(bluetooth_error)
    }

    async fn disconnect(&mut self) -> Result<(), String> {
        self.link = None;
        self.adapter = None;
        if let Some(device) = self.selected.take() {
            device.disconnect().await.map_err(bluetooth_error)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
impl crate::notification::NotificationBackend for NativeScan {
    async fn notifications(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> Result<crate::notification::Events, String> {
        let device = self.selected.as_ref().ok_or("No device selected")?;
        native_target(self.services(), service, characteristic)?;
        let mut stream = device.notifications().await.map_err(bluetooth_error)?;
        let mut invalidated = Box::pin(crate::session::SessionBackend::invalidated(self));
        Ok(Box::new(move |cx| {
            if invalidated.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err("Connection or services changed".into()));
            }
            stream.as_mut().poll_next(cx).map(|event| {
                let value = event.ok_or("Notification stream ended unexpectedly")?;
                Ok(crate::notification::Value {
                    service: value.service_uuid.to_string(),
                    characteristic: value.uuid.to_string(),
                    value: value.value,
                })
            })
        }))
    }

    async fn subscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
        use btleplug::api::CharPropFlags as Flags;
        let device = self.selected.as_ref().ok_or("No device selected")?;
        let target = native_target(self.services(), service, characteristic)?;
        if !target
            .properties
            .intersects(Flags::NOTIFY | Flags::INDICATE)
        {
            return Err("Characteristic does not support notify or indicate".into());
        }
        self.finish_io(device.subscribe(&target).await)
            .await
            .map_err(bluetooth_error)
    }

    async fn unsubscribe(&mut self, service: &str, characteristic: &str) -> Result<(), String> {
        let device = self.selected.as_ref().ok_or("No device selected")?;
        let target = native_target(self.services(), service, characteristic)?;
        self.finish_io(device.unsubscribe(&target).await)
            .await
            .map_err(bluetooth_error)
    }
}

#[cfg(any(target_os = "macos", test))]
fn native_target(
    services: Option<std::collections::BTreeSet<btleplug::api::Service>>,
    service: &str,
    characteristic: &str,
) -> Result<btleplug::api::Characteristic, &'static str> {
    let mut parents = services
        .ok_or("GATT inventory invalidated, inspect again")?
        .into_iter()
        .filter(|s| s.uuid.to_string() == service);
    let parent = parents.next().ok_or("Service no longer available")?;
    if parents.next().is_some() {
        return Err("Service is no longer unique");
    }
    let mut matches = parent
        .characteristics
        .into_iter()
        .filter(|c| c.uuid.to_string() == characteristic);
    let target = matches.next().ok_or("Characteristic no longer available")?;
    if matches.next().is_some() || target.service_uuid != parent.uuid {
        return Err("Characteristic identity changed, inspect again");
    }
    Ok(target)
}

#[cfg(any(target_os = "macos", test))]
fn write_type(
    mode: gatt::WriteMode,
    properties: btleplug::api::CharPropFlags,
) -> Result<btleplug::api::WriteType, &'static str> {
    use btleplug::api::{CharPropFlags as Flags, WriteType};
    match mode {
        gatt::WriteMode::WithResponse if properties.contains(Flags::WRITE) => {
            Ok(WriteType::WithResponse)
        }
        gatt::WriteMode::WithoutResponse if properties.contains(Flags::WRITE_WITHOUT_RESPONSE) => {
            Ok(WriteType::WithoutResponse)
        }
        _ => Err("Characteristic does not support the requested write mode"),
    }
}

#[cfg(any(target_os = "macos", test))]
fn read_target(
    services: Option<std::collections::BTreeSet<btleplug::api::Service>>,
    service: &str,
    characteristic: &str,
) -> Result<btleplug::api::Characteristic, &'static str> {
    use btleplug::api::CharPropFlags;
    let target = native_target(services, service, characteristic)?;
    if !target.properties.contains(CharPropFlags::READ) {
        return Err("Characteristic does not support read");
    }
    Ok(target)
}

#[cfg(target_os = "macos")]
fn read_error(error: btleplug::Error) -> backend::ReadError {
    backend::ReadError::Failed(bluetooth_error(error))
}

#[cfg(target_os = "macos")]
fn discovery_error(error: btleplug::Error) -> backend::DiscoveryError {
    backend::DiscoveryError::Failed(bluetooth_error(error))
}

#[cfg(any(target_os = "macos", test))]
fn inventory(
    services: Option<std::collections::BTreeSet<btleplug::api::Service>>,
) -> Result<Vec<gatt::Service>, backend::DiscoveryError> {
    use btleplug::api::CharPropFlags as Flags;
    let services =
        services.ok_or_else(|| "GATT inventory invalidated, inspect again".to_string())?;
    Ok(services
        .into_iter()
        .map(|s| gatt::Service {
            uuid: s.uuid.to_string(),
            characteristics: s
                .characteristics
                .into_iter()
                .map(|c| gatt::Characteristic {
                    uuid: c.uuid.to_string(),
                    read: c.properties.contains(Flags::READ),
                    write: c.properties.contains(Flags::WRITE),
                    write_without_response: c.properties.contains(Flags::WRITE_WITHOUT_RESPONSE),
                    notify: c.properties.contains(Flags::NOTIFY),
                    indicate: c.properties.contains(Flags::INDICATE),
                })
                .collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn stock_error_messages_do_not_identify_att_rejections_or_uuid_collisions() {
        let failure = || btleplug::Error::RuntimeError("collision CBATTErrorDomain 128".into());
        assert!(!read_error(failure()).recoverable());
        assert!(matches!(
            discovery_error(failure()),
            backend::DiscoveryError::Failed(_)
        ));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reconnect_requires_one_result_matching_the_original_id() {
        for found in [
            vec![],
            vec!["other"],
            vec!["same", "same"],
            vec!["same", "other"],
        ] {
            assert!(exact_match(found, &"same", |x| *x).is_err());
        }
        assert_eq!(exact_match(vec!["same"], &"same", |x| *x), Ok("same"));
    }

    #[test]
    fn mac_inventory_preserves_modes_and_distinguishes_empty_from_invalidated() {
        use btleplug::api::{CharPropFlags as Flags, Characteristic, Service};
        assert!(matches!(
            inventory(None),
            Err(backend::DiscoveryError::Failed(_))
        ));
        assert_eq!(inventory(Some(Default::default())).unwrap(), []);
        let uuid = "0000180f-0000-1000-8000-00805f9b34fb".parse().unwrap();
        let make = |id: &str, properties| Characteristic {
            uuid: id.parse().unwrap(),
            service_uuid: uuid,
            properties,
            descriptors: Default::default(),
        };
        let first = "00002a19-0000-1000-8000-00805f9b34fb";
        let second = "00002a20-0000-1000-8000-00805f9b34fb";
        let service = Service {
            uuid,
            primary: true,
            characteristics: [
                make(first, Flags::READ | Flags::WRITE | Flags::INDICATE),
                make(second, Flags::WRITE_WITHOUT_RESPONSE | Flags::NOTIFY),
            ]
            .into(),
        };
        let services = inventory(Some([service].into())).unwrap();
        let chars = &services[0].characteristics;
        let [a, b] = chars.as_slice() else {
            panic!("missing characteristics")
        };
        assert_eq!(services[0].uuid, uuid.to_string());
        assert_eq!((a.uuid.as_str(), b.uuid.as_str()), (first, second));
        assert!(a.read && a.write && !a.write_without_response && !a.notify && a.indicate);
        assert!(!b.read && !b.write && b.write_without_response && b.notify && !b.indicate);
    }

    #[test]
    fn reads_require_one_current_readable_qualified_native_target() {
        use btleplug::api::{CharPropFlags as Flags, Characteristic, Service};
        let a = "0000180f-0000-1000-8000-00805f9b34fb";
        let b = "00001810-0000-1000-8000-00805f9b34fb";
        let id = "00002a19-0000-1000-8000-00805f9b34fb";
        let service = |parent: &str, properties| {
            let uuid = parent.parse().unwrap();
            Service {
                uuid,
                primary: true,
                characteristics: [Characteristic {
                    uuid: id.parse().unwrap(),
                    service_uuid: uuid,
                    properties,
                    descriptors: Default::default(),
                }]
                .into(),
            }
        };
        let readable = service(b, Flags::READ);
        let other = service(a, Flags::NOTIFY);
        let both = Some([other.clone(), readable.clone()].into());
        let target = read_target(both.clone(), b, id).unwrap();
        assert_eq!(target.service_uuid.to_string(), b);
        let unsupported = read_target(both, a, id).unwrap_err();
        assert!(unsupported.contains("support read"));
        assert!(read_target(None, b, id).is_err());
        assert!(read_target(Some([other].into()), b, id).is_err());
        let mut duplicate = service(b, Flags::NOTIFY);
        assert!(read_target(Some([readable.clone(), duplicate.clone()].into()), b, id).is_err());
        duplicate.characteristics.extend(readable.characteristics);
        assert!(read_target(Some([duplicate].into()), b, id).is_err());
    }

    #[test]
    fn native_writes_never_substitute_the_other_response_mode() {
        use btleplug::api::{CharPropFlags as Flags, WriteType};
        use gatt::WriteMode::{WithResponse, WithoutResponse};
        let both = Flags::WRITE | Flags::WRITE_WITHOUT_RESPONSE;
        for (mode, expected, required, unsupported) in [
            (
                WithResponse,
                WriteType::WithResponse,
                Flags::WRITE,
                Flags::WRITE_WITHOUT_RESPONSE,
            ),
            (
                WithoutResponse,
                WriteType::WithoutResponse,
                Flags::WRITE_WITHOUT_RESPONSE,
                Flags::WRITE,
            ),
        ] {
            assert_eq!(write_type(mode, required), Ok(expected));
            assert_eq!(write_type(mode, both), Ok(expected));
            assert!(write_type(mode, unsupported).is_err());
            assert!(write_type(mode, Flags::READ).is_err());
        }
    }

    #[test]
    fn requires_exactly_one_adapter() {
        assert!(
            sole_adapter(Vec::<u8>::new())
                .unwrap_err()
                .contains("No Bluetooth adapter")
        );
        assert_eq!(sole_adapter(vec![7]).unwrap(), 7);
        assert!(
            sole_adapter(vec![1, 2])
                .unwrap_err()
                .contains("exactly one")
        );
    }

    #[test]
    fn adapter_state_and_permission_errors_are_actionable() {
        assert_eq!(powered_on(CentralState::PoweredOn), Ok(()));
        assert!(
            powered_on(CentralState::PoweredOff)
                .unwrap_err()
                .contains("turn it on")
        );
        assert!(
            powered_on(CentralState::Unknown)
                .unwrap_err()
                .contains("permission")
        );
        assert!(
            bluetooth_error(btleplug::Error::PermissionDenied).contains("grant Bluetooth access")
        );
    }

    #[test]
    fn observations_preserve_opaque_ids_and_prefer_advertised_metadata() {
        let properties = PeripheralProperties {
            local_name: Some("GAP name".into()),
            advertisement_name: Some("Advertised name".into()),
            rssi: Some(-60),
            manufacturer_data: [(0x004c, vec![0xff]), (0x0006, Vec::new())].into(),
            ..PeripheralProperties::default()
        };
        assert_eq!(
            observation("opaque:id".into(), Some(properties), None),
            Advertisement {
                id: "opaque:id".into(),
                name: Some("Advertised name".into()),
                rssi: Some(-60),
                manufacturer_ids: vec![0x0006, 0x004c],
            }
        );
        let properties = PeripheralProperties {
            local_name: Some("Fallback".into()),
            rssi: Some(-60),
            ..PeripheralProperties::default()
        };
        assert_eq!(
            observation("opaque:id".into(), Some(properties), Some(-25)),
            Advertisement {
                id: "opaque:id".into(),
                name: Some("Fallback".into()),
                rssi: Some(-25),
                manufacturer_ids: Vec::new(),
            }
        );
        assert_eq!(
            observation("observed".into(), None, None),
            Advertisement {
                id: "observed".into(),
                name: None,
                rssi: None,
                manufacturer_ids: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn construction_partial_cleanup_and_stream_end_need_no_hardware() {
        let mut backend = NativeScan::default();
        assert!(backend.adapter.is_none());
        #[cfg(target_os = "macos")]
        {
            use backend::GattBackend as _;
            assert!(backend.connect("unknown").await.is_err());
            assert!(backend.discover().await.is_err());
            assert_eq!(backend.disconnect().await, Ok(()));
        }
        assert_eq!(backend.stop_scan().await, Ok(()));
        backend.events = Some(Box::new(|_| Poll::Ready(None)));
        assert_eq!(
            backend.next_advertisement().await.unwrap_err(),
            "Bluetooth event stream ended unexpectedly"
        );
        assert_eq!(backend.stop_scan().await, Ok(()));
        assert!(backend.events.is_none());
        let mut states = [
            CentralEvent::StateUpdate(CentralState::PoweredOn),
            CentralEvent::StateUpdate(CentralState::PoweredOff),
        ]
        .into_iter();
        backend.events = Some(Box::new(move |_| Poll::Ready(states.next())));
        assert!(
            backend
                .next_advertisement()
                .await
                .unwrap_err()
                .contains("powered off")
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn powered_off_rejects_selection_even_when_the_scan_deadline_wins() {
        for deadline_won in [false, true] {
            let mut backend = NativeScan {
                scan_requested: true,
                events: Some(Box::new(|_| {
                    Poll::Ready(Some(CentralEvent::StateUpdate(CentralState::PoweredOff)))
                })),
                ..Default::default()
            };
            let error = if deadline_won {
                backend.stop_scan().await.unwrap_err()
            } else {
                backend.next_advertisement().await.unwrap_err()
            };
            assert!(error.contains("powered off"), "{error}");
        }
    }
}
