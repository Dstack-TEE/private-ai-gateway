//! The browser UI hosted by the backend service.
//!
//! It is off by default and listens on `127.0.0.1` unless network access is
//! explicitly allowed, exactly like the Local API. Browsers sign in with a
//! password that the service generates (see [`password`]) and that only an
//! authenticated local client, the desktop app or CLI over IPC, can read or
//! change.

mod auth;
pub(crate) mod password;
#[cfg(feature = "web-ui")]
mod server;
#[cfg(feature = "web-ui")]
mod throttle;

use std::sync::{Arc, Mutex};

use tokio::{runtime::Handle, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub use auth::Auth;
#[cfg(feature = "web-ui")]
pub(crate) use server::{routes, Gate};
#[cfg(feature = "web-ui")]
pub use throttle::Throttle;

use crate::local_state::LocalState;
use desktop_core::listen::ResolvedListen;

pub struct WebUi {
    auth: Arc<Auth>,
    #[cfg(feature = "web-ui")]
    throttle: Arc<Throttle>,
    running: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
    #[cfg_attr(not(feature = "web-ui"), allow(dead_code))]
    handle: Handle,
}

impl WebUi {
    pub(crate) fn new(handle: Handle, local_state: Arc<LocalState>) -> Self {
        Self {
            auth: Arc::new(Auth::new(local_state)),
            #[cfg(feature = "web-ui")]
            throttle: Arc::default(),
            running: Mutex::new(None),
            handle,
        }
    }

    /// Closes the listener, then ends every browser session.
    pub(crate) async fn stop(&self) {
        self.close().await;
        let auth = self.auth.clone();
        // Saving that the sessions ended writes a file.
        if let Err(error) = tokio::task::spawn_blocking(move || auth.revoke_all()).await {
            tracing::warn!("Cannot end the web UI sessions: {error}");
        }
    }

    /// Closes the listener, so its port can be bound again once this returns.
    /// Browser sessions stay open for the next start.
    pub(crate) async fn close(&self) {
        let previous = self
            .running
            .lock()
            .ok()
            .and_then(|mut running| running.take());
        if let Some((shutdown, server)) = previous {
            shutdown.cancel();
            // Only until the listener is closed: the request that stopped
            // it is still open.
            let _ = server.await;
        }
    }

    #[cfg(feature = "web-ui")]
    pub(crate) fn start(
        &self,
        runtime: Arc<crate::controller::DesktopRuntime>,
        mut listen: ResolvedListen,
    ) -> Result<ResolvedListen, String> {
        let shutdown = CancellationToken::new();
        let server = server::start(
            runtime,
            &mut listen,
            self.auth.clone(),
            self.throttle.clone(),
            shutdown.clone(),
            &self.handle,
        )?;
        if let Ok(mut running) = self.running.lock() {
            *running = Some((shutdown, server));
        }
        Ok(listen)
    }

    #[cfg(not(feature = "web-ui"))]
    pub(crate) fn start(
        &self,
        _runtime: Arc<crate::controller::DesktopRuntime>,
        _listen: ResolvedListen,
    ) -> Result<ResolvedListen, String> {
        Err("The web UI is not included in this build".into())
    }

    #[cfg(test)]
    pub(crate) fn auth(&self) -> &Auth {
        &self.auth
    }

    pub(crate) fn has_password(&self) -> bool {
        self.auth.has_password()
    }

    /// Applies the saved password at startup and takes up the saved sessions.
    pub(crate) fn restore(&self, secret: Option<password::Secret>) {
        self.auth.restore(secret);
    }

    /// Applies a saved password change; every browser session ends. It writes
    /// a file; run it off the async runtime.
    pub(crate) fn set_password(&self, secret: Option<password::Secret>) {
        self.auth.set_password(secret);
    }
}
