//! The settings files the backend owns: `config.toml` (see
//! `desktop_core::config`) and `credentials.toml`, which holds the user's
//! credentials: provider API keys and the web UI password. Like Cargo's
//! `credentials.toml` and AWS's `credentials` file it is plain TOML, always
//! owner-only (0600 on Unix, a protected owner-only DACL on Windows; see
//! `private_fs::write_private_atomic`). Both
//! files describe the user, not this device, so the settings directory can be
//! synced; device-local secrets are in `crate::local_state`.
//!
//! Every write goes through this store and edits the file in place with
//! `toml_edit`, as `cargo add` does: only keys whose values changed are
//! touched, so comments, ordering and formatting survive. A write re-reads the
//! file first and replaces it only if it is still unchanged right before the
//! atomic rename; if someone saved it in between, the write fails with a
//! retryable error instead of discarding their edit, and the watcher applies
//! their edit. External edits are applied through [`Settings::reload`], driven
//! by a debounced `notify` watcher on the settings directory (as Alacritty and
//! Zed watch theirs). An invalid file keeps the last good settings in effect
//! and reports the error with its line and column; an unknown key only warns
//! (see `desktop_core::config::parse_toml`).

#[cfg(test)]
mod tests;

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use crate::Error;
use desktop_core::{
    config::{
        self, Config, Invalid, Parsed, CONFIG_FILE, CONFIG_HEADER, CREDENTIALS_FILE, SCHEMA_FILE,
    },
    contracts::{ConfidentialProfile, ConfigFiles, ProfileAuth, ServiceProvider},
    private_fs,
};
use indexmap::IndexMap;
use serde::{de::value::StrDeserializer, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use toml_edit::{Decor, DocumentMut, Item, RawString, Table, TableLike};

const CREDENTIALS_HEADER: &str =
    "# Private AI Proxy credentials: provider API keys and the web UI password,
# in plain text. Keep this file owner-only (0600); sync it only where you
# accept plaintext secrets. Saved edits apply immediately.
#
# [profiles.<profile id>]
# api-key = \"...\"
";

/// Everything in `credentials.toml`. Keys are kebab-case like `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Credentials {
    /// API keys by profile ID.
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub profiles: IndexMap<String, ProfileCredential>,
    #[serde(skip_serializing_if = "WebUiCredential::is_empty")]
    pub web_ui: WebUiCredential,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct ProfileCredential {
    api_key: String,
    /// Absent on legacy and hand-written keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<CredentialTarget>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct CredentialTarget {
    provider: ServiceProvider,
    remote_url: String,
    account_id: Option<String>,
    organization_id: Option<String>,
    workspace_id: Option<i64>,
}

impl CredentialTarget {
    // Both resolve_profile and config validation normalize the URL.
    fn from_profile(profile: &config::Profile) -> Self {
        let (account_id, scope) = match &profile.auth {
            ProfileAuth::ApiKey => (None, None),
            ProfileAuth::OAuth {
                account_id, scope, ..
            } => (Some(account_id.clone()), scope.as_deref()),
        };
        Self {
            provider: profile.provider,
            remote_url: profile.remote_url.clone(),
            account_id,
            organization_id: scope.and_then(|scope| scope.organization_id.clone()),
            workspace_id: scope.and_then(|scope| scope.workspace_id),
        }
    }
}

impl ProfileCredential {
    pub fn bound(api_key: String, profile: &config::Profile) -> Self {
        Self {
            api_key,
            target: Some(CredentialTarget::from_profile(profile)),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct WebUiCredential {
    /// The sign-in password.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Argon2id PHC string of a password set by an earlier version, which
    /// kept only the hash; [`Self::password`] replaces it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
}

impl WebUiCredential {
    fn is_empty(&self) -> bool {
        self.password.is_none() && self.password_hash.is_none()
    }

    pub fn secret(&self) -> Option<crate::web_ui::password::Secret> {
        use crate::web_ui::password::Secret;
        self.password
            .clone()
            .map(Secret::Password)
            .or_else(|| self.password_hash.clone().map(Secret::Hash))
    }
}

/// The settings in effect.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub config: Config,
    pub credentials: Credentials,
}

impl Snapshot {
    /// A credential may have reached disk before its matching profile.
    pub fn profile_key(&self, id: &str) -> Option<&str> {
        let credential = self.credentials.profiles.get(id)?;
        if let Some(target) = &credential.target {
            if *target != CredentialTarget::from_profile(self.config.profiles.get(id)?) {
                return None;
            }
        }
        Some(&credential.api_key)
    }

    pub fn active_key(&self) -> Option<&str> {
        self.profile_key(&self.config.active_profile)
    }

    pub(crate) fn target_mismatch(&self, id: &str) -> bool {
        self.config.profiles.contains_key(id)
            && self.credentials.profiles.contains_key(id)
            && self.profile_key(id).is_none()
    }

    /// A queued revocation can refer to the same key under another ID.
    pub(crate) fn withheld_key(&self, key: &str) -> bool {
        self.credentials
            .profiles
            .iter()
            .any(|(id, credential)| credential.api_key == key && self.profile_key(id).is_none())
    }

    fn target_error(&self) -> Option<String> {
        let id = self
            .config
            .profiles
            .keys()
            .find(|id| self.target_mismatch(id))?;
        Some(format!(
            "credentials.toml: Credential for profile '{id}' does not match config.toml. Restore the matching profile, re-enter the key or sign in again."
        ))
    }
}

#[derive(Clone, Default)]
struct Applied {
    current: Snapshot,
    config_error: Option<String>,
    credentials_error: Option<String>,
    /// Unknown keys of the files in effect, ignored.
    config_unknown: Vec<String>,
    credentials_unknown: Vec<String>,
    revision: u64,
}

pub struct Settings {
    dir: PathBuf,
    /// Keys the credential identities; never leaves this process.
    identity_key: [u8; 32],
    applied: Mutex<Applied>,
}

impl Settings {
    /// Loads both settings files. Problems are returned for the state rather
    /// than failing startup; an unreadable file keeps the defaults in effect.
    pub fn open(dir: PathBuf) -> (Self, Vec<String>) {
        let mut problems = Vec::new();
        if let Err(error) = private_fs::create_private_dir(&dir) {
            problems.push(format!(
                "Cannot create the settings directory {}: {error}",
                dir.display()
            ));
        }
        let settings = Self {
            dir,
            identity_key: rand::random(),
            applied: Mutex::new(Applied::default()),
        };
        if let Err(error) = settings.create_missing() {
            problems.push(error);
        }
        settings.reload();
        (settings, problems)
    }

    /// A new `config.toml` starts with its header and schema directive; the
    /// schema beside it always matches this build.
    fn create_missing(&self) -> Result<(), String> {
        let path = self.dir.join(CONFIG_FILE);
        if !path.exists() {
            private_fs::write_atomic(&path, &new_file(CONFIG_HEADER), Some(None))
                .map_err(|error| format!("Cannot create {}: {error}", path.display()))?;
        }
        let schema = config::schema();
        let path = self.dir.join(SCHEMA_FILE);
        if fs::read_to_string(&path).ok().as_deref() != Some(schema.as_str()) {
            private_fs::write_atomic(&path, &schema, None)
                .map_err(|error| format!("Cannot write {}: {error}", path.display()))?;
        }
        Ok(())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Applied>, String> {
        self.applied
            .lock()
            .map_err(|_| "Settings are unavailable".to_string())
    }

    pub fn snapshot(&self) -> Result<Snapshot, String> {
        Ok(self.lock()?.current.clone())
    }

    /// Cleanup needs a complete view of both files, including inactive keys.
    pub(crate) fn cleanup_snapshot(&self) -> Result<Option<Snapshot>, String> {
        let applied = self.lock()?;
        if applied.config_error.is_some() || applied.credentials_error.is_some() {
            return Ok(None);
        }
        Ok(Some(applied.current.clone()))
    }

    pub fn config(&self) -> Result<Config, String> {
        Ok(self.lock()?.current.config.clone())
    }

    pub fn files(&self) -> ConfigFiles {
        let (error, warnings, revision) = match self.lock() {
            Ok(applied) => (
                [
                    &applied.config_error,
                    &applied.credentials_error,
                    &applied.current.target_error(),
                ]
                .into_iter()
                .flatten()
                .cloned()
                .reduce(|left, right| format!("{left}\n{right}")),
                applied
                    .config_unknown
                    .iter()
                    .chain(&applied.credentials_unknown)
                    .cloned()
                    .collect(),
                applied.revision,
            ),
            Err(error) => (Some(error), Vec::new(), 0),
        };
        ConfigFiles {
            config_path: self.dir.join(CONFIG_FILE).to_string_lossy().into_owned(),
            credentials_path: self
                .dir
                .join(CREDENTIALS_FILE)
                .to_string_lossy()
                .into_owned(),
            error,
            warnings,
            revision,
        }
    }

    pub fn profile_key(&self, profile_id: &str) -> Result<Option<String>, String> {
        Ok(self
            .lock()?
            .current
            .profile_key(profile_id)
            .map(str::to_owned))
    }

    /// The profiles as clients see them. A saved key's identity changes with
    /// the key (clients drop cached account data) but reveals nothing about it.
    pub fn profile_views(&self, snapshot: &Snapshot) -> Vec<ConfidentialProfile> {
        snapshot.config.profile_views(|id| {
            snapshot.profile_key(id).map(|key| {
                let digest = Sha256::new()
                    .chain_update(self.identity_key)
                    .chain_update(key.as_bytes())
                    .finalize();
                format!("credential-{}", hex::encode(&digest[..8]))
            })
        })
    }

    /// Changes `config.toml`; returns the settings now in effect.
    pub fn update_config(
        &self,
        change: impl FnOnce(&mut Config) -> Result<(), Error>,
    ) -> Result<Config, Error> {
        let mut applied = self.lock()?;
        let mut next = applied.current.config.clone();
        change(&mut next)?;
        config::validate(&mut next).map_err(|invalid| Error::invalid_state(invalid.message))?;
        if next != applied.current.config {
            write(
                &self.dir,
                CONFIG_FILE,
                CONFIG_HEADER,
                &applied.current.config,
                &next,
                config::parse,
            )?;
            applied.current.config = next;
            applied.config_error = None;
            applied.revision += 1;
        }
        Ok(applied.current.config.clone())
    }

    /// Changes `credentials.toml`, which is always left owner-only.
    pub fn update_credentials(
        &self,
        change: impl FnOnce(&mut Credentials) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let mut applied = self.lock()?;
        let mut next = applied.current.credentials.clone();
        change(&mut next)?;
        if next != applied.current.credentials {
            write(
                &self.dir,
                CREDENTIALS_FILE,
                CREDENTIALS_HEADER,
                &applied.current.credentials,
                &next,
                |text| {
                    let parsed = parse_credentials(text)?;
                    // Patching just the key after an external edit must never
                    // pair it with a removed or changed target (or vice versa).
                    if next.profiles != applied.current.credentials.profiles
                        && parsed.value.profiles != next.profiles
                    {
                        return Err(
                            "credentials.toml changed on disk. Review the profiles and retry"
                                .into(),
                        );
                    }
                    Ok(parsed)
                },
            )?;
            applied.current.credentials = next;
            applied.credentials_error = None;
            applied.revision += 1;
        }
        Ok(())
    }

    /// Re-reads both files. Returns the previous and current settings when
    /// what is in effect, or an error about it, changed.
    pub fn reload(&self) -> Option<(Snapshot, Snapshot)> {
        // Read under the lock so a concurrent write is either fully seen or not at all.
        let mut applied = self.lock().ok()?;
        let previous = applied.current.clone();
        if !self.refresh(&mut applied) {
            return None;
        }
        applied.revision += 1;
        Some((previous, applied.current.clone()))
    }

    /// Whether [`Settings::reload`] would change nothing, as after this
    /// store's own writes.
    pub fn up_to_date(&self) -> bool {
        self.lock()
            .is_ok_and(|applied| !self.refresh(&mut applied.clone()))
    }

    /// Reads both files into `applied`; returns whether that changed it.
    fn refresh(&self, applied: &mut Applied) -> bool {
        let config = load(&self.dir, CONFIG_FILE, config::parse);
        let credentials = load(&self.dir, CREDENTIALS_FILE, parse_credentials);
        let previous = applied.current.clone();
        let status = |applied: &Applied| {
            (
                applied.config_error.clone(),
                applied.credentials_error.clone(),
                applied.config_unknown.clone(),
                applied.credentials_unknown.clone(),
            )
        };
        let before = status(applied);
        match config {
            Ok(config) => {
                applied.current.config = config.value;
                applied.config_unknown = config.unknown;
                applied.config_error = None;
            }
            Err(error) => applied.config_error = Some(error),
        }
        match credentials {
            Ok(credentials) => {
                applied.current.credentials = credentials.value;
                applied.credentials_unknown = credentials.unknown;
                applied.credentials_error = None;
            }
            Err(error) => applied.credentials_error = Some(error),
        }
        applied.current != previous || status(applied) != before
    }

    /// Calls `changed` after either file changes on disk, debounced.
    pub fn watch(&self, changed: impl Fn() + Send + 'static) -> Result<Watcher, String> {
        use notify_debouncer_mini::{
            new_debouncer_opt, notify, Config, DebounceEventResult, DebouncedEventBatch,
        };

        // Keep the access events that the 0.7 watcher received.
        let config = Config::default()
            .with_timeout(Duration::from_millis(200))
            .with_notify_config(notify::Config::default());
        let mut debouncer =
            new_debouncer_opt(config, move |events: DebounceEventResult| match events {
                Ok(DebouncedEventBatch::Events(events)) => {
                    if events.iter().any(|event| {
                        event
                            .path
                            .file_name()
                            .is_some_and(|name| name == CONFIG_FILE || name == CREDENTIALS_FILE)
                    }) {
                        changed();
                    }
                }
                Ok(DebouncedEventBatch::Rescan) => changed(),
                Ok(_) => {}
                Err(error) => tracing::warn!("Settings watcher error: {error}"),
            })
            .map_err(|error| format!("Cannot watch the settings files: {error}"))?;
        debouncer
            .watcher()
            .watch(&self.dir, notify::RecursiveMode::NonRecursive)
            .map_err(|error| format!("Cannot watch the settings files: {error}"))?;
        Ok(debouncer)
    }
}

/// Writes the change from `from` to `to` into `dir/name` as it is on disk now
/// (a new file starts with its header), refusing a result that does not
/// parse; `credentials.toml` is replaced by an owner-only file.
pub(crate) fn write<T: Serialize>(
    dir: &Path,
    name: &str,
    header: &str,
    from: &T,
    to: &T,
    parse: impl Fn(&str) -> Result<Parsed<T>, String>,
) -> Result<(), Error> {
    let path = dir.join(name);
    let encode =
        |value: &T| toml_edit::ser::to_document(value).map_err(|_| format!("Cannot encode {name}"));
    let (from, to) = (encode(from)?, encode(to)?);
    let current = read(dir, name)?;
    // Persist config migrations on the next write, preserving user formatting.
    let editable_current = if name == CONFIG_FILE {
        current
            .as_deref()
            .map(|text| migrate_config_document(text).unwrap_or_else(|| text.to_string()))
    } else {
        current.clone()
    };
    // The file's own errors name it with a position; the user fixes them.
    let text = edit(editable_current.as_deref(), header, &from, &to).map_err(|()| {
        Error::invalid_state(match current.as_deref().map(&parse) {
            Some(Err(error)) => format!("{error}. Fix {name} before changing settings."),
            _ => format!("{name} is not valid TOML. Fix it before changing settings."),
        })
    })?;
    parse(&text).map_err(|error| {
        Error::invalid_state(format!("{error}. Fix {name} before changing settings."))
    })?;
    private_fs::create_private_dir(dir)
        .map_err(|error| format!("Cannot create the settings directory: {error}"))?;
    let private = name == CREDENTIALS_FILE;
    // A `config.toml` that a dotfile manager (GNU Stow, chezmoi) links in is
    // saved to the link's target with the target's permissions, as editors
    // save it; credentials never follow a link.
    let linked =
        !private && fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_symlink());
    let read_only = || {
        Error::invalid_state(format!(
            "{name} links to a read-only file. Change the setting there, or replace the link with a copy."
        ))
    };
    let path = if linked {
        let target = fs::canonicalize(&path)
            .map_err(|error| format!("Cannot resolve the {name} link: {error}"))?;
        if fs::metadata(&target).is_ok_and(|metadata| metadata.permissions().readonly()) {
            return Err(read_only());
        }
        target
    } else {
        path
    };
    let replace = if private {
        private_fs::write_private_atomic
    } else {
        private_fs::write_atomic
    };
    replace(&path, &text, Some(current.as_deref())).map_err(|error| {
        if linked
            && matches!(
                error.kind(),
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
            )
        {
            read_only()
        } else if private_fs::ChangedOnDisk::is(&error) {
            Error::invalid_state(format!(
                "{name} changed on disk while saving; review it and retry"
            ))
        } else {
            format!("Cannot save {name}: {error}").into()
        }
    })?;
    Ok(())
}

fn migrate_config_document(text: &str) -> Option<String> {
    let mut document: DocumentMut = text.parse().ok()?;
    let root = document.as_table_mut();
    root.remove("require-production-os");
    if let Some(profiles) = root.get_mut("profiles").and_then(Item::as_table_like_mut) {
        for (_, profile) in profiles.iter_mut() {
            if let Some(profile) = profile.as_table_like_mut() {
                profile.remove("require-production-os");
                migrate_profile_url(profile);
            }
        }
    }
    Some(document.to_string())
}

fn migrate_profile_url(profile: &mut dyn TableLike) -> Option<()> {
    let provider = profile.get("provider")?.as_str()?;
    let provider =
        ServiceProvider::deserialize(StrDeserializer::<serde::de::value::Error>::new(provider))
            .ok()?;
    let url = profile.get_mut("remote-url")?.as_value_mut()?;
    let replacement = config::migrated_preset_url(provider, url.as_str()?)?;
    let decor = url.decor().clone();
    *url = toml_edit::Value::from(replacement);
    *url.decor_mut() = decor;
    Some(())
}

/// Applies the change from `from` to `to` to a file (`None` when it does not
/// exist yet). The file's header, its leading comments up to a blank line (as
/// in a new file), moves to the document's own decor, which `toml_edit`
/// renders first, so it stays on top whatever keys are added or removed;
/// comments directly above a key belong to that key.
fn edit(
    current: Option<&str>,
    header: &str,
    from: &DocumentMut,
    to: &DocumentMut,
) -> Result<String, ()> {
    let (mut document, header) = match current {
        Some(text) => {
            let mut document: DocumentMut = text.parse().map_err(|_| ())?;
            let header = take_header(&mut document);
            (document, header)
        }
        None => (DocumentMut::new(), header.to_string()),
    };
    patch(document.as_table_mut(), from.as_table(), to.as_table());
    let header = if header.trim().is_empty() {
        String::new()
    } else if document.to_string().is_empty() || header.ends_with("\n\n") {
        header
    } else {
        format!("{}\n\n", header.trim_end())
    };
    document.decor_mut().set_prefix(header);
    Ok(document.to_string())
}

/// A new settings file: its header comments and nothing else.
fn new_file(header: &str) -> String {
    let mut document = DocumentMut::new();
    document.decor_mut().set_prefix(header);
    document.to_string()
}

/// Removes the header from the decor of the document's first item, or from
/// its trailing comments when it has no items, and returns it.
fn take_header(document: &mut DocumentMut) -> String {
    if document.as_table().is_empty() {
        let header = raw(document.trailing()).to_string();
        document.set_trailing("");
        return header;
    }
    let mut header = String::new();
    let mut take = |decor: &mut Decor| {
        let prefix = decor.prefix().map(raw).unwrap_or_default().to_string();
        // A parsed prefix holds only comments and whitespace; the header is
        // its lines up to and including the last blank one.
        let mut end = 0;
        let mut offset = 0;
        for line in prefix.split_inclusive('\n') {
            offset += line.len();
            if line.ends_with('\n') && line.trim().is_empty() {
                end = offset;
            }
        }
        header = prefix[..end].to_string();
        decor.set_prefix(&prefix[end..]);
    };
    // TOML puts every root key before the first table header.
    let root = document.as_table_mut();
    if !first_key_decor(root, &mut take) {
        let mut first = None;
        visit_headers(root, &mut |table| {
            if let Some(position) = table.position() {
                first = Some(first.map_or(position, |first: isize| first.min(position)));
            }
        });
        visit_headers(root, &mut |table| {
            if first.is_some() && table.position() == first {
                take(table.decor_mut());
            }
        });
    }
    header
}

fn raw(text: &RawString) -> &str {
    text.as_str().unwrap_or_default()
}

/// Calls `f` with the decor of the first root key, which `toml_edit` renders
/// first; a dotted key's is on its last part.
fn first_key_decor(table: &mut dyn TableLike, f: &mut dyn FnMut(&mut Decor)) -> bool {
    let Some((key, dotted)) = table.iter().find_map(|(key, item)| match item {
        Item::Value(_) => Some((key.to_string(), false)),
        Item::Table(child) if child.is_dotted() => Some((key.to_string(), true)),
        _ => None,
    }) else {
        return false;
    };
    if dotted {
        table
            .get_mut(&key)
            .and_then(Item::as_table_like_mut)
            .is_some_and(|child| first_key_decor(child, f))
    } else {
        table
            .key_mut(&key)
            .map(|mut key| f(key.leaf_decor_mut()))
            .is_some()
    }
}

/// Calls `f` with every table that has a `[header]` or `[[header]]`.
fn visit_headers(table: &mut Table, f: &mut dyn FnMut(&mut Table)) {
    for (_, item) in table.iter_mut() {
        match item {
            Item::Table(child) => {
                if !child.is_implicit() && !child.is_dotted() {
                    f(child);
                }
                visit_headers(child, f);
            }
            Item::ArrayOfTables(array) => {
                for child in array.iter_mut() {
                    f(child);
                    visit_headers(child, f);
                }
            }
            _ => {}
        }
    }
}

/// Reads a settings file, `None` when it does not exist; `credentials.toml`
/// is read without following symlinks.
fn read(dir: &Path, name: &str) -> Result<Option<String>, String> {
    let path = dir.join(name);
    let text = if name == CREDENTIALS_FILE {
        private_fs::read_private_text(&path)
    } else {
        match fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    };
    text.map_err(|error| format!("Cannot read {name}: {error}"))
}

/// A settings file as it is on disk; one that does not exist is empty.
fn load<T: Default>(
    dir: &Path,
    name: &str,
    parse: fn(&str) -> Result<Parsed<T>, String>,
) -> Result<Parsed<T>, String> {
    read(dir, name)?.map_or_else(|| Ok(Parsed::default()), |text| parse(&text))
}

/// Parses `credentials.toml`. Errors carry positions and key paths but never
/// the parser's message, which can quote a value.
pub fn parse_credentials(text: &str) -> Result<Parsed<Credentials>, String> {
    let mut parsed: Parsed<Credentials> = config::parse_toml(CREDENTIALS_FILE, text, false)?;
    let credentials = &mut parsed.value;
    let invalid = |path: Vec<&str>, message: String| {
        Invalid {
            path: path.into_iter().map(str::to_string).collect(),
            message,
        }
        .located(CREDENTIALS_FILE, text)
    };
    for (id, profile) in &mut credentials.profiles {
        config::validate_profile_id(id)
            .map_err(|message| invalid(vec!["profiles", id], message))?;
        profile.api_key = config::validate_api_key(&profile.api_key)
            .map_err(|message| invalid(vec!["profiles", id, "api-key"], message))?;
    }
    if let Some(password) = &credentials.web_ui.password {
        crate::web_ui::password::validate(password)
            .map_err(|message| invalid(vec!["web-ui", "password"], message))?;
    }
    if let Some(hash) = &credentials.web_ui.password_hash {
        if !crate::web_ui::password::is_hash(hash) {
            return Err(invalid(
                vec!["web-ui", "password-hash"],
                "Expected an Argon2id hash; replace it with `pap web-ui password rotate`".into(),
            ));
        }
    }
    Ok(parsed)
}

/// Applies the difference between two serializations of the same settings to
/// `target`: changed values are replaced in place (keeping their comments),
/// removed keys are deleted and new ones appended. Nothing else is touched.
fn patch(target: &mut dyn TableLike, from: &dyn TableLike, to: &dyn TableLike) {
    let removed: Vec<String> = from
        .iter()
        .filter(|(key, _)| to.get(key).is_none())
        .map(|(key, _)| key.to_string())
        .collect();
    for key in removed {
        target.remove(&key);
    }
    let empty = toml_edit::Table::new();
    for (key, item) in to.iter() {
        let previous = from.get(key);
        if let Some(table) = item.as_table_like() {
            let previous = previous.and_then(Item::as_table_like).unwrap_or(&empty);
            match target.get_mut(key).and_then(Item::as_table_like_mut) {
                Some(child) => patch(child, previous, table),
                None => {
                    // Only a table with changed values is added.
                    let mut child = toml_edit::Table::new();
                    child.set_implicit(true);
                    patch(&mut child, previous, table);
                    if !child.is_empty() {
                        target.insert(key, Item::Table(child));
                    }
                }
            }
            continue;
        }
        if previous.is_some_and(|previous| previous.to_string() == item.to_string()) {
            continue;
        }
        match (target.get_mut(key), item.as_value()) {
            (Some(Item::Value(existing)), Some(value)) => {
                let decor = existing.decor().clone();
                *existing = value.clone();
                *existing.decor_mut() = decor;
            }
            _ => {
                target.insert(key, item.clone());
            }
        }
    }
}

/// Stops watching when dropped.
pub type Watcher =
    notify_debouncer_mini::Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>;

/// Watches the settings files and applies external edits while the runtime lives.
pub(crate) fn spawn_watcher(
    settings: &Settings,
    runtime: std::sync::Weak<crate::controller::DesktopRuntime>,
    handle: &tokio::runtime::Handle,
) -> Result<Watcher, String> {
    let changed = Arc::new(tokio::sync::Notify::new());
    let notifier = changed.clone();
    let watcher = settings.watch(move || notifier.notify_one())?;
    // Apply edits saved between loading the files and watching them.
    changed.notify_one();
    handle.spawn(async move {
        loop {
            changed.notified().await;
            let Some(runtime) = runtime.upgrade() else {
                break;
            };
            runtime.apply_settings_files().await;
        }
    });
    Ok(watcher)
}
