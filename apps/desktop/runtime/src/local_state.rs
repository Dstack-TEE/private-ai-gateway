//! Secrets that describe this device rather than the user: the values a
//! connected agent's credential fields held before the connection took them
//! over (put back on disconnect), replaced account keys this device still has
//! to revoke, and verifiers of the web UI's browser sessions. They belong with
//! the rest of this machine's state, beside `agent-connections.json` in the app
//! data directory, as an owner-only JSON file, so the settings directory stays
//! safe to sync between devices.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard},
};

use agent_bridge::secrets::SecretStore;
use desktop_core::{contracts::ServiceProvider, private_fs};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LOCAL_STATE_FILE: &str = "local-state.json";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LocalSecrets {
    /// Previous values of agent credential fields, by restore entry.
    pub agent_restore: BTreeMap<String, String>,
    /// Replaced account keys still to revoke or activate, by record ID.
    pub account_cleanup: IndexMap<String, RetiredCredential>,
    /// Hex verifiers of the open web UI sessions, least recently used first;
    /// see `crate::web_ui::Auth`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub web_ui_sessions: Vec<String>,
    /// Fields introduced by a newer build. Keep them when this build rewrites
    /// the file so a downgrade does not discard newer local state.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// An account key replaced or removed locally that the provider still has to
/// revoke (or, for a new key, activate) once reachable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetiredCredential {
    pub profile_id: String,
    pub action: String,
    pub provider: ServiceProvider,
    pub key: String,
    pub revoke: bool,
    /// Fields from newer versions, retained when this credential is rewritten.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// Reads the file; a missing file is empty state.
pub fn load(path: &Path) -> Result<LocalSecrets, String> {
    match private_fs::read_private_text(path)
        .map_err(|error| format!("Cannot read {LOCAL_STATE_FILE}: {error}"))?
    {
        Some(text) => serde_json::from_str(&text).map_err(|_| {
            format!("{LOCAL_STATE_FILE} is damaged; agent restore values and pending key revocations are unavailable")
        }),
        None => Ok(LocalSecrets::default()),
    }
}

/// Replaces the file atomically and leaves it owner-only.
pub fn save(path: &Path, secrets: &LocalSecrets) -> Result<(), String> {
    let text = serde_json::to_string_pretty(secrets)
        .map_err(|_| format!("Cannot encode {LOCAL_STATE_FILE}"))?;
    private_fs::write_private_atomic(path, &text, None)
        .map_err(|error| format!("Cannot save {LOCAL_STATE_FILE}: {error}"))
}

pub struct LocalState {
    path: PathBuf,
    /// A damaged file stays unavailable rather than being overwritten.
    secrets: Mutex<Result<LocalSecrets, String>>,
}

impl LocalState {
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(LOCAL_STATE_FILE);
        Self {
            secrets: Mutex::new(load(&path)),
            path,
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Result<LocalSecrets, String>>, String> {
        self.secrets
            .lock()
            .map_err(|_| "Local state is unavailable".to_string())
    }

    pub fn read(&self) -> Result<LocalSecrets, String> {
        self.lock()?.clone()
    }

    pub fn update<E: From<String>>(
        &self,
        change: impl FnOnce(&mut LocalSecrets) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut current = self.lock()?;
        let saved = current.as_ref().map_err(Clone::clone)?;
        let mut next = saved.clone();
        change(&mut next)?;
        if &next != saved {
            save(&self.path, &next)?;
            *current = Ok(next);
        }
        Ok(())
    }
}

/// Agents park the credential values they take over here.
impl SecretStore for LocalState {
    fn get(&self, entry: &str) -> Result<Option<String>, String> {
        Ok(self.read()?.agent_restore.get(entry).cloned())
    }

    fn set(&self, entry: &str, value: &str) -> Result<(), String> {
        self.update(|secrets| {
            secrets
                .agent_restore
                .insert(entry.to_string(), value.to_string());
            Ok(())
        })
    }

    fn delete(&self, entry: &str) -> Result<(), String> {
        self.update(|secrets| {
            secrets.agent_restore.remove(entry);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_persist_owner_only_and_a_damaged_file_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let state = LocalState::open(dir.path());
        assert_eq!(state.get("restore:codex:1").unwrap(), None);
        state.set("restore:codex:1", "sk-previous").unwrap();
        let path = dir.path().join(LOCAL_STATE_FILE);
        assert_eq!(
            LocalState::open(dir.path())
                .get("restore:codex:1")
                .unwrap()
                .as_deref(),
            Some("sk-previous")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        state.delete("restore:codex:1").unwrap();
        assert!(state.read().unwrap().agent_restore.is_empty());

        std::fs::write(&path, "{ damaged").unwrap();
        let damaged = LocalState::open(dir.path());
        assert!(damaged.get("restore:codex:1").is_err());
        assert!(damaged.set("restore:codex:1", "value").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ damaged");
    }

    #[test]
    fn old_files_load_and_unknown_fields_survive_a_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LOCAL_STATE_FILE);
        std::fs::write(
            &path,
            r#"{
              "agentRestore": {"restore:codex:1": "sk-previous"},
              "accountCleanup": {"retired": {
                "profileId": "work", "action": "revoke", "provider": "redpill",
                "key": "sk-old", "revoke": true, "futureCredentialField": "kept"
              }},
              "futureField": {"enabled": true}
            }"#,
        )
        .unwrap();
        let state = LocalState::open(dir.path());
        state.set("restore:codex:2", "sk-next").unwrap();
        let rewritten = std::fs::read_to_string(path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&rewritten).unwrap();
        assert_eq!(json["futureField"]["enabled"], true);
        assert_eq!(json["agentRestore"]["restore:codex:1"], "sk-previous");
        assert_eq!(
            json["accountCleanup"]["retired"]["futureCredentialField"],
            "kept"
        );
    }

    #[test]
    fn files_without_unknown_fields_match_the_legacy_schema() {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct LegacyLocalSecrets {
            #[allow(dead_code)]
            agent_restore: BTreeMap<String, String>,
            #[allow(dead_code)]
            account_cleanup: IndexMap<String, LegacyRetiredCredential>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct LegacyRetiredCredential {
            #[allow(dead_code)]
            profile_id: String,
            #[allow(dead_code)]
            action: String,
            #[allow(dead_code)]
            provider: ServiceProvider,
            #[allow(dead_code)]
            key: String,
            #[allow(dead_code)]
            revoke: bool,
        }

        let mut state = LocalSecrets::default();
        state.account_cleanup.insert(
            "retired".into(),
            RetiredCredential {
                profile_id: "work".into(),
                action: "revoke".into(),
                provider: ServiceProvider::Redpill,
                key: "sk-old".into(),
                revoke: true,
                extra: BTreeMap::new(),
            },
        );
        let text = serde_json::to_string(&state).unwrap();
        serde_json::from_str::<LegacyLocalSecrets>(&text).unwrap();
    }
}
