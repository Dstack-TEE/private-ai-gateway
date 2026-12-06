//! Which gateway a profile trusts: the dstack app identity (measured app-id
//! and KMS root) its report must carry before protection starts.
//!
//! dstack derives an app's keys from its app-id through the KMS, so the pair
//! names one app across upgrades. The verifier does not appraise the OS image
//! (MRTD, RTMR0-2), so a modified guest can replay another app's public
//! evidence: on its own, reporting the expected identity does not prove it.
//!
//! The presets carry the identity of the gateways this
//! release was built for. A custom profile may configure one
//! (`accepted-subjects` and `accepted-kms-roots`); otherwise the first
//! reported identity is pinned, as SSH pins a host key in `known_hosts`, and a
//! later change blocks protection until the user trusts the new identity. A
//! custom gateway that reports none is verified without one, as before pins.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::private_fs;

pub const GATEWAY_IDENTITIES_FILE: &str = "gateway-identities.json";

/// The dstack KMS root behind the preset gateways (compressed secp256k1).
const BUILTIN_KMS_ROOT: &str = "02a335aea3df11d46ae0a373d3f26fbd1d208572ecc87e630e618dac693b7af721";
/// The preset gateways' app-ids: Rapid and Stable. A gateway deployed under a
/// new app-id must ship here in a release before it serves the preset URLs.
const BUILTIN_SUBJECTS: [&str; 2] = [
    "app-id:0x6c752eebdf0bb2333e3fa1fabf3daf5c90a2f3c7",
    "app-id:0x89c51ab856bee41efe78c40309a4deb277a02a0f",
];
/// The hosts of the preset URLs and of the legacy ones
/// `config::migrated_preset_url` rewrites.
const BUILTIN_HOSTS: [&str; 4] = [
    "rapid.api.redpill.ai",
    "rapid.inference.phala.com",
    "tee.redpill.ai",
    "inference.phala.com",
];

/// Accepted dstack identities: `app-id:0x<hex>` subjects and the KMS root
/// public keys (secp256k1 hex) their keys must chain to. A service passes
/// only when both match.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GatewayAnchors {
    pub accepted_subjects: Vec<String>,
    pub accepted_kms_roots: Vec<String>,
}

/// The identity built in for a URL on a preset gateway's host, if any.
pub fn builtin_anchors(remote_url: &str) -> Option<GatewayAnchors> {
    is_builtin(remote_url).then(|| GatewayAnchors {
        accepted_subjects: BUILTIN_SUBJECTS.map(str::to_owned).to_vec(),
        accepted_kms_roots: vec![BUILTIN_KMS_ROOT.to_owned()],
    })
}

pub fn is_builtin(remote_url: &str) -> bool {
    url::Url::parse(remote_url).is_ok_and(|url| url.host_str().is_some_and(is_builtin_host))
}

/// Whether `host` serves a preset gateway, in any case or with a root dot.
pub fn is_builtin_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    BUILTIN_HOSTS
        .iter()
        .any(|builtin| builtin.eq_ignore_ascii_case(host))
}

/// Checks the form of configured anchors: both lists or neither, app-id
/// subjects in hex, KMS roots as compressed (33-byte) or uncompressed
/// (65-byte) public keys. The verifier checks that a root is on the curve.
pub fn validate_anchors(subjects: &[String], kms_roots: &[String]) -> Result<(), String> {
    if subjects.is_empty() != kms_roots.is_empty() {
        return Err(
            "accepted-subjects and accepted-kms-roots must be set together; a gateway identity needs both its app-id and its KMS root"
                .into(),
        );
    }
    for subject in subjects {
        let valid = subject
            .strip_prefix("app-id:0x")
            .is_some_and(|hex| !hex.is_empty() && hex.len() % 2 == 0 && is_hex(hex));
        if !valid {
            return Err(format!(
                "Invalid accepted subject {subject:?}: expected app-id:0x followed by hex"
            ));
        }
    }
    for root in kms_roots {
        if !(matches!(root.len(), 66 | 130) && is_hex(root)) {
            return Err(format!(
                "Invalid accepted KMS root {root:?}: expected a secp256k1 public key in hex"
            ));
        }
    }
    Ok(())
}

fn is_hex(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The dstack app identity a gateway's evidence reports.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayIdentity {
    /// `app-id:0x<hex>`, as measured into RTMR3.
    pub subject: String,
    /// The KMS root the app's keys chain to, compressed secp256k1 hex.
    pub kms_root: String,
}

impl GatewayIdentity {
    pub fn anchors(&self) -> GatewayAnchors {
        GatewayAnchors {
            accepted_subjects: vec![self.subject.clone()],
            accepted_kms_roots: vec![self.kms_root.clone()],
        }
    }
}

/// A verified gateway that reported another identity than the pinned one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
pub struct GatewayIdentityChange {
    pub remote_url: String,
    pub pinned: GatewayIdentity,
    pub presented: GatewayIdentity,
}

/// The URL a pin is kept under: normalized, without a DNS root dot, so
/// spellings of one gateway share its pin.
fn pin_key(remote_url: &str) -> String {
    let normalized =
        crate::config::normalize_url(remote_url).unwrap_or_else(|_| remote_url.to_owned());
    let Ok(mut url) = url::Url::parse(&normalized) else {
        return normalized;
    };
    if let Some(host) = url
        .host_str()
        .and_then(|host| host.strip_suffix('.'))
        .map(str::to_owned)
    {
        let _ = url.set_host(Some(&host));
    }
    url.as_str().trim_end_matches('/').to_owned()
}

/// Pinned identities by gateway URL, in an owner-only JSON file in the app
/// data directory beside the rest of this device's state. Keyed by URL like
/// `known_hosts` by host, so profiles for one gateway share its pin.
pub struct PinStore {
    path: PathBuf,
}

