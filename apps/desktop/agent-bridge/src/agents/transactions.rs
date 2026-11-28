use super::*;

fn catalog_model_ids(agent: Agent, catalog: Option<&Catalog>) -> Vec<String> {
    if !matches!(
        agent,
        Agent::Codex | Agent::ClaudeCode | Agent::Hermes | Agent::Dsh
    ) {
        return Vec::new();
    }
    catalog
        .into_iter()
        .flat_map(|catalog| {
            catalog
                .models
                .iter()
                .filter(|model| agent.can_use(catalog, model))
        })
        .map(|model| model.id().to_owned())
        .collect()
}

impl Projector {
    /// Apply the previewed edits under the cross-process config lock.
    pub fn apply(
        &self,
        agent: Agent,
        connect: bool,
        revision_seen: &str,
        catalog: Option<&Catalog>,
        options: &ConnectOptions,
    ) -> Result<AgentStatus, AgentError> {
        lock::with_apply_lock(&self.data_dir, || {
            self.maintain_store_permissions()
                .map_err(|_| AgentError::RecordUnavailable)?;
            let mut store = self
                .load_store()
                .map_err(|_| AgentError::RecordUnavailable)?;
            let record = store.get(agent.id());
            let projector =
                self.for_connection(options.environment.as_ref().filter(|_| connect), record);
            let path = projector.action_path(agent, record, connect);
            if connect {
                path.as_ref()
                    .map_err(|error| AgentError::ConfigurationConflict(error.clone()))?;
            }
            let prior = projector.current_record(agent, record);
            let executable = projector.opencode_executable(agent, connect, options, prior)?;
            let connection = projector.connection_catalog(
                agent,
                connect,
                catalog,
                executable.as_deref(),
                None,
            )?;
            let (text, read_error) = projector.config_text_at(&path);
            if revision(
                agent,
                connect,
                path.as_deref().ok(),
                text.as_deref(),
                store.get(agent.id()),
                connection,
                options,
            ) != revision_seen
            {
                return Err(AgentError::RevisionConflict);
            }
            if connect {
                let mut options = ConnectOptions {
                    opencode_executable: executable,
                    environment: projector.connection_environment(),
                    ..options.clone()
                };
                let path = path.map_err(AgentError::ConfigurationConflict)?;
                if read_error.is_some() {
                    return Err(AgentError::ConfigurationRead);
                }
                if let Some(connection) = connection {
                    projector.require_helper()?;
                    projector
                        .connect(agent, &mut store, text, &path, connection, &options)
                        .map_err(ConnectFailure::error)?;
                } else {
                    if projector
                        .current_record(agent, store.get(agent.id()))
                        .is_some()
                    {
                        projector.suspend(agent, &mut store)?;
                    }
                    let prior = projector.current_record(agent, store.get(agent.id()));
                    if options.default_model.is_none() {
                        options.default_model =
                            prior.and_then(|record| record.options.default_model.clone());
                    }
                    let fields = prior
                        .map(|record| record.fields.clone())
                        .unwrap_or_default();
                    store.insert(
                        agent.id().to_string(),
                        Connection {
                            config_path: path,
                            fields,
                            suspended: true,
                            options,
                            ..Connection::default()
                        },
                    );
                    self.save_store(&store)
                        .map_err(|_| AgentError::ConfigurationWrite)?;
                }
            } else {
                self.disconnect(agent, &mut store)?;
            }
            Ok(self.status(agent, &store, catalog))
        })
    }

