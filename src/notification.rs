//! One explicitly selected service/characteristic pair per connection.
use crate::{
    backend::{self, GattBackend, ScanError},
    diagnostics::{self, Event},
    gatt::{self, Characteristic},
};
use std::{
    future::{Future, poll_fn},
    io::Write,
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::{Instant, sleep, timeout};

pub struct Value {
    pub service: String,
    pub characteristic: String,
    pub value: Vec<u8>,
}

// The stream must outlive an individual request so a write can run alongside
// it. Report stream termination and any errors the backend exposes.
pub type Events = Box<dyn FnMut(&mut Context<'_>) -> Poll<Result<Value, String>>>;

pub trait NotificationBackend: GattBackend {
    fn notifications(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> impl Future<Output = Result<Events, String>>;
    fn subscribe(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> impl Future<Output = Result<(), String>>;
    fn unsubscribe(
        &mut self,
        service: &str,
        characteristic: &str,
    ) -> impl Future<Output = Result<(), String>>;
}

pub struct Subscription {
    service: String,
    characteristic: String,
    context: String,
    events: Events,
}

pub async fn start(
    backend: &mut impl NotificationBackend,
    current: &mut Option<Subscription>,
    id: &str,
    service: &str,
    c: &Characteristic,
    deadline: Instant,
    cancel: impl Future<Output = ()>,
) -> Result<(), ScanError> {
    let context = format!(
        "device {id:?}, service {service}, characteristic {}",
        c.uuid
    );
    backend::active("subscribe", &context, deadline, cancel, async {
        if current.is_some() {
            return Err("Already listening, use unlisten first".to_owned());
        }
        if !c.notify && !c.indicate {
            return Err("Characteristic does not support notify or indicate".to_owned());
        }
        // Stream preparation shares the setup deadline. Only subscription
        // dispatch creates an unsubscribe obligation, even if it later fails.
        let events = backend.notifications(service, &c.uuid).await?;
        *current = Some(Subscription {
            service: service.to_owned(),
            characteristic: c.uuid.clone(),
            context: context.clone(),
            events,
        });
        backend.subscribe(service, &c.uuid).await
    })
    .await
}

impl Subscription {
    pub(crate) fn target(&self) -> (&str, &str) {
        (&self.service, &self.characteristic)
    }

    pub async fn next_value(&mut self) -> Result<Vec<u8>, ScanError> {
        loop {
            tokio::task::consume_budget().await;
            let event = poll_fn(&mut self.events).await.map_err(|message| {
                diagnostics::event("notify", Event::Failed);
                ScanError::Backend {
                    operation: "notify",
                    message: format!("{}: {message}", self.context),
                }
            })?;
            if event.service == self.service && event.characteristic == self.characteristic {
                return Ok(event.value);
            }
        }
    }

    pub async fn receive(
        &mut self,
        duration: Duration,
        cancel: impl Future<Output = ()>,
        mut output: impl Write,
    ) -> Result<(), ScanError> {
        let end = sleep(duration);
        tokio::pin!(cancel, end);
        loop {
            let bytes = tokio::select! {
                biased;
                _ = &mut cancel => return Err(ScanError::Cancelled("notify")),
                _ = &mut end => return Ok(()),
                value = self.next_value() => value?,
            };
            output
                .write_all(gatt::format_value(&bytes).as_bytes())
                .and_then(|()| output.flush())
                .map_err(|error| ScanError::Backend {
                    operation: "notify stdout",
                    message: error.to_string(),
                })?;
        }
    }
}

/// A cancellation before dispatch leaves the subscription for cleanup.
/// Once dispatched we must not submit a second teardown request.
pub async fn stop(
    current: &mut Option<Subscription>,
    backend: &mut impl NotificationBackend,
    deadline: Instant,
    cancel: impl Future<Output = ()>,
) -> Result<(), ScanError> {
    let Some(sub) = current.as_ref() else {
        return Ok(());
    };
    let context = sub.context.clone();
    backend::active("unsubscribe", &context, deadline, cancel, async {
        let sub = current.take().expect("active subscription");
        backend.unsubscribe(&sub.service, &sub.characteristic).await
    })
    .await
}

/// Use the existing two-second cleanup deadline and cancellation precedence.
/// An unresponsive subscription may consume only the first second.
pub async fn close<T>(
    backend: &mut impl NotificationBackend,
    active: Option<Subscription>,
    result: &mut Result<T, ScanError>,
    id: &str,
    cancel: impl Future<Output = ()>,
) -> Option<ScanError> {
    let mut unsubscribe = None;
    let disconnect = backend::cleanup(result, "disconnect", Some(id), cancel, async {
        if let Some(sub) = active {
            diagnostics::event("unsubscribe", Event::Start);
            unsubscribe = match timeout(
                Duration::from_secs(1),
                backend.unsubscribe(&sub.service, &sub.characteristic),
            )
            .await
            {
                Ok(Ok(())) => None,
                Ok(Err(message)) => Some(ScanError::Backend {
                    operation: "unsubscribe",
                    message: format!("{}: {message}", sub.context),
                }),
                Err(_) => Some(ScanError::Timeout(format!("unsubscribe: {}", sub.context))),
            };
            diagnostics::outcome("unsubscribe", unsubscribe.as_ref());
        }
        backend.disconnect().await
    })
    .await;
    match (unsubscribe, disconnect) {
        (Some(first), Some(second)) => Some(ScanError::Backend {
            operation: "cleanup",
            message: format!("{first}. {second}"),
        }),
        (first, second) => first.or(second),
    }
}