// One backend writes the file; this serializes its read-modify-write cycles.
static WRITES: Mutex<()> = Mutex::new(());

impl PinStore {
    pub fn open() -> Result<Self, String> {
        Ok(Self::at(&crate::paths::app_data_dir()?))
    }

    pub fn at(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(GATEWAY_IDENTITIES_FILE),
        }
    }

    pub fn get(&self, remote_url: &str) -> Result<Option<GatewayIdentity>, String> {
        Ok(self.read()?.remove(&pin_key(remote_url)))
    }

    pub fn pin(&self, remote_url: &str, identity: GatewayIdentity) -> Result<(), String> {
        let _write = WRITES.lock().map_err(|_| unavailable())?;
        let mut pins = self.read()?;
        pins.insert(pin_key(remote_url), identity);
        self.write(&pins)
    }

    /// Forgets the pin, so the next protected start pins what the gateway
    /// reports then. Returns whether there was one.
    pub fn forget(&self, remote_url: &str) -> Result<bool, String> {
        let _write = WRITES.lock().map_err(|_| unavailable())?;
        let mut pins = self.read()?;
        if pins.remove(&pin_key(remote_url)).is_none() {
            return Ok(false);
        }
        self.write(&pins)?;
        Ok(true)
    }

    fn read(&self) -> Result<BTreeMap<String, GatewayIdentity>, String> {
        match private_fs::read_private_text(&self.path)
            .map_err(|error| format!("Cannot read {GATEWAY_IDENTITIES_FILE}: {error}"))?
        {
            // A damaged file fails closed: no identity is pinned over it.
            Some(text) => serde_json::from_str(&text)
                .map_err(|_| format!("{GATEWAY_IDENTITIES_FILE} is damaged; remove it to pin gateway identities again")),
            None => Ok(BTreeMap::new()),
        }
    }

    fn write(&self, pins: &BTreeMap<String, GatewayIdentity>) -> Result<(), String> {
        let text = serde_json::to_string_pretty(pins)
            .map_err(|_| format!("Cannot encode {GATEWAY_IDENTITIES_FILE}"))?;
        private_fs::write_private_atomic(&self.path, &text, None)
            .map_err(|error| format!("Cannot save {GATEWAY_IDENTITIES_FILE}: {error}"))
    }
}

fn unavailable() -> String {
    "Pinned gateway identities are unavailable".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::ServiceProvider;

    #[test]
    fn presets_and_their_legacy_urls_carry_the_builtin_identity() {
        for provider in [ServiceProvider::Phala, ServiceProvider::Redpill] {
            let url = provider.preset_url().unwrap();
            assert!(builtin_anchors(url).is_some(), "{url}");
        }
        for legacy in ["https://inference.phala.com", "https://tee.redpill.ai"] {
            let migrated = crate::config::migrated_preset_url(
                if legacy.contains("phala") {
                    ServiceProvider::Phala
                } else {
                    ServiceProvider::Redpill
                },
                legacy,
            );
            assert!(migrated.is_some(), "{legacy} must be a migrated preset URL");
            assert!(builtin_anchors(legacy).is_some(), "{legacy}");
        }
        let anchors = builtin_anchors("https://rapid.api.redpill.ai").unwrap();
        validate_anchors(&anchors.accepted_subjects, &anchors.accepted_kms_roots).unwrap();
        for spelling in [
            "https://rapid.api.redpill.ai/x",
            "https://RAPID.api.redpill.ai.:8443/",
        ] {
            assert!(builtin_anchors(spelling).is_some(), "{spelling}");
        }
        for other in [
            "https://gateway.example",
            "https://gateway.example/rapid.api.redpill.ai",
            "https://rapid.api.redpill.ai.gateway.example",
            "https://x.rapid.api.redpill.ai",
        ] {
            assert_eq!(builtin_anchors(other), None, "{other}");
        }
    }

    #[test]
    fn anchors_need_both_halves_in_hex() {
        let subject = vec!["app-id:0xabcd".to_string()];
        let root = vec![BUILTIN_KMS_ROOT.to_string()];
        assert!(validate_anchors(&[], &[]).is_ok());
        assert!(validate_anchors(&subject, &root).is_ok());
        assert!(validate_anchors(&subject, &[]).is_err());
        assert!(validate_anchors(&[], &root).is_err());
        for bad in ["0xabcd", "app-id:0x", "app-id:0xabc", "app-id:0xzz"] {
            assert!(validate_anchors(&[bad.into()], &root).is_err(), "{bad}");
        }
        assert!(validate_anchors(&subject, &["02ab".into()]).is_err());
    }

    #[test]
    fn pins_persist_per_gateway_url() {
        let dir = tempfile::tempdir().unwrap();
        let store = PinStore::at(dir.path());
        let identity = GatewayIdentity {
            subject: "app-id:0xab".into(),
            kms_root: BUILTIN_KMS_ROOT.into(),
        };
        assert_eq!(store.get("https://a.example").unwrap(), None);
        store.pin("https://a.example", identity.clone()).unwrap();
        assert_eq!(
            PinStore::at(dir.path()).get("https://a.example").unwrap(),
            Some(identity)
        );
        assert_eq!(store.get("https://b.example").unwrap(), None);
        for spelling in [
            "https://A.example/",
            "https://a.example:443",
            "https://a.example.",
        ] {
            assert!(store.get(spelling).unwrap().is_some(), "{spelling}");
        }
        for other in ["https://a.example:8443", "https://a.example/other"] {
            assert_eq!(store.get(other).unwrap(), None, "{other}");
        }

        std::fs::write(dir.path().join(GATEWAY_IDENTITIES_FILE), "not json").unwrap();
        assert!(store.get("https://a.example").is_err());
    }
}
