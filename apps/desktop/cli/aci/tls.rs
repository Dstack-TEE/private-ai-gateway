//! TLS client that observes the first leaf SPKI and enforces the verified pin.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, DigitallySignedStruct, Error as RustlsError, OtherError, SignatureScheme,
};
use sha2::{Digest, Sha256};
use x509_parser::prelude::parse_x509_certificate;

/// Client for Private AI Proxy's ACI commands: it has no pin before the first handshake — that
/// is how it learns the SPKI to check at §9.1(6) — so it records what it sees
/// and enforces any pin registered afterwards.
pub fn observing_spki_client(
    observations: Arc<SpkiObservations>,
    connect_timeout_seconds: u64,
    read_timeout_seconds: u64,
) -> Result<reqwest::Client, String> {
    let tls = observing_spki_config(observations, webpki_root_store())?;
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(connect_timeout_seconds))
        .read_timeout(Duration::from_secs(read_timeout_seconds))
        .redirect(reqwest::redirect::Policy::none())
        .use_preconfigured_tls(tls)
        .build()
        .map_err(|e| e.to_string())
}

fn observing_spki_config(
    observations: Arc<SpkiObservations>,
    roots: Arc<rustls::RootCertStore>,
) -> Result<rustls::ClientConfig, String> {
    crate::install_crypto_provider();
    let inner = rustls::client::WebPkiServerVerifier::builder(roots)
        .build()
        .map_err(|e| format!("failed to build TLS verifier: {e}"))?;
    Ok(rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(ObservingSpkiVerifier {
            inner,
            observations,
        }))
        .with_no_client_auth())
}

/// Client for public HTTPS services, such as the DCAP collateral services: it
/// validates the server's chain to the bundled Mozilla roots the ACI client
/// also starts from, so it accepts the same certificates on every platform
/// rather than following each OS's own verifier and policy.
pub fn webpki_client(
    connect_timeout: Duration,
    timeout: Duration,
) -> Result<reqwest::Client, String> {
    crate::install_crypto_provider();
    let tls = rustls::ClientConfig::builder()
        .with_root_certificates(webpki_root_store())
        .with_no_client_auth();
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .use_preconfigured_tls(tls)
        .build()
        .map_err(|e| format!("failed to build HTTP client: {}", error_chain_message(&e)))
}

fn webpki_root_store() -> Arc<rustls::RootCertStore> {
    Arc::new(rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    })
}

/// Per-hostname record of observed leaf SPKIs and registered pins, shared
/// between an [`observing_spki_client`] and the code that owns it.
#[derive(Debug, Default)]
pub struct SpkiObservations {
    observed: Mutex<HashMap<String, String>>,
    pins: Mutex<HashMap<String, Vec<String>>>,
}

/// A handshake presented a leaf key outside the pin set registered for its
/// host. The verifier returns it as the documented custom-verifier error
/// (`CertificateError::Other`), so the refusal is attributable to the one
/// request whose handshake it failed; see [`is_pin_mismatch`].
#[derive(Debug)]
pub struct PinMismatch;

impl fmt::Display for PinMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("server TLS key is not in the pinned set")
    }
}

impl std::error::Error for PinMismatch {}

