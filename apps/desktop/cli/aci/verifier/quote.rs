//! The §9.1(1) quote steps that need this client's DCAP library.
//!
//! The evidence handling and the report-data comparison come from
//! `aci-verify`; parsing and verifying the quote to its vendor root happen
//! here.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use aci_verify::quote::quote_bytes;
pub use aci_verify::quote::QuoteStepError;
use dcap_qvl::collateral::{CollateralClient, INTEL_PCS_URL, PHALA_PCCS_URL};
use dcap_qvl::configs::DefaultConfig;
use dcap_qvl::http::{HttpClient, HttpResponse};
use dcap_qvl::quote::Quote;
use dcap_qvl::verify::{rustcrypto, VerifiedReport};
use dcap_qvl::QuoteCollateralV3;
use serde_json::Value;
use tokio::time::{timeout_at, Instant};

use crate::aci::tls::{error_chain_message, webpki_client};

pub const DEFAULT_PCCS_URL: &str = PHALA_PCCS_URL;
const COLLATERAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COLLATERAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PCCS_ATTEMPT_LIMIT: Duration = Duration::from_secs(10);
// Leave time to return the attempt diagnostics and finish the appraisal.
const APPRAISAL_RESERVE: Duration = Duration::from_millis(100);
const TCB_STATUSES_WITHOUT_WARNING: &[&str] = &["UpToDate", "SWHardeningNeeded"];

#[derive(Debug)]
pub(super) struct VerifiedQuote {
    pub tcb_detail: String,
    pub tee_type: &'static str,
    pub collateral_source: String,
}

impl VerifiedQuote {
    fn new(report: VerifiedReport, collateral_source: String) -> Self {
        let status = report.status;
        let mut tcb_detail = if TCB_STATUSES_WITHOUT_WARNING.contains(&status.as_str()) {
            format!("TCB status {status}")
        } else {
            format!("WARNING: TCB status {status} requires attention")
        };
        if !report.advisory_ids.is_empty() {
            tcb_detail.push_str(", advisories ");
            tcb_detail.push_str(&report.advisory_ids.join(", "));
        }
        Self {
            tcb_detail,
            tee_type: if report.report.is_sgx() { "sgx" } else { "tdx" },
            collateral_source,
        }
    }
}

pub(super) fn parse_quote_evidence(evidence: &Value) -> Result<(Vec<u8>, Quote), QuoteStepError> {
    let raw = quote_bytes(evidence)?;
    let quote = Quote::parse(&raw).map_err(|e| QuoteStepError::UnparsableQuote(e.to_string()))?;
    Ok((raw, quote))
}

/// Verify the quote to its vendor root and confirm the report's claimed
/// `tee_type` is the one the quote actually carries.
pub(super) async fn verify_quote_to_root(
    raw_quote: &[u8],
    pccs_url: &str,
    now_secs: u64,
    deadline: Instant,
    claimed_tee_type: &str,
) -> Result<VerifiedQuote, QuoteStepError> {
    let http = webpki_client(COLLATERAL_CONNECT_TIMEOUT, COLLATERAL_REQUEST_TIMEOUT)
        .map(CollateralHttp)
        .map_err(|reason| QuoteStepError::Collateral {
            url: pccs_url.to_string(),
            reason,
        })?;
    let verified = verify_with_collateral_sources(pccs_url, deadline, |url| {
        let client = CollateralClient::<DefaultConfig, _>::new(http.clone(), url);
        verify_collateral(
            raw_quote,
            now_secs,
            async move { client.fetch(raw_quote).await },
        )
    })
    .await?;
    if claimed_tee_type != verified.tee_type {
        return Err(QuoteStepError::TeeTypeMismatch {
            reported: claimed_tee_type.to_string(),
            verified: verified.tee_type,
        });
    }
    Ok(verified)
}

#[derive(Debug, thiserror::Error)]
enum AttemptError {
    #[error("collateral fetch failed: {0:#}")]
    Fetch(anyhow::Error),
    #[error("quote verification failed: {0:#}")]
    Verify(anyhow::Error),
    #[error("collateral attempt timed out")]
    Timeout,
}

