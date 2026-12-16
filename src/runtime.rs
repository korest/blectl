use std::{future::Future, io};

pub fn build() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

/// Registration failures cancel pending work, then are reported as runtime errors.
pub async fn interrupt(
    signal: impl Future<Output = io::Result<()>>,
    failure: &mut Option<io::Error>,
) {
    *failure = signal.await.err();
}

/// A session might be editing a live prompt with terminal echo disabled.
pub async fn session_signal() -> io::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        let mut hup = signal(SignalKind::hangup())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = term.recv() => Ok(()),
            _ = hup.recv() => Ok(()),
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await
}