    /// Emergency restore: disconnect every recorded agent, whether or not
    /// this version supports it, the endpoint is bound, or the gateway runs.
    /// Every agent's token file is deleted before any manifest or config is
    /// touched — revoking the capability itself is durable, so no later
    /// failure (not even across a restart) can leave an agent authorized.
    /// `Err` means revocation or the tombstone step failed and callers must
    /// keep the in-memory token set empty; per-agent cleanup failures keep
    /// their tombstone for an idempotent retry.
    pub fn disconnect_all(&self) -> Result<Vec<(String, String)>, String> {
        lock::with_apply_lock(&self.data_dir, || {
            self.maintain_store_permissions()?;
            let mut store = self.load_store()?;
            let targets: Vec<Agent> = Agent::ALL
                .iter()
                .copied()
                .filter(|agent| store.contains_key(agent.id()))
                .collect();
            if targets.is_empty() {
                return Ok(Vec::new());
            }
            for agent in &targets {
                self.tokens.revoke(agent.id())?;
            }
            for agent in &targets {
                if let Some(record) = store.get_mut(agent.id()) {
                    record.disabled = true;
                    record.cleanup_pending = true;
                }
            }
            self.save_store(&store)?;
            let mut failures = Vec::new();
            for agent in targets {
                if let Err(error) = self.cleanup(agent, &mut store) {
                    failures.push((agent.id().to_string(), error.to_string()));
                }
            }
            Ok(failures)
        })
    }

    /// Records that the next restoration is part of uninstall cleanup.
    /// The intent is kept in each connection record so an offline restore can
    /// finish the same cleanup if the backend exits before it does.
    pub fn mark_uninstall(&self) -> Result<(), String> {
        lock::with_apply_lock(&self.data_dir, || {
            let mut store = self.load_store()?;
            let mut changed = false;
            for record in store.values_mut() {
                if !record.purge_provider {
                    record.purge_provider = true;
                    changed = true;
                }
            }
            if changed {
                self.save_store(&store)?;
            }
            Ok(())
        })
    }

    /// Reconcile saved links with protection. All edits use the same lock and
    /// restoration journal as explicit connect/disconnect operations.
    pub fn reconcile(&self, catalog: Option<&Catalog>) -> Result<Vec<(String, String)>, String> {
        lock::with_apply_lock(&self.data_dir, || {
            let mut store = self.load_store()?;
            if catalog.is_some() {
                let mut cleared = false;
                for record in store.values_mut() {
                    if record.purge_provider {
                        record.purge_provider = false;
                        cleared = true;
                    }
                }
                if cleared {
                    self.save_store(&store)?;
                }
            }
            let mut failures = Vec::new();
            for agent in Agent::ALL {
                let Some(mut record) = store.get(agent.id()).cloned() else {
                    continue;
                };
                if record.disconnected() && !record.purge_provider {
                    continue;
                }
                let status = self.status(agent, &store, catalog);
                let clear_attention =
                    !record.suspended && record.attention.is_some() && status.authorized;
                if clear_attention {
                    record.attention = None;
                }
                // Journals from before catalog membership was recorded need
                // the IDs even when the catalog revision has not changed.
                let backfilled = record.catalog_model_ids.is_empty() && {
                    record.catalog_model_ids = catalog_model_ids(agent, catalog);
                    !record.catalog_model_ids.is_empty()
                };
                if clear_attention || backfilled {
                    store.insert(agent.id().to_owned(), record.clone());
                    self.save_store(&store)?;
                }
                let result = if record.cleanup_pending {
                    self.cleanup(agent, &mut store)
                        .map_err(ConnectFailure::Unavailable)
                } else if catalog.is_none() {
                    if status.attention.as_deref() == Some(validation::CLAUDE_SWITCH_DRIFT) {
                        if let Some(record) = store.get_mut(agent.id()) {
                            record.attention = status.attention.clone();
                        }
                    }
                    self.suspend(agent, &mut store)
                        .map_err(ConnectFailure::Unavailable)
                } else if !record.suspended
                    && !status.authorized
                    && status.attention.as_deref().is_some_and(|attention| {
                        attention.contains("outdated credential helper")
                            || attention.contains("OpenClaw helper changed")
                            || (agent == Agent::ClaudeCode
                                && validation::legacy_claude_journal(&record)
                                && attention.contains("Legacy Claude Code provider-switch"))
                    })
                {
                    self.reproject(agent, &mut store, catalog)
                } else if !record.suspended && (!status.installed || !status.authorized) {
                    let attention = status.attention.clone().or_else(|| {
                        Some(
                            "Configuration changed outside the app; reconnect to apply it again"
                                .to_string(),
                        )
                    });
                    let changed = store
                        .get(agent.id())
                        .is_some_and(|record| record.attention != attention);
                    if let Some(record) = store.get_mut(agent.id()) {
                        record.attention = attention;
                    }
                    if changed {
                        self.save_store(&store)
                            .map_err(|_| ConnectFailure::Unavailable(AgentError::RecordUnavailable))
                            .map(|_| ())
                    } else {
                        Ok(())
                    }
                } else if record.suspended && record.attention.is_none() {
                    self.suspend(agent, &mut store)
                        .map_err(ConnectFailure::Unavailable)
                        .and_then(|()| self.reproject(agent, &mut store, catalog))
                } else if !record.suspended
                    && catalog.is_some_and(|catalog| {
                        record.catalog_revision.as_deref() != Some(catalog.revision.as_str())
                            || record
                                .endpoint
                                .as_deref()
                                .is_some_and(|endpoint| endpoint != self.endpoint)
                            || (record.attention.is_none()
                                && (record.options.default_model.is_none()
                                    || (matches!(agent, Agent::Pi | Agent::OhMyPi)
                                        && record.selection.is_none())))
                    })
                {
                    self.reproject(agent, &mut store, catalog)
                } else {
                    Ok(())
                };
                if let Err(error) = result {
                    if let ConnectFailure::Conflict(message) = &error {
                        if let Some(record) = store.get_mut(agent.id()) {
                            record.attention = Some(message.to_string());
                            record.catalog_revision =
                                catalog.map(|catalog| catalog.revision.clone());
                        }
                        self.save_store(&store)?;
                    }
                    failures.push((agent.id().to_string(), error.message()));
                }
            }
            Ok(failures)
        })
    }