impl AttemptError {
    fn is_revoked(&self) -> bool {
        // dcap-qvl 0.7.1 returns anyhow errors. Match only its exact
        // authenticated TCB and certificate revocation errors.
        matches!(self, Self::Verify(error) if error.chain().any(|cause| {
            matches!(
                cause.to_string().as_str(),
                "TCB status is invalid: Revoked" | "CertRevoked"
            )
        }))
    }
}

async fn verify_collateral(
    raw_quote: &[u8],
    now_secs: u64,
    fetch: impl Future<Output = anyhow::Result<QuoteCollateralV3>>,
) -> Result<VerifiedReport, AttemptError> {
    let collateral = fetch.await.map_err(AttemptError::Fetch)?;
    let raw_quote = raw_quote.to_vec();
    tokio::task::spawn_blocking(move || rustcrypto::verify(&raw_quote, &collateral, now_secs))
        .await
        .map_err(|error| AttemptError::Verify(error.into()))?
        .map_err(AttemptError::Verify)
}

async fn verify_with_collateral_sources<'a, Attempt>(
    pccs_url: &'a str,
    deadline: Instant,
    attempt: impl Fn(&'a str) -> Attempt,
) -> Result<VerifiedQuote, QuoteStepError>
where
    Attempt: Future<Output = Result<VerifiedReport, AttemptError>>,
{
    let now = Instant::now();
    let budget = deadline
        .saturating_duration_since(now)
        .saturating_sub(APPRAISAL_RESERVE);
    let pccs_deadline = now + PCCS_ATTEMPT_LIMIT.min(budget / 2);
    let pccs_error = match timeout_at(pccs_deadline, attempt(pccs_url)).await {
        Ok(Ok(report)) => return Ok(VerifiedQuote::new(report, pccs_url.into())),
        Ok(Err(error)) if error.is_revoked() => {
            return Err(QuoteStepError::Verification(format!("{pccs_url}: {error}")));
        }
        Ok(Err(error)) => error,
        Err(_) => AttemptError::Timeout,
    };

    // Revocation from the primary service is terminal. A fallback is only
    // useful when the primary could not furnish a verified quote.
    let pcs_result = timeout_at(now + budget, attempt(INTEL_PCS_URL))
        .await
        .unwrap_or(Err(AttemptError::Timeout));
    match pcs_result {
        Ok(report) => Ok(VerifiedQuote::new(
            report,
            format!("Intel PCS ({INTEL_PCS_URL}). PCCS ({pccs_url}) {pccs_error}"),
        )),
        Err(pcs_error) => {
            let reason = format!("Intel PCS ({INTEL_PCS_URL}) {pcs_error}");
            match (&pccs_error, &pcs_error) {
                (AttemptError::Verify(_), _) | (_, AttemptError::Verify(_)) => {
                    Err(QuoteStepError::Verification(format!(
                        "PCCS ({pccs_url}) {pccs_error}. {reason}"
                    )))
                }
                _ => Err(QuoteStepError::Collateral {
                    url: pccs_url.into(),
                    reason: format!("{pccs_error}. {reason}"),
                }),
            }
        }
    }
}

/// The collateral services' transport: [`webpki_client`] rather than
/// `dcap_qvl`'s default client, which verifies certificates with the OS
/// (Security.framework on macOS) and failed there to reach the Phala PCCS
/// that curl and this client's attestation fetch reached.
#[derive(Clone)]
struct CollateralHttp(reqwest::Client);

