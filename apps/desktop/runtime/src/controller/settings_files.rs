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

    pub fn save_usage_retention(&self, days: Option<u64>) -> Result<Option<u64>, Error> {
        let saved = self
            .update_config(|saved| {
                saved.usage_retention_days = days.unwrap_or(0);
                Ok(())
            })?
            .usage_retention_days;
        Ok((saved > 0).then_some(saved))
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
        if let Err(error) = self.apply_settings(&previous, &current).await {
            self.report_error(format!("Settings: {error}"));
        }
        self.manager.set_config_files(self.settings.files());
    }

    async fn apply_settings(
        self: &Arc<Self>,
        previous: &Snapshot,
        current: &Snapshot,
    ) -> Result<(), Error> {
        let (old, new) = (&previous.config, &current.config);
        if old.local_api != new.local_api {
            self.apply_local_api(new.local_api.clone()).await?;
        }
        let key = |snapshot: &Snapshot| {
            snapshot
                .credentials
                .profiles
                .get(&snapshot.config.active_profile)
                .cloned()
        };
        if old.runtime_config() != new.runtime_config()
            || old.active_profile != new.active_profile
            || key(previous) != key(current)
        {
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
        } else if old.profiles != new.profiles
            || previous.credentials.profiles != current.credentials.profiles
        {
            self.publish_profiles()?;
        }
        if previous.credentials.web_ui != current.credentials.web_ui {
            self.web_ui
                .set_password(current.credentials.web_ui.secret());
        }
        if old.web_ui != new.web_ui || previous.credentials.web_ui != current.credentials.web_ui {
            self.apply_web_ui(&new.web_ui).await;
        }
        Ok(())
    }
}
