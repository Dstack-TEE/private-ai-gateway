use super::*;
use crate::settings::Snapshot;

impl DesktopRuntime {
    /// The settings in effect, as `config.toml` holds them.
    pub fn settings(&self) -> Result<Config, Error> {
        Ok(self.settings.config()?)
    }

    /// Saves one preference; clients apply it themselves.
    pub fn set_preference(
        &self,
        change: desktop_core::protocol::Preference,
    ) -> Result<Config, Error> {
        self.update_config(|saved| {
            change.apply(saved);
            Ok(())
        })
    }

    /// Applies edits of `config.toml` or `credentials.toml` made outside the
    /// app, the way the matching management commands would. An invalid file
    /// changes nothing; its error is published with the file status.
    pub(crate) async fn apply_settings_files(self: &Arc<Self>) {
        // The watcher also sees this store's own writes; those leave nothing
        // to apply and must not make concurrent changes busy.
        if self.settings.up_to_date() {
            return;
        }
        // Under the lifecycle lock, so switching the settings in effect and
        // applying them is one step for every other operation.
        let _operation = self.lifecycle.lock().await;
        if self.closing() {
            return;
        }
        let Some((previous, current)) = self.settings.reload() else {
            return;
        };
        // Revoke browser sessions before any fallible protection work. Close
        // the old listener first so the Local API can take its port.
        let password_changed = previous.credentials.web_ui != current.credentials.web_ui;
        let reopen_web = password_changed || previous.config.web_ui != current.config.web_ui;
        if password_changed {
            let runtime = self.clone();
            let password = current.credentials.web_ui.secret();
            // Saving that the sessions ended writes a file.
            let applied =
                tokio::task::spawn_blocking(move || runtime.web_ui.set_password(password)).await;
            if let Err(error) = applied {
                tracing::warn!("Cannot apply the web UI password: {error}");
            }
        }
        if reopen_web {
            self.web_ui.stop().await;
        }
        if let Err(error) = self.apply_settings(&previous, &current).await {
            self.report_error(format!("Settings: {error}"));
        }
        if reopen_web {
            self.open_web_ui(&current.config.web_ui);
        }
        self.manager.set_config_files(self.settings.files());
    }

    async fn apply_settings(
        self: &Arc<Self>,
        previous: &Snapshot,
        current: &Snapshot,
    ) -> Result<(), Error> {
        let (old, new) = (&previous.config, &current.config);
        let service_changed = old.runtime_config() != new.runtime_config()
            || old.active_profile != new.active_profile
            || previous.active_key() != current.active_key();
        if !service_changed
            && (old.profiles != new.profiles
                || previous.credentials.profiles != current.credentials.profiles)
        {
            self.publish_profiles()?;
        }
        if old.local_api != new.local_api {
            // The rebind owns the pause and restart for a combined edit.
            self.apply_local_api(new.local_api.clone(), service_changed)
                .await?;
        } else if service_changed {
            // As when switching profiles: protection restarts on the new one.
            // Unlike a switch, an edited file cannot be refused when the new
            // active profile has no credential: the files are already the
            // settings in effect, and protection must not keep running on a
            // profile they no longer name. The start then fails with its
            // reason, and the session, still active, offers Stop.
            let reconnect = self.restart_needed(&self.state())?;
            if reconnect {
                self.pause_protection()?;
            }
            self.proxy.set_api_key(None);
            self.recovery.cancel();
            let config = self.publish_service_configuration(false)?;
            if reconnect {
                self.start_inner(config)?;
            }
        }
        Ok(())
    }
}
