//! One observation channel per connection. A late event from an old
//! adapter must never invalidate the next connection, even to the same ID.
use crate::session::Invalidation;
use btleplug::{
    api::{Central, CentralEvent, CentralState},
    platform::{Adapter, PeripheralId},
};
use std::{
    future::poll_fn,
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{sync::watch, time::timeout};

type Reason = Option<Invalidation>;
const STATE_TIMEOUT: Duration = Duration::from_millis(500);

pub(super) struct Link {
    reason: watch::Receiver<Reason>,
    // Only the watcher owns a strong sender. Its exit must wake an idle shell.
    events: Weak<watch::Sender<Reason>>,
}

fn publish(events: &watch::Sender<Reason>, cause: Invalidation) {
    events.send_if_modified(|reason| {
        if reason.is_some() {
            return false;
        }
        *reason = Some(cause);
        true
    });
}

impl Link {
    fn channel() -> (Self, Arc<watch::Sender<Reason>>) {
        let (send, reason) = watch::channel(None);
        let send = Arc::new(send);
        let events = Arc::downgrade(&send);
        (Self { reason, events }, send)
    }

    pub(super) async fn start(adapter: &Adapter, id: PeripheralId) -> btleplug::Result<Self> {
        let mut events = adapter.events().await?;
        let adapter = adapter.clone();
        let (link, send) = Self::channel();
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    biased;
                    _ = send.closed() => return,
                    event = poll_fn(|cx| events.as_mut().poll_next(cx)) => event,
                };
                if let Some(cause) = classify(&id, event, adapter.adapter_state()).await {
                    publish(&send, cause);
                    return;
                }
            }
        });
        Ok(link)
    }

    // btleplug can complete a pending operation with an error before
    // publishing its disconnect event. Never classify by error text.
    pub(super) async fn check_failure(
        &self,
        connected: impl Future<Output = btleplug::Result<bool>>,
        power: impl Future<Output = btleplug::Result<CentralState>>,
        services_cleared: impl FnOnce() -> bool,
    ) {
        if !self.valid() {
            return;
        }
        let probe = async {
            match connected.await.ok()? {
                false => match power.await.ok()? {
                    CentralState::PoweredOn => Some(Invalidation::Disconnected),
                    _ => Some(Invalidation::AdapterUnavailable),
                },
                true if services_cleared() => Some(Invalidation::ServicesChanged),
                true => None,
            }
        };
        if let Ok(Some(cause)) = timeout(STATE_TIMEOUT, probe).await
            && let Some(events) = self.events.upgrade()
        {
            publish(&events, cause);
        }
    }

    pub(super) fn valid(&self) -> bool {
        self.reason.has_changed().is_ok() && self.reason.borrow().is_none()
    }

    pub(super) fn wait(&self) -> impl Future<Output = Invalidation> + 'static {
        let mut rx = self.reason.clone();
        async move {
            match rx.wait_for(Option::is_some).await {
                Ok(value) => value.unwrap(),
                Err(_) => Invalidation::EventStreamEnded,
            }
        }
    }
}