    /// Points every connected agent at this projector's endpoint without
    /// restoring its own configuration first, as a catalog change does. The
    /// agents keep their tokens, which the proxy honours only while
    /// protection is verified. An agent that cannot be re-projected is
    /// suspended, which restores its own configuration.
    pub fn retarget(&self, catalog: &Catalog) -> Result<Vec<(String, String)>, String> {
        lock::with_apply_lock(&self.data_dir, || {
            let mut store = self.load_store()?;
            let mut failures = Vec::new();
            for agent in Agent::ALL {
                let Some(record) = store.get(agent.id()) else {
                    continue;
                };
                if record.disconnected() || record.suspended || record.cleanup_pending {
                    continue;
                }
                if agent == Agent::ClaudeCode
                    && self
                        .status(agent, &store, Some(catalog))
                        .attention
                        .as_deref()
                        == Some(validation::CLAUDE_SWITCH_DRIFT)
                {
                    continue;
                }
                if let Err(error) = self.reproject(agent, &mut store, Some(catalog)) {
                    let suspended = self.suspend(agent, &mut store);
                    failures.push((
                        agent.id().to_string(),
                        match suspended {
                            Ok(()) => error.message(),
                            Err(suspend) => format!("{}; {suspend}", error.message()),
                        },
                    ));
                }
            }
            Ok(failures)
        })
    }

    /// Writes an agent's projection again, against this projector's endpoint
    /// and the given catalog.
    fn reproject(
        &self,
        agent: Agent,
        store: &mut Store,
        catalog: Option<&Catalog>,
    ) -> Result<(), ConnectFailure> {
        let record = store.get(agent.id());
        let projector = self.for_connection(None, record);
        projector.require_helper()?;
        let path = projector
            .action_path(agent, record, true)
            .map_err(|error| ConnectFailure::Conflict(AgentError::ConfigurationConflict(error)))?;
        let text = projector.read_config_at(&path)?;
        let prior = projector.current_record(agent, record);
        let options = ConnectOptions {
            opencode_executable: projector.opencode_executable(
                agent,
                true,
                &ConnectOptions::default(),
                prior,
            )?,
            environment: projector.connection_environment(),
            ..ConnectOptions::default()
        };
        let connection = projector
            .connection_catalog(
                agent,
                true,
                catalog,
                options.opencode_executable.as_deref(),
                prior,
            )?
            .ok_or(AgentError::InvalidState)?;
        projector.connect(agent, store, text, &path, connection, &options)
    }

