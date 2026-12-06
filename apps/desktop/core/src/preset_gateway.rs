//! What the RedPill and Phala preset gateways must show beyond a verified
//! report: the app identity below, and a publicly trusted certificate.

/// The dstack app-ids of the preset gateways, Rapid and Stable. A gateway
/// deployed under a new app-id must ship here in a release before it serves a
/// preset host.
pub const ACCEPTED_SUBJECTS: [&str; 2] = [
    "app-id:0x6c752eebdf0bb2333e3fa1fabf3daf5c90a2f3c7",
    "app-id:0x89c51ab856bee41efe78c40309a4deb277a02a0f",
];
/// The dstack KMS root of the preset gateways (compressed secp256k1).
pub const KMS_ROOT_PUBLIC_KEY: &str =
    "02a335aea3df11d46ae0a373d3f26fbd1d208572ecc87e630e618dac693b7af721";
/// The hosts of the preset gateways: those of the preset URLs, of the legacy
/// ones `config::migrated_preset_url` rewrites, and `api.redpill.ai`.
const HOSTS: [&str; 5] = [
    "rapid.api.redpill.ai",
    "rapid.inference.phala.com",
    "api.redpill.ai",
    "tee.redpill.ai",
    "inference.phala.com",
];

/// Whether `host` is a preset gateway's, in any case or with a root dot.
pub fn is_preset_host(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    HOSTS.iter().any(|preset| preset.eq_ignore_ascii_case(host))
}

/// Whether `url` is on a preset gateway's host, whatever its path or port.
pub fn is_preset_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| url.host_str().is_some_and(is_preset_host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::migrated_preset_url, contracts::ServiceProvider};

    #[test]
    fn presets_are_matched_by_host() {
        for provider in ServiceProvider::ALL {
            if let Some(url) = provider.preset_url() {
                assert!(is_preset_url(url), "{url}");
            }
        }
        for (provider, legacy) in [
            (ServiceProvider::Phala, "https://inference.phala.com"),
            (ServiceProvider::Redpill, "https://tee.redpill.ai"),
        ] {
            assert!(migrated_preset_url(provider, legacy).is_some());
            assert!(is_preset_url(legacy), "{legacy}");
        }
        assert!(is_preset_url("https://api.redpill.ai"));
        assert!(is_preset_url("https://rapid.api.redpill.ai/x"));
        assert!(is_preset_url("https://RAPID.api.redpill.ai.:8443/"));
        for other in [
            "https://gateway.example/rapid.api.redpill.ai",
            "https://rapid.api.redpill.ai.gateway.example",
            "https://x.rapid.api.redpill.ai",
        ] {
            assert!(!is_preset_url(other), "{other}");
        }
    }
}