impl HttpClient for CollateralHttp {
    async fn get(&self, url: &str) -> anyhow::Result<HttpResponse> {
        let transport_error = |error: reqwest::Error| anyhow::anyhow!(error_chain_message(&error));
        let response = self.0.get(url).send().await.map_err(transport_error)?;
        let status = response.status();
        if status.is_server_error() {
            anyhow::bail!("{url} answered HTTP {}", status.as_u16());
        }
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                let value = value
                    .to_str()
                    .map_err(|_| anyhow::anyhow!("header {name} is not ASCII"))?;
                Ok((name.as_str().to_string(), value.to_string()))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        let body = response.bytes().await.map_err(transport_error)?.to_vec();
        Ok(HttpResponse {
            status: status.as_u16(),
            headers,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aci::verifier::appraisal::{online_quote_check, CheckId};
    use crate::client::VERIFICATION_TIMEOUT;

    // Raw quote extracted from tests/fixtures/dstack/tdx-lite-v1-attest.json.
    const QUOTE: &[u8] = include_bytes!("fixtures/tdx-lite-v1.quote");
    const CAPTURED_AT: u64 = 1_796_156_056;
    // Intel PCS early evaluation set captured December 6, 2026 at 7:49:46 a.m. PST.
    const OUTDATED_AT: u64 = 1_796_572_186;

    fn collateral() -> QuoteCollateralV3 {
        serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/dstack/tdx-lite-v1-attest-collateral.json"
        ))
        .unwrap()
    }

    fn outdated_collateral() -> QuoteCollateralV3 {
        serde_json::from_str(include_str!("fixtures/tdx-outdated-collateral.json")).unwrap()
    }

    fn deadline() -> Instant {
        Instant::now() + VERIFICATION_TIMEOUT
    }

    #[test]
    fn up_to_date_and_software_hardening_needed_show_status_and_advisories() {
        let mut report = rustcrypto::verify(QUOTE, &collateral(), CAPTURED_AT).unwrap();
        assert_eq!(report.status, "UpToDate");
        let quote = VerifiedQuote::new(report.clone(), DEFAULT_PCCS_URL.into());
        assert_eq!(quote.tcb_detail, "TCB status UpToDate");

        report.status = "SWHardeningNeeded".into();
        report.advisory_ids = vec!["INTEL-SA-00289".into()];
        let check = online_quote_check(Ok(VerifiedQuote::new(report, DEFAULT_PCCS_URL.into())));
        assert!(check.passed());
        assert!(check
            .detail
            .starts_with("TCB status SWHardeningNeeded, advisories INTEL-SA-00289"));
    }

    #[tokio::test]
    async fn out_of_date_quote_passes_id_1_with_a_warning() {
        let result = verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline(), |url| {
            assert_eq!(url, DEFAULT_PCCS_URL);
            verify_collateral(QUOTE, OUTDATED_AT, async { Ok(outdated_collateral()) })
        })
        .await;
        let check = online_quote_check(result);
        assert_eq!(check.id, CheckId::Quote);
        assert!(check.passed(), "{}", check.detail);
        assert!(check.detail.starts_with("WARNING: TCB status OutOfDate"));
        assert!(check.detail.contains("INTEL-SA-01439"), "{}", check.detail);
    }

    #[tokio::test]
    async fn expired_or_unverifiable_pccs_collateral_falls_back() {
        let after_expiry = 1_798_761_600; // January 1, 2027 at 00:00 UTC.
        let mut invalid = collateral();
        invalid.tcb_info_signature[0] ^= 1;
        for (now, pccs_collateral, pcs_collateral, reason) in [
            (after_expiry, collateral(), outdated_collateral(), "expired"),
            (
                CAPTURED_AT,
                invalid,
                collateral(),
                "Signature is invalid for tcb_info",
            ),
        ] {
            let verified = verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline(), |url| {
                let bundle = if url == DEFAULT_PCCS_URL {
                    &pccs_collateral
                } else {
                    assert_eq!(url, INTEL_PCS_URL);
                    &pcs_collateral
                };
                verify_collateral(QUOTE, now, std::future::ready(Ok(bundle.clone())))
            })
            .await
            .unwrap();
            assert!(verified.collateral_source.contains(INTEL_PCS_URL));
            assert!(
                verified.collateral_source.contains(reason),
                "{}",
                verified.collateral_source
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn intel_pcs_is_used_when_pccs_times_out() {
        let verified = verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline(), |url| {
            verify_collateral(QUOTE, CAPTURED_AT, async move {
                if url == DEFAULT_PCCS_URL {
                    std::future::pending().await
                } else {
                    assert_eq!(url, INTEL_PCS_URL);
                    Ok(collateral())
                }
            })
        })
        .await
        .unwrap();
        assert!(verified.collateral_source.contains(INTEL_PCS_URL));
        assert!(verified.collateral_source.contains("timed out"));
    }

    #[tokio::test]
    async fn forged_quote_fails_against_both_sources() {
        let mut forged = QUOTE.to_vec();
        // Change a byte in the signed TD report, keeping the quote parseable.
        forged[100] ^= 1;
        let result = verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline(), |_| {
            verify_collateral(&forged, CAPTURED_AT, async { Ok(collateral()) })
        })
        .await;
        let check = online_quote_check(result);
        assert!(!check.passed());
        assert!(check.detail.contains(DEFAULT_PCCS_URL));
        assert!(check.detail.contains(INTEL_PCS_URL));
        assert_eq!(
            check
                .detail
                .matches("ISV enclave report signature is invalid")
                .count(),
            2,
            "{}",
            check.detail
        );
    }