    pub(super) fn suspend(&self, agent: Agent, store: &mut Store) -> Result<(), AgentError> {
        let Some(record) = store.get_mut(agent.id()) else {
            return Ok(());
        };
        if record.restored() && !record.purge_provider {
            return Ok(());
        }
        record.suspended = true;
        self.save_store(store)
            .map_err(|_| AgentError::RecordUnavailable)?;
        let record = store
            .get(agent.id())
            .cloned()
            .ok_or(AgentError::RecordUnavailable)?;
        record
            .validate_recovery()
            .map_err(AgentError::ConfigurationConflict)?;
        if record.fields.is_empty() {
            return Ok(());
        }
        let path = record
            .restore_path()
            .map_err(AgentError::ConfigurationConflict)?;
        if record.disabled || matches!(agent, Agent::Dsh | Agent::Pi | Agent::OhMyPi) {
            if let Some(journal) = &record.selection {
                if let Some(selection) =
                    selection::restoration(agent, path, journal, self.secrets.as_ref())
                        .map_err(|_| AgentError::RestorationFailed)?
                {
                    if !selection.changes.is_empty() {
                        selection::commit(&selection).map_err(|_| AgentError::RestorationFailed)?;
                    }
                }
            }
        }
        let text = self.read_config_at(path)?;
        let mut doc = self.parse_config(agent, text.as_deref()).map_err(|error| {
            AgentError::InvalidConfiguration(format!(
                "Cannot restore {} at {}: {error}",
                agent.name(),
                path.display()
            ))
        })?;
        let default_model =
            selected_model(agent, Some(&doc)).or_else(|| record.options.default_model.clone());
        let edit = if text.is_some() {
            restore(agent, &mut doc, &record, self.secrets.as_ref())?
        } else {
            // A removed config is an uninstall/user action, not a request to
            // recreate fields the gateway previously removed.
            Edit {
                consumed_secrets: record
                    .fields
                    .iter()
                    .filter_map(|field| match &field.previous {
                        Some(Previous::Secret { secret_ref }) => Some(secret_ref.clone()),
                        _ => None,
                    })
                    .collect(),
                ..Edit::default()
            }
        };
        if !edit.changes.is_empty() {
            let restored = doc.render().map_err(|_| AgentError::RestorationFailed)?;
            // An empty config returns to exactly what it held, not a generated
            // empty document.
            let empty = ConfigDoc::parse(agent.format(), "")
                .and_then(|empty| empty.render())
                .map_err(|_| AgentError::Internal)?;
            match &record.empty_original {
                Some(EmptyOriginal::Absent) if restored == empty => {
                    remove_unchanged(path, text.as_deref())
                }
                Some(EmptyOriginal::Blank(original)) if restored == empty => {
                    write_atomic(path, original, Some(text.as_deref()))
                }
                _ => write_atomic(path, &restored, Some(text.as_deref())),
            }
            .map_err(|_| AgentError::RestorationFailed)?;
        }
        for entry in &edit.consumed_secrets {
            self.secrets
                .delete(entry)
                .map_err(|_| AgentError::CredentialStore)?;
        }
        if let Some(record) = store.get_mut(agent.id()) {
            let fields = record.fields.clone();
            if record.purge_provider {
                record.fields.clear();
            } else {
                record
                    .fields
                    .retain(|field| retain_provider_field(field, &fields));
            }
            for field in &mut record.fields {
                let inactive = inactive_provider_value(field);
                if doc.get_value(&refs(&field.path)) == inactive {
                    field.value = inactive;
                }
            }
            record.options.default_model = default_model;
            record.selection = None;
        }
        if store
            .get(agent.id())
            .is_some_and(|record| record.purge_provider && record.fields.is_empty())
        {
            store.remove(agent.id());
        }
        self.save_store(store)
            .map_err(|_| AgentError::RecordUnavailable)
    }

