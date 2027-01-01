use super::*;

pub(super) fn bind_local_api(listen: &mut ResolvedListen) -> Result<std::net::TcpListener, String> {
    let listener = proxy::bind_std(listen.bind)?;
    listen.record_bound_port(&listener)?;
    Ok(listener)
}

impl DesktopRuntime {
    pub fn client_key(&self) -> Result<String, Error> {
        self.credentials.token()
    }

    pub fn rotate_client_key(&self) -> Result<String, Error> {
        let _operation = self.configuration_change()?;
        let _guard = self.lock_agents()?;
        self.proxy
            .set_tokens(self.proxy.tokens().without(LOCAL_TOOLS_AGENT));
        let token = match self.credentials.rotate() {
            Ok(token) => token,
            Err(error) => {
                self.manager.client_key_changed(false);
                return Err(error);
            }
        };
        let mut tokens = self.proxy.tokens();
        tokens.insert(token.clone(), LOCAL_TOOLS_AGENT.to_string());
        self.proxy.set_tokens(tokens);
        self.manager.client_key_changed(true);
        Ok(token)
    }

    pub async fn save_local_api_config(
        self: &Arc<Self>,
        config: ListenConfig,
    ) -> Result<AppState, Error> {
        let _operation = self.configuration_change()?;
        if self.instance.is_none() {
            return Err("Change Local API settings in the primary app instance".into());
        }
        let state = self.state();
        if state.status == VerificationStatus::Verifying {
            return Err(Error::verifying(&state));
        }
        self.apply_local_api(config, false).await
    }

    /// Saves and rebinds the Local API, pausing protection around the change.
    pub(super) async fn apply_local_api(
        self: &Arc<Self>,
        config: ListenConfig,
        service_changed: bool,
    ) -> Result<AppState, Error> {
        let previous = self.state();
        let current = self.manager.local_api()?;
        let resolved = settings_config::resolve_local_api(config.clone())?;
        if !service_changed
            && current.config == resolved.config
            && previous.endpoint_error.is_none()
        {
            return Ok(previous);
        }
        let reconnect = if service_changed {
            self.restart_needed(&previous)?
        } else {
            self.manager.is_running()? && !previous.configuration_verification
        };
        // The projections name the Local API URL. While the session goes on,
        // they are rewritten to the new address from the last verified
        // catalog, so agents never fall back to their own provider. Without
        // one they keep the old address, which nothing answers, until
        // verification projects them again.
        let reconnecting = reconnect || previous.reconnecting;
        let continuing = reconnecting && previous.session_active;
        let catalog = continuing
            .then(|| self.verified_catalog.lock().ok()?.clone())
            .flatten();
        self.stop_verifier(reconnecting, !continuing)?;
        // Stop the old verifier before pairing the new service with its key.
        // Preserve the session and projected routes across the single rebind.
        let service = if service_changed {
            self.recovery.cancel();
            self.publish_service_configuration(false)?
        } else {
            previous.config
        };
        let result = self.rebind_local_api(config, current, resolved).await;
        if let Some(catalog) = catalog {
            if let Err(error) = self.retarget_agents(&catalog) {
                self.report_error(error);
            }
        }
        if self.state().endpoint_error.is_some() {
            self.recovery.cancel();
            self.manager.cancel_reconnection();
        } else if previous.reconnecting && !self.recovery.online() {
            self.recovery.wait();
            result?;
            return Ok(self.state());
        }
        if reconnecting && self.state().endpoint_error.is_none() {
            if let Err(error) = self.start_inner(service) {
                self.manager.cancel_reconnection();
                return Err(match result {
                    Ok(_) => format!(
                        "Local API settings saved, but protection could not restart: {error}"
                    )
                    .into(),
                    Err(original) => {
                        format!("{original}. Protection could not restart: {error}").into()
                    }
                });
            }
        }
        result?;
        Ok(self.state())
    }