    #[tokio::test]
    async fn authenticated_revocation_fails_without_retry() {
        use rcgen::{
            date_time_ymd, BasicConstraints, CertificateParams, CertificateRevocationListParams,
            IsCa, Issuer, KeyIdMethod, KeyPair, KeyUsagePurpose, RevokedCertParams, SerialNumber,
            PKCS_ECDSA_P256_SHA256,
        };

        // Exercise dcap-qvl's certificate revocation check using a test root.
        let serial = SerialNumber::from(1);
        let mut root = CertificateParams::default();
        root.serial_number = Some(serial.clone());
        root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        root.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let certificate = root.self_signed(&key).unwrap();
        let issuer = Issuer::from_params(&root, key);
        let revoked = CertificateRevocationListParams {
            this_update: date_time_ymd(2026, 11, 30),
            next_update: date_time_ymd(2026, 12, 30),
            crl_number: SerialNumber::from(2),
            issuing_distribution_point: None,
            revoked_certs: vec![RevokedCertParams {
                serial_number: serial,
                revocation_time: date_time_ymd(2026, 11, 30),
                reason_code: None,
                invalidity_date: None,
            }],
            key_identifier_method: KeyIdMethod::Sha256,
        }
        .signed_by(&issuer)
        .unwrap();
        let mut collateral = collateral();
        collateral.root_ca_crl = revoked.der().to_vec();
        let verifier = dcap_qvl::verify::QuoteVerifier::new(certificate.der().to_vec());

        for error in [
            verifier
                .verify(QUOTE, &collateral, CAPTURED_AT)
                .unwrap_err(),
            anyhow::anyhow!("TCB status is invalid: Revoked"),
        ] {
            assert!(matches!(
                error.to_string().as_str(),
                "CertRevoked" | "TCB status is invalid: Revoked"
            ));
            let error_text = error.to_string();
            let result = verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline(), |url| {
                assert_eq!(url, DEFAULT_PCCS_URL);
                std::future::ready(Err(AttemptError::Verify(anyhow::anyhow!(
                    error_text.clone()
                ))))
            })
            .await;
            let check = online_quote_check(result);
            assert!(!check.passed());
            assert!(check.detail.contains(&error_text));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn remaining_deadline_preserves_pccs_error_if_intel_pcs_stalls() {
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = timeout_at(
            deadline,
            verify_with_collateral_sources(DEFAULT_PCCS_URL, deadline, |url| async move {
                if url == DEFAULT_PCCS_URL {
                    Err(AttemptError::Verify(anyhow::anyhow!("TCBInfo expired")))
                } else {
                    assert_eq!(url, INTEL_PCS_URL);
                    std::future::pending().await
                }
            }),
        )
        .await
        .unwrap()
        .unwrap_err();
        let detail = result.to_string();
        assert!(detail.contains("TCBInfo expired"), "{detail}");
        assert!(detail.contains("collateral attempt timed out"), "{detail}");
    }

    #[tokio::test]
    async fn transport_failures_and_server_errors_surface_their_cause() {
        let http =
            CollateralHttp(webpki_client(Duration::from_secs(5), Duration::from_secs(5)).unwrap());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed = format!("http://{}/", listener.local_addr().unwrap());
        drop(listener);
        let Err(error) = http.get(&closed).await else {
            panic!("a closed port answered");
        };
        // The OS's reason, which the request error's own text leaves out.
        assert!(error.to_string().contains("os error"), "{error}");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let failing = format!("http://{}/", listener.local_addr().unwrap());
        let router =
            axum::Router::new().fallback(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE });
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let Err(error) = http.get(&failing).await else {
            panic!("HTTP 503 was accepted");
        };
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
        assert_eq!(error.to_string(), format!("{failing} answered HTTP 503"));
    }
}