    /// Token, parked secrets, config, and record land together or are rolled
    /// back together.
    pub(super) fn connect(
        &self,
        agent: Agent,
        store: &mut Store,
        text: Option<String>,
        path: &Path,
        connection: ConnectionCatalog<'_>,
        options: &ConnectOptions,
    ) -> Result<(), ConnectFailure> {
        let catalog = connection.catalog;
        let mut doc = self
            .parse_config(agent, text.as_deref())
            .map_err(ConnectFailure::Conflict)?;
        let options = connection_options(
            agent,
            &doc,
            self.current_record(agent, store.get(agent.id())),
            Some(catalog),
            options,
        );
        if store.get(agent.id()).is_some_and(|record| {
            record.cleanup_pending || (record.disabled && !record.disconnected())
        }) {
            return Err(ConnectFailure::Conflict(AgentError::ConfigurationConflict(
                format!(
                    "{} has a disconnect in progress; finish it before connecting again",
                    agent.name()
                ),
            )));
        }
        let edit = self
            .edit(agent, &mut doc, store, Some(connection), &options)
            .map_err(ConnectFailure::Conflict)?;
        if agent == Agent::Codex {
            self.sync_codex_catalog(catalog)?;
        }
        let previous_record = store.get(agent.id()).cloned();
        let mut next_record = edit.record.clone().ok_or(AgentError::Internal)?;
        next_record.config_path = path.to_path_buf();
        next_record.options = options.clone();
        next_record.catalog_revision = Some(catalog.revision.clone());
        next_record.catalog_model_ids = catalog_model_ids(agent, Some(catalog));
        next_record.endpoint = Some(self.endpoint.clone());
        next_record.empty_original = match &text {
            None => Some(EmptyOriginal::Absent),
            Some(text) if text.trim().is_empty() => Some(EmptyOriginal::Blank(text.clone())),
            Some(_) => self
                .current_record(agent, previous_record.as_ref())
                .and_then(|record| record.empty_original.clone()),
        };
        let mut selection = edit.selection.clone();
        let mut guard = Rollback::default();
        let result = (|| -> Result<(), AgentError> {
            // A fresh token on every new connection; a leftover file from an
            // incomplete disconnect is never reused.
            if store
                .get(agent.id())
                .is_some_and(|record| !record.suspended)
            {
                self.tokens
                    .ensure(agent.id())
                    .map_err(|_| AgentError::ConfigurationWrite)?;
            } else {
                self.tokens
                    .rotate(agent.id())
                    .map_err(|_| AgentError::ConfigurationWrite)?;
                guard.revoke_token = true;
            }
            for secret in &edit.pending_secrets {
                let previous = self
                    .secrets
                    .get(&secret.entry)
                    .map_err(|_| AgentError::CredentialStore)?;
                self.secrets
                    .set(&secret.entry, &secret.value)
                    .map_err(|_| AgentError::CredentialStore)?;
                guard.secrets.push((secret.entry.clone(), previous));
            }
            if agent == Agent::Dsh {
                // dsh reads the token itself, so it is stored once it is issued.
                let token = self
                    .tokens
                    .read(agent.id())
                    .ok()
                    .flatten()
                    .ok_or(AgentError::ConfigurationWrite)?;
                let prior = self
                    .current_record(agent, previous_record.as_ref())
                    .and_then(|record| record.selection.as_ref());
                let credential = selection::prepare_token(path, prior, &token)
                    .map_err(|_| AgentError::ConfigurationWrite)?;
                next_record.selection = Some(credential.journal.clone());
                selection = Some(credential);
            }
            // Persist recovery before either file changes. An interrupted apply
            // is never authorized and must restore before another connection.
            let mut pending = next_record.clone();
            pending.suspended = true;
            pending.cleanup_pending = true;
            pending.disabled = true;
            store.insert(agent.id().to_string(), pending);
            self.save_store(store)
                .map_err(|_| AgentError::ConfigurationWrite)?;
            if !edit.changes.is_empty() {
                write_atomic(
                    path,
                    &doc.render().map_err(|_| AgentError::ConfigurationWrite)?,
                    Some(text.as_deref()),
                )
                .map_err(|_| AgentError::ConfigurationWrite)?;
                guard.configs.push((path.to_path_buf(), text.clone()));
            }
            if let Some(selection) = &selection {
                if !selection.changes.is_empty() {
                    selection::commit(selection).map_err(|_| AgentError::ConfigurationWrite)?;
                    guard.companion = Some(selection.reversed());
                }
            }
            store.insert(agent.id().to_string(), next_record);
            self.save_store(store)
                .map_err(|_| AgentError::ConfigurationWrite)
        })();
        if let Err(error) = result {
            let rollback = self.rollback(agent, guard);
            if rollback.is_ok() {
                match previous_record {
                    Some(record) => {
                        store.insert(agent.id().to_string(), record);
                    }
                    None => {
                        store.remove(agent.id());
                    }
                }
                self.save_store(store)
                    .map_err(|_| AgentError::ConfigurationWrite)?;
            }
            return Err(ConnectFailure::Unavailable(match rollback {
                Ok(()) => error,
                Err(_) => AgentError::RestorationFailed,
            }));
        }
        Ok(())
    }