    pub(super) async fn rebind_local_api(
        self: &Arc<Self>,
        config: ListenConfig,
        current: ResolvedListen,
        mut resolved: ResolvedListen,
    ) -> Result<AppState, Error> {
        let needs_bind = current.bind != resolved.bind || self.state().proxy_url.is_none();
        if !needs_bind {
            self.save_local_api(config)?;
            self.manager
                .set_endpoint(resolved.config, Ok(resolved.endpoint));
            return Ok(self.state());
        }

        // Different ports can be reserved without releasing the working listener.
        // Same-port address changes must release the original socket first.
        let prepared = if current.bind.port() != resolved.bind.port() || resolved.bind.port() == 0 {
            Some(bind_local_api(&mut resolved).map_err(Error::invalid_state)?)
        } else {
            None
        };
        self.endpoint.stop().await?;
        let listener = match prepared {
            Some(listener) => listener,
            None => bind_local_api(&mut resolved)
                .map_err(|error| self.restore_after(&current, Error::invalid_state(error)))?,
        };
        if let Err(error) = self.save_local_api(config) {
            drop(listener);
            return Err(self.restore_after(&current, error));
        }
        self.endpoint
            .start(
                self.manager.clone(),
                self.proxy.clone(),
                listener,
                resolved.config.clone(),
            )
            .inspect_err(|error| {
                self.manager
                    .set_endpoint(resolved.config.clone(), Err(error.to_string()));
            })?;
        self.manager
            .set_endpoint(resolved.config, Ok(resolved.endpoint));
        Ok(self.state())
    }

    fn save_local_api(&self, config: ListenConfig) -> Result<(), Error> {
        let resolved = settings_config::resolve_local_api(config)?;
        self.update_config(|settings| {
            settings.local_api = resolved.config.clone();
            Ok(())
        })?;
        Ok(())
    }

    /// Rebinds the previous listener after `error`, which it returns, with
    /// the reason the previous one could not be restored either.
    fn restore_after(self: &Arc<Self>, previous: &ResolvedListen, error: Error) -> Error {
        match self.restore_endpoint(previous) {
            Ok(()) => error,
            Err(restore_error) => {
                self.manager
                    .set_endpoint(previous.config.clone(), Err(restore_error.to_string()));
                format!("{error}; {restore_error}").into()
            }
        }
    }

    pub(super) fn restore_endpoint(
        self: &Arc<Self>,
        previous: &ResolvedListen,
    ) -> Result<(), Error> {
        let mut resolved = previous.clone();
        let listener = bind_local_api(&mut resolved).map_err(|error| {
            format!(
                "The new Local API settings failed and the previous listener could not be restored: {error}"
            )
        })?;
        self.endpoint.start(
            self.manager.clone(),
            self.proxy.clone(),
            listener,
            resolved.config.clone(),
        )?;
        self.manager
            .set_endpoint(resolved.config, Ok(resolved.endpoint));
        Ok(())
    }

    pub async fn reset_settings(self: &Arc<Self>) -> Result<AppState, Error> {
        let _operation = self.configuration_change()?;
        if self.instance.is_none() {
            return Err("Reset settings in the primary background service instance".into());
        }
        self.recovery.cancel();
        self.stop_with_reconnect(false)?;
        if self.agent_configuration {
            self.disconnect_all_agents_inner()?;
        }
        let current = self.manager.local_api()?;
        let defaults = ListenConfig::default();
        let resolved = settings_config::resolve_local_api(defaults.clone())?;
        self.rebind_local_api(defaults, current, resolved).await?;
        // Profiles and keys are kept; everything else returns to its default.
        self.update_config(|settings| {
            *settings = Config {
                active_profile: std::mem::take(&mut settings.active_profile),
                profiles: std::mem::take(&mut settings.profiles),
                ..Config::default()
            };
            Ok(())
        })?;
        self.update_credentials(|credentials| {
            credentials.web_ui = Default::default();
            Ok(())
        })?;
        self.publish_service_configuration(false)?;
        self.web_ui.set_password(None);
        self.apply_web_ui(&desktop_core::config::WebUiConfig::default())
            .await;
        Ok(self.state())
    }
}