/// Whether `error` (for example a `reqwest::Error`) failed because the TLS
/// pin refused this request's handshake.
pub fn is_pin_mismatch(error: &(dyn std::error::Error + 'static)) -> bool {
    error_chain(error).any(|error| {
        matches!(
            error.downcast_ref::<RustlsError>(),
            Some(RustlsError::InvalidCertificate(CertificateError::Other(OtherError(inner))))
                if inner.is::<PinMismatch>()
        )
    })
}

/// `error` and its causes. The connector surfaces a handshake's
/// `rustls::Error` as the payload of (possibly nested) `io::Error`s, which
/// `source()` skips, so an `io::Error` link is descended through
/// `io::Error::get_ref` and every other link through `source()`.
pub fn error_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    std::iter::successors(Some(error), |error| {
        match error.downcast_ref::<std::io::Error>() {
            Some(io) => io
                .get_ref()
                .map(|inner| inner as &(dyn std::error::Error + 'static)),
            None => error.source(),
        }
    })
}

/// `error` and its causes on one line, outermost first, such as "error sending
/// request for url (…): client error (Connect): tcp connect error: Connection
/// refused (os error 61)". A cause its parent already displays (an `io::Error`
/// shows the error it carries) is not repeated.
pub fn error_chain_message(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    for cause in error_chain(error) {
        let text = cause.to_string();
        if parts.last().is_none_or(|parent| !parent.contains(&text)) {
            parts.push(text);
        }
    }
    parts.join(": ")
}

impl SpkiObservations {
    /// The leaf SPKI sha256 (hex) observed on the most recent TLS handshake
    /// to `host`; `None` for hosts never contacted over TLS.
    pub fn observed_spki(&self, host: &str) -> Option<String> {
        self.observed
            .lock()
            .expect("observed-SPKI map poisoned")
            .get(&host.to_ascii_lowercase())
            .cloned()
    }

    /// Enforce the pin set `spkis` (sha256 hex) on every future TLS handshake
    /// to `host`: a handshake presenting any other key fails closed. Like an
    /// HPKP pin set (RFC 7469 §2.6), any one member satisfies the pin.
    pub fn pin(&self, host: &str, spkis: &[String]) {
        let mut spkis: Vec<String> = spkis.iter().map(|s| s.to_ascii_lowercase()).collect();
        spkis.sort();
        spkis.dedup();
        self.pins
            .lock()
            .expect("SPKI pin map poisoned")
            .insert(host.to_ascii_lowercase(), spkis);
    }

    /// The pin set currently enforced for `host`, sorted; empty when unpinned.
    pub fn pinned_spkis(&self, host: &str) -> Vec<String> {
        self.pins
            .lock()
            .expect("SPKI pin map poisoned")
            .get(&host.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    /// Enforce any pin registered for `host`, then record the SPKI observed.
    /// A rejected handshake records nothing: the observation map feeds
    /// transcripts, which must never report a key that was refused.
    fn observe(&self, host: String, spki: String) -> Result<(), RustlsError> {
        if let Some(expected) = self.pins.lock().expect("SPKI pin map poisoned").get(&host) {
            if !expected.contains(&spki) {
                return Err(RustlsError::InvalidCertificate(CertificateError::Other(
                    OtherError(Arc::new(PinMismatch)),
                )));
            }
        }
        self.observed
            .lock()
            .expect("observed-SPKI map poisoned")
            .insert(host, spki);
        Ok(())
    }
}

/// Records the leaf SPKI per hostname and enforces registered pins. ACI's root
/// of trust is the attested keyset (§1.1), and an attested certificate may be
/// self-signed, so the certificate chain is not consulted in general. The
/// preset gateways have publicly trusted certificates, and for them the chain
/// and host name must also verify, on every handshake: attestation alone does
/// not yet show that the attested app is the one that operates the host.
struct ObservingSpkiVerifier {
    /// The preset hosts' certificates, and every host's handshake signatures.
    inner: Arc<dyn ServerCertVerifier>,
    observations: Arc<SpkiObservations>,
}

impl fmt::Debug for ObservingSpkiVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ObservingSpkiVerifier").finish()
    }
}

impl ServerCertVerifier for ObservingSpkiVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        let host = server_name_string(server_name);
        if desktop_core::gateway_identity::is_builtin_host(&host) {
            self.inner.verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                now,
            )?;
        }
        self.observations
            .observe(host, leaf_spki_sha256_hex(end_entity)?)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

pub(crate) fn leaf_spki_sha256_hex(end_entity: &CertificateDer<'_>) -> Result<String, RustlsError> {
    let (_, cert) = parse_x509_certificate(end_entity.as_ref())
        .map_err(|_| RustlsError::InvalidCertificate(CertificateError::BadEncoding))?;
    Ok(hex::encode(Sha256::digest(cert.public_key().raw)))
}

fn server_name_string(name: &ServerName<'_>) -> String {
    match name {
        ServerName::DnsName(dns) => dns.as_ref().to_ascii_lowercase(),
        ServerName::IpAddress(ip) => std::net::IpAddr::from(*ip).to_string(),
        other => format!("{other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_set_accepts_any_member() {
        let observations = SpkiObservations::default();
        let (a, b) = ("aa".repeat(32), "bb".repeat(32));
        observations.pin("Host.Example", &[b.to_ascii_uppercase(), a.clone()]);
        assert_eq!(
            observations.pinned_spkis("host.example"),
            vec![a.clone(), b.clone()]
        );

        assert!(observations
            .observe("host.example".into(), b.clone())
            .is_ok());

        let refused = observations.observe("host.example".into(), "cc".repeat(32));
        assert!(refused.is_err());
        // A refused key is never reported as observed.
        assert_eq!(observations.observed_spki("host.example"), Some(b));
    }

    const PRESET: &str = "rapid.api.redpill.ai";

    /// A handshake with a server for `host` that presents `key`, under `roots`
    /// and with the key pinned as an attested report would.
    fn handshake(
        host: &str,
        key: &rcgen::CertifiedKey<rcgen::KeyPair>,
        roots: rustls::RootCertStore,
    ) -> Result<String, RustlsError> {
        let observations = Arc::new(SpkiObservations::default());
        let spki = leaf_spki_sha256_hex(key.cert.der()).unwrap();
        observations.pin(host, std::slice::from_ref(&spki));
        let config = observing_spki_config(observations.clone(), Arc::new(roots)).unwrap();
        let name = ServerName::try_from(host.to_string()).unwrap();
        let mut client = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
        let server = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::try_from(key.signing_key.serialize_der())
                    .unwrap(),
            )
            .unwrap();
        let mut server = rustls::ServerConnection::new(Arc::new(server)).unwrap();
        while client.is_handshaking() {
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut wire.as_slice()).unwrap();
            server.process_new_packets()?;
            let mut wire = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            let mut wire = wire.as_slice();
            while !wire.is_empty() {
                client.read_tls(&mut wire).unwrap();
                client.process_new_packets()?;
            }
        }
        assert_eq!(observations.observed_spki(host), Some(spki.clone()));
        Ok(spki)
    }

    /// The attested pin does not stand in for a preset's public certificate,
    /// nor is one required of any other host.
    #[test]
    fn only_preset_hosts_need_a_publicly_trusted_certificate() {
        let key = |host: &str| rcgen::generate_simple_self_signed([host.to_string()]).unwrap();
        let trusting = |key: &rcgen::CertifiedKey<rcgen::KeyPair>| {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(key.cert.der().clone()).unwrap();
            roots
        };
        let refused = |result| match result {
            Err(RustlsError::InvalidCertificate(error)) => error,
            other => panic!("the certificate must be refused, got {other:?}"),
        };
        let preset = key(PRESET);
        let other = key("gw.example");
        let public = || (*webpki_root_store()).clone();

        // Untrusted, then trusted for another host.
        assert!(matches!(
            refused(handshake(PRESET, &preset, public())),
            CertificateError::UnknownIssuer
        ));
        assert!(matches!(
            refused(handshake(PRESET, &other, trusting(&other))),
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        ));
        assert!(handshake(PRESET, &preset, trusting(&preset)).is_ok());
        // A custom host may be self-signed, also for another name.
        assert!(handshake("gw.example", &other, public()).is_ok());
        assert!(handshake("gw.example", &preset, public()).is_ok());
    }

    /// Pins are registered under `host_of(url)` and enforced under the
    /// handshake's server name; the two must agree or a pin never applies.
    #[test]
    fn url_hosts_match_tls_server_names() {
        for (url, name) in [
            ("https://[::1]:8443/v1", "::1"),
            ("https://127.0.0.1:8443", "127.0.0.1"),
            ("https://API.Example.com", "api.example.com"),
        ] {
            let server_name = ServerName::try_from(name).unwrap();
            assert_eq!(
                crate::client::host_of(url).unwrap(),
                server_name_string(&server_name),
                "{url}"
            );
        }
    }
}