    /// Disconnect revokes the capability itself first: the token file is
    /// deleted before the record or any config is touched, so whatever fails
    /// afterwards — even the tombstone save — the agent can never be
    /// authorized again, not even across a restart. Cleanup never needs the
    /// old token; a new connection always issues a fresh one.
    pub(super) fn disconnect(&self, agent: Agent, store: &mut Store) -> Result<(), AgentError> {
        let Some(record) = store.get_mut(agent.id()) else {
            return Err(AgentError::InvalidState);
        };
        self.tokens
            .revoke(agent.id())
            .map_err(|_| AgentError::RestorationFailed)?;
        record.disabled = true;
        record.cleanup_pending = true;
        self.save_store(store)
            .map_err(|_| AgentError::RecordUnavailable)?;
        self.cleanup(agent, store)
    }

    /// Keep the journal on failure so cleanup can be retried without losing
    /// the original settings or parked credentials.
    pub(super) fn cleanup(&self, agent: Agent, store: &mut Store) -> Result<(), AgentError> {
        self.suspend(agent, store)?;
        self.tokens
            .revoke(agent.id())
            .map_err(|_| AgentError::RestorationFailed)?;
        if let Some(record) = store.get_mut(agent.id()) {
            if record.fields.is_empty() {
                store.remove(agent.id());
            } else {
                record.disabled = true;
                record.cleanup_pending = false;
                record.attention = None;
            }
        }
        self.save_store(store)
            .map_err(|_| AgentError::RecordUnavailable)
    }

    pub(super) fn rollback(&self, agent: Agent, guard: Rollback) -> Result<(), String> {
        let mut first_error = None;
        if let Some(companion) = &guard.companion {
            if let Err(error) = selection::commit(companion) {
                first_error.get_or_insert(format!("cannot restore the config: {error}"));
            }
        }
        for (path, original) in guard.configs.into_iter().rev() {
            let restored = match original {
                Some(original) => write_atomic(&path, &original, None),
                None => fs::remove_file(&path),
            };
            if let Err(error) = restored {
                first_error.get_or_insert(format!("cannot restore the config: {error}"));
            }
        }
        for (entry, previous) in guard.secrets.into_iter().rev() {
            let restored = match previous {
                Some(value) => self.secrets.set(&entry, &value),
                None => self.secrets.delete(&entry),
            };
            if let Err(error) = restored {
                first_error.get_or_insert(error);
            }
        }
        if guard.revoke_token {
            if let Err(error) = self.tokens.revoke(agent.id()) {
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub(super) fn save_store(&self, store: &Store) -> Result<(), String> {
        for record in store.values() {
            record.validate_recovery()?;
        }
        let text = serde_json::to_string_pretty(store).map_err(|error| error.to_string())?;
        private_fs::create_private_dir(&self.data_dir)
            .map_err(|error| format!("Cannot create the app data directory: {error}"))?;
        write_atomic(&self.store_path(), &text, None)
            .map_err(|error| format!("Cannot save the agent connection record: {error}"))
    }
}