async fn classify(
    id: &PeripheralId,
    event: Option<CentralEvent>,
    power: impl Future<Output = btleplug::Result<CentralState>>,
) -> Reason {
    match event {
        // CoreBluetooth can send device disconnects *before* its powered-off event.
        Some(CentralEvent::DeviceDisconnected(dev)) if dev == *id => {
            match timeout(STATE_TIMEOUT, power).await {
                Ok(Ok(CentralState::PoweredOff | CentralState::Unknown)) => {
                    Some(Invalidation::AdapterUnavailable)
                }
                // The disconnect is confirmed even if the old adapter no
                // longer replies. Recovery rechecks power on a fresh adapter.
                _ => Some(Invalidation::Disconnected),
            }
        }
        Some(CentralEvent::DeviceServicesModified(dev)) if dev == *id => {
            Some(Invalidation::ServicesChanged)
        }
        Some(CentralEvent::StateUpdate(CentralState::PoweredOff | CentralState::Unknown)) => {
            Some(Invalidation::AdapterUnavailable)
        }
        None => Some(Invalidation::EventStreamEnded),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use btleplug::api::bleuuid::uuid_from_u16;
    use std::future::{pending, ready};

    #[tokio::test(start_paused = true)]
    async fn only_the_selected_link_can_trigger_recovery() {
        use CentralEvent::*;
        use CentralState::*;
        let id = PeripheralId::from(uuid_from_u16(1));
        let other = PeripheralId::from(uuid_from_u16(2));
        for (event, expected) in [
            (Some(DeviceDisconnected(other.clone())), None),
            (Some(DeviceServicesModified(other)), None),
            (Some(DeviceUpdated(id.clone())), None),
            (Some(StateUpdate(PoweredOn)), None),
            (
                Some(StateUpdate(PoweredOff)),
                Some(Invalidation::AdapterUnavailable),
            ),
            (
                Some(StateUpdate(Unknown)),
                Some(Invalidation::AdapterUnavailable),
            ),
            (
                Some(DeviceServicesModified(id.clone())),
                Some(Invalidation::ServicesChanged),
            ),
            (None, Some(Invalidation::EventStreamEnded)),
        ] {
            assert_eq!(classify(&id, event, pending()).await, expected);
        }
        let lost = || Some(DeviceDisconnected(id.clone()));
        assert_eq!(
            classify(&id, lost(), ready(Ok(PoweredOn))).await,
            Some(Invalidation::Disconnected)
        );
        assert_eq!(
            classify(&id, lost(), ready(Ok(PoweredOff))).await,
            Some(Invalidation::AdapterUnavailable)
        );
        assert_eq!(
            classify(&id, lost(), pending()).await,
            Some(Invalidation::Disconnected)
        );
    }

    #[tokio::test]
    async fn a_loss_before_the_shell_starts_is_retained_only_for_that_connection() {
        let (first, tx) = Link::channel();
        let (fresh, next) = Link::channel();
        publish(&tx, Invalidation::Disconnected);
        drop(tx);
        assert!(!first.valid());
        assert_eq!(first.wait().await, Invalidation::Disconnected);
        assert!(fresh.valid());
        drop(next);
        assert_eq!(fresh.wait().await, Invalidation::EventStreamEnded);
    }

    #[tokio::test(start_paused = true)]
    async fn pending_io_can_fail_before_the_disconnect_event_is_delivered() {
        let (link, events) = Link::channel();
        let waiting = link.wait();
        link.check_failure(ready(Ok(false)), ready(Ok(CentralState::PoweredOn)), || {
            false
        })
        .await;
        assert!(!link.valid());
        publish(&events, Invalidation::ServicesChanged);
        assert_eq!(waiting.await, Invalidation::Disconnected);
        assert_eq!(link.wait().await, Invalidation::Disconnected);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_request_does_not_imply_loss_or_override_an_earlier_event() {
        let (link, events) = Link::channel();
        link.check_failure(ready(Ok(true)), pending(), || false)
            .await;
        link.check_failure(
            ready(Err(btleplug::Error::UnexpectedCallback)),
            pending(),
            || false,
        )
        .await;
        link.check_failure(pending(), pending(), || false).await;
        assert!(link.valid());
        publish(&events, Invalidation::ServicesChanged);
        link.check_failure(ready(Ok(false)), ready(Ok(CentralState::PoweredOn)), || {
            false
        })
        .await;
        assert_eq!(link.wait().await, Invalidation::ServicesChanged);
    }

    #[tokio::test]
    async fn failed_io_during_power_loss_or_service_change_does_not_reconnect() {
        let (link, _events) = Link::channel();
        link.check_failure(
            ready(Ok(false)),
            ready(Ok(CentralState::PoweredOff)),
            || false,
        )
        .await;
        assert_eq!(link.wait().await, Invalidation::AdapterUnavailable);
        let (link, _events) = Link::channel();
        link.check_failure(ready(Ok(true)), pending(), || true)
            .await;
        assert_eq!(link.wait().await, Invalidation::ServicesChanged);
    }
}
