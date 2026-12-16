//! Recovery is scoped to one explicit selection. A rescan drops this state.
use super::{
    History, Input, Invalidation, KeyMode, Listener, ScanError, Selected, Service, SessionBackend,
    active, converse, line::Prompt, notification, progress, show, validate_inventory,
};
use crate::diagnostics::{self, Event};
use std::future::{Future, ready};
use tokio::time::Instant;

#[derive(PartialEq, Eq)]
pub(super) enum Next {
    Quit,
    Rescan,
}

enum End {
    Exit,
    Retry,
    Ask,
}

async fn choice(input: &Input) -> Result<Option<Next>, ScanError> {
    input.discard_pending().await?;
    loop {
        let line = input
            .line("[r] Reconnect  [s] Scan again  [q] Quit > ", Prompt::Menu)
            .await?;
        match line.as_deref() {
            Some("r") => return Ok(None),
            Some("s") => return Ok(Some(Next::Rescan)),
            Some("q") | None => return Ok(Some(Next::Quit)),
            _ => show("Enter r, s or q.\n")?,
        }
    }
}

impl Selected<'_> {
    async fn open(
        &self,
        backend: &mut impl SessionBackend,
        reconnect: bool,
        attempted: &mut bool,
        cancel: &mut (impl Future<Output = ()> + Unpin),
    ) -> Result<Vec<Service>, ScanError> {
        let start = Instant::now();
        let deadline = start + self.budget;
        let id = &self.device.id;
        let target = format!("device {id:?}");
        let connect = active("connect", &target, deadline, &mut *cancel, async {
            *attempted = true;
            if reconnect {
                backend.reconnect(id).await
            } else {
                backend.connect(id).await
            }
        });
        let stage = if reconnect {
            diagnostics::event("recovery", Event::Retrying);
            "Reconnecting".to_owned()
        } else {
            format!("Connecting to #{}", self.number)
        };
        progress(&stage, start, Some(self.budget), connect).await?;
        let discover = active("discover services", &target, deadline, cancel, async {
            backend.discover().await
        });
        let services = progress("Discovering services", start, Some(self.budget), discover).await?;
        validate_inventory(self.device, &services)?;
        Ok(services)
    }

    pub(super) async fn drive(
        &mut self,
        backend: &mut impl SessionBackend,
        input: &Input,
        cancel: &mut (impl Future<Output = ()> + Unpin),
        cleanup_error: &mut Option<ScanError>,
    ) -> Result<Next, ScanError> {
        let mut inventory = None;
        loop {
            let mut attempted = false;
            let mut live = Listener::default();
            let mut result = async {
                let retry = inventory.is_some();
                let services = match self.open(backend, retry, &mut attempted, cancel).await {
                    Ok(services) => services,
                    Err(
                        error @ (ScanError::Cancelled(_)
                        | ScanError::Backend {
                            operation: "terminal",
                            ..
                        }),
                    ) => return Err(error),
                    Err(error) if retry => {
                        show(&format!("Reconnect failed: {error}\n"))?;
                        if matches!(error, ScanError::Timeout(_)) {
                            show("Use blectl connect --timeout SECONDS for a longer wait.\n")?;
                        }
                        return Ok(End::Ask);
                    }
                    Err(error) => return Err(error),
                };
                if retry || KeyMode::available() {
                    tokio::select! {
                        biased;
                        _ = &mut *cancel => return Err(ScanError::Cancelled("session")),
                        result = input.discard_pending() => result?,
                    }
                }
                let same = inventory.as_ref() == Some(&services);
                if retry {
                    self.auto_retry = false;
                    diagnostics::event("recovery", Event::Restored);
                    show("Reconnected.\n")?;
                    if !same {
                        diagnostics::event("recovery", Event::InventoryChanged);
                        self.history = History::default();
                        show("Inventory changed. Command history cleared.\n")?;
                    }
                }
                let services = inventory.insert(services);
                self.watch(backend, input, services, &mut live, !same, cancel)
                    .await
            }
            .await;
            // Finish all cleanup before acquiring a fresh native handle for this ID.
            if attempted {
                *cleanup_error = notification::close(
                    backend,
                    live.subscription,
                    &mut result,
                    &self.device.id,
                    &mut *cancel,
                )
                .await;
            }
            match result? {
                End::Exit => {
                    if cleanup_error.is_none() {
                        show("Disconnected\n")?;
                    }
                    return Ok(Next::Quit);
                }
                end => {
                    if let Some(error) = cleanup_error.take() {
                        show(&format!("Cleanup warning: {error}\n"))?;
                    }
                    self.history.discard_draft();
                    if matches!(end, End::Ask) {
                        let next = tokio::select! {
                            biased;
                            _ = &mut *cancel => return Err(ScanError::Cancelled("recovery")),
                            next = choice(input) => next?,
                        };
                        if let Some(next) = next {
                            return Ok(next);
                        }
                    }
                }
            }
        }
    }

    async fn watch(
        &mut self,
        backend: &mut impl SessionBackend,
        input: &Input,
        services: &[Service],
        live: &mut Listener,
        show_inventory: bool,
        cancel: &mut (impl Future<Output = ()> + Unpin),
    ) -> Result<End, ScanError> {
        let lost = backend.invalidated();
        tokio::pin!(lost);
        let mut cause = None;
        // Use the existing cancellation path for every pending operation so
        // write_once still distinguishes a submitted write from a cancelled one.
        let result = {
            let interrupted = async {
                tokio::select! {
                    biased;
                    _ = cancel => (),
                    reason = &mut lost => cause = Some(reason),
                }
            };
            tokio::pin!(interrupted);
            converse(
                backend,
                input,
                self,
                services,
                live,
                show_inventory,
                &mut interrupted,
            )
            .await
        };
        let Err(error) = result else {
            return Ok(End::Exit);
        };
        if cause.is_none()
            && matches!(
                error,
                ScanError::Backend {
                    operation: "read" | "write" | "notify" | "subscribe" | "unsubscribe",
                    ..
                }
            )
        {
            // An operation can observe native revocation between two polls.
            // Check once, never wait for an unrelated subsequent loss.
            tokio::select! {
                biased;
                reason = &mut lost => cause = Some(reason),
                _ = ready(()) => (),
            }
        }
        let Some(reason) = cause else {
            return Err(error);
        };
        if matches!(
            error,
            ScanError::WriteCancelled(_)
                | ScanError::Backend {
                    operation: "write",
                    ..
                }
        ) {
            show("The write may already have taken effect. It will not be retried.\n")?;
        }
        // The old inventory is revoked. Never send an unsubscribe using a
        // stale characteristic or carry its stream into the new connection.
        if live.subscription.take().is_some() {
            show("Listening stopped.\n")?;
        }
        match reason {
            Invalidation::Disconnected => {
                diagnostics::event("recovery", Event::Lost);
                show("Connection lost.\n")?;
                Ok(if self.auto_retry {
                    End::Retry
                } else {
                    End::Ask
                })
            }
            Invalidation::ServicesChanged => {
                diagnostics::event("recovery", Event::ServicesChanged);
                show("Services changed. Reconnect to refresh the rows.\n")?;
                Ok(End::Ask)
            }
            Invalidation::AdapterUnavailable => {
                diagnostics::event("recovery", Event::AdapterUnavailable);
                Err(ScanError::Backend {
                    operation: "connect",
                    message: "Bluetooth adapter unavailable. Check power and permissions.".into(),
                })
            }
            Invalidation::EventStreamEnded => {
                diagnostics::event("recovery", Event::StreamEnded);
                Err(ScanError::Backend {
                    operation: "connect",
                    message: "Bluetooth event stream ended. Start a new session.".into(),
                })
            }
            Invalidation::Other => {
                diagnostics::event("recovery", Event::Invalidated);
                Err(ScanError::Backend {
                    operation: "connect",
                    message: format!("device {:?}: service inventory unavailable", self.device.id),
                })
            }
        }
    }
}
