//! The §9.1(1) quote steps that need this client's DCAP library.
//!
//! The evidence handling and the report-data comparison come from
//! `aci-verify`; parsing and verifying the quote to its vendor root happen
//! here.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use aci_verify::quote::quote_bytes;
pub use aci_verify::quote::QuoteStepError;
use dcap_qvl::collateral::{CollateralClient, INTEL_PCS_URL, PHALA_PCCS_URL};
use dcap_qvl::configs::DefaultConfig;
use dcap_qvl::http::{HttpClient, HttpResponse};
use dcap_qvl::intel::{extract_cert_chain, parse_pck_extension, pck_ca};
use dcap_qvl::policy::Policy;
use dcap_qvl::quote::Quote;
use dcap_qvl::verify::QuoteVerifier;
use dcap_qvl::{QuoteClaims, QuoteCollateralV3, QuotePolicy, TcbStatus};
use desktop_core::{paths, private_fs};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::aci::tls::{error_chain_message, webpki_client};

pub const DEFAULT_PCCS_URL: &str = PHALA_PCCS_URL;
const COLLATERAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const COLLATERAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
// The bundle takes several requests. Leave time for PCS within the service's
// 30-second verification deadline even if PCCS stops responding.
const PCCS_FETCH_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct VerifiedQuote {
    pub tcb_detail: String,
    pub tee_type: &'static str,
    pub collateral_source: String,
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
    quote: &Quote,
    pccs_url: &str,
    now_secs: u64,
    claimed_tee_type: &str,
) -> Result<VerifiedQuote, QuoteStepError> {
    let http = webpki_client(COLLATERAL_CONNECT_TIMEOUT, COLLATERAL_REQUEST_TIMEOUT)
        .map(CollateralHttp)
        .map_err(|reason| QuoteStepError::Collateral {
            url: pccs_url.to_string(),
            reason,
        })?;
    let cache_path = paths::app_data_dir()
        .ok()
        .and_then(|dir| collateral_cache_path(&dir, quote));
    let (claims, collateral_source) = verify_with_collateral_sources(
        raw_quote,
        pccs_url,
        now_secs,
        cache_path.as_deref(),
        |url| {
            let client = CollateralClient::<DefaultConfig, _>::new(http.clone(), url);
            async move { client.fetch(raw_quote).await }
        },
    )
    .await?;
    let tee_type = if claims.report.is_sgx() { "sgx" } else { "tdx" };
    if claimed_tee_type != tee_type {
        return Err(QuoteStepError::TeeTypeMismatch {
            reported: claimed_tee_type.to_string(),
            verified: tee_type,
        });
    }
    Ok(VerifiedQuote {
        tcb_detail: with_advisories(format!("TCB status {}", claims.tcb.status), &claims),
        tee_type,
        collateral_source,
    })
}

#[derive(Serialize, Deserialize)]
struct CachedCollateral {
    expires_at: u64,
    collateral: QuoteCollateralV3,
}

fn collateral_cache_path(dir: &Path, quote: &Quote) -> Option<PathBuf> {
    // Only quotes with an embedded chain can use a platform-wide bundle.
    // An encrypted PPID quote still needs its own PCK chain from the service.
    quote.raw_cert_chain().ok()?;
    let chain = extract_cert_chain(quote).ok()?;
    let leaf = chain.first()?;
    let fmspc = hex::encode(parse_pck_extension(leaf).ok()?.fmspc);
    let ca = pck_ca(leaf).ok()?.as_id_str();
    let tee = if quote.header.is_sgx() { "sgx" } else { "tdx" };
    Some(
        dir.join("quote-collateral")
            .join(format!("{tee}-{fmspc}-{ca}.json")),
    )
}

fn read_cached_collateral(path: &Path, now_secs: u64) -> Option<QuoteCollateralV3> {
    let entry = private_fs::read_private_text(path)
        .map_err(anyhow::Error::from)
        .and_then(|text| {
            text.map(|text| serde_json::from_str::<CachedCollateral>(&text).map_err(Into::into))
                .transpose()
        });
    match entry {
        Ok(Some(mut entry)) if now_secs < entry.expires_at => {
            // Only the quote itself may supply its PCK chain.
            entry.collateral.pck_certificate_chain = None;
            Some(entry.collateral)
        }
        Ok(_) => None,
        Err(error) => {
            tracing::debug!(%error, "Could not read cached quote collateral");
            None
        }
    }
}

fn cache_collateral(path: &Path, mut collateral: QuoteCollateralV3, expires_at: u64) {
    // Each quote supplies its own PCK chain. The bundle is shared by all
    // quotes for this TEE, FMSPC and CA.
    collateral.pck_certificate_chain = None;
    let result = serde_json::to_string(&CachedCollateral {
        expires_at,
        collateral,
    })
    .map_err(anyhow::Error::from)
    .and_then(|text| private_fs::write_private_atomic(path, &text, None).map_err(Into::into));
    if let Err(error) = result {
        tracing::debug!(%error, "Could not cache quote collateral");
    }
}

async fn verify_with_collateral_sources<'a, Fetch>(
    raw_quote: &[u8],
    pccs_url: &'a str,
    now_secs: u64,
    cache_path: Option<&Path>,
    fetch: impl Fn(&'a str) -> Fetch,
) -> Result<(QuoteClaims, String), QuoteStepError>
where
    Fetch: Future<Output = anyhow::Result<QuoteCollateralV3>>,
{
    let policy = AppraisalPolicy::new(now_secs);
    let verifier = QuoteVerifier::new_prod();

    let pccs_result = tokio::time::timeout(PCCS_FETCH_TIMEOUT, fetch(pccs_url))
        .await
        .unwrap_or_else(|error| Err(error.into()));
    let (collateral, source) = match pccs_result {
        Ok(collateral) => (collateral, pccs_url),
        Err(pccs_error) => {
            if let Some(cached) = cache_path.and_then(|path| read_cached_collateral(path, now_secs))
            {
                // Cached collateral undergoes the same verification as a fresh download.
                match verifier.verify_with_policy(raw_quote, cached, now_secs, &policy) {
                    Ok(claims) => return Ok((claims, "local cache".into())),
                    Err(error) if error.is::<RejectedTcb>() => {
                        return Err(QuoteStepError::Verification(error.to_string()));
                    }
                    Err(error) => {
                        tracing::debug!(%error, "Could not verify cached quote collateral")
                    }
                }
            }

            let collateral = if pccs_url == INTEL_PCS_URL {
                Err(pccs_error)
            } else {
                fetch(INTEL_PCS_URL).await.map_err(|intel_error| {
                    anyhow::anyhow!("{pccs_error:#}; Intel PCS ({INTEL_PCS_URL}) fallback failed: {intel_error:#}")
                })
            }
            .map_err(|error| QuoteStepError::Collateral {
                url: pccs_url.to_string(),
                reason: format!("{error:#}"),
            })?;
            (collateral, INTEL_PCS_URL)
        }
    };

    let verified = verifier.verify_with_policy(raw_quote, &collateral, now_secs, &policy);
    // Cache authenticated rejections too. This replaces any older collateral
    // so a later outage can use the newer security information.
    let expires_at = match &verified {
        Ok(claims) => Some(claims.earliest_expiration_date),
        Err(error) => error
            .downcast_ref::<RejectedTcb>()
            .map(|tcb| tcb.expires_at),
    };
    if let (Some(path), Some(expires_at)) = (cache_path, expires_at) {
        cache_collateral(path, collateral, expires_at);
    }
    verified
        .map(|claims| (claims, source.to_string()))
        .map_err(|error| QuoteStepError::Verification(error.to_string()))
}

struct AppraisalPolicy {
    now: u64,
    policy: QuotePolicy,
}

impl AppraisalPolicy {
    fn new(now: u64) -> Self {
        Self {
            now,
            policy: QuotePolicy::strict(now)
                .allow_smt(true)
                .allow_dynamic_platform(true)
                .allow_cached_keys(true)
                .allow_status(TcbStatus::SWHardeningNeeded),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{detail}")]
struct RejectedTcb {
    detail: String,
    expires_at: u64,
}

impl Policy for AppraisalPolicy {
    fn validate(&self, claims: &QuoteClaims) -> anyhow::Result<()> {
        let expires_at = claims.earliest_expiration_date;
        anyhow::ensure!(self.now < expires_at, "quote collateral expired");
        self.policy.validate(claims).map_err(|error| {
            let status = claims.tcb.status;
            let reason = if matches!(
                status,
                TcbStatus::OutOfDate | TcbStatus::OutOfDateConfigurationNeeded
            ) {
                format!("platform security patches out of date: {status}")
            } else {
                error.to_string()
            };
            RejectedTcb {
                detail: with_advisories(reason, claims),
                expires_at,
            }
            .into()
        })
    }
}

fn with_advisories(mut detail: String, claims: &QuoteClaims) -> String {
    if !claims.tcb.advisory_ids.is_empty() {
        detail.push_str(", advisories ");
        detail.push_str(&claims.tcb.advisory_ids.join(", "));
    }
    detail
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
    use dcap_qvl::PckCertFlag;

    use super::*;
    use crate::aci::verifier::appraisal::{online_quote_check, CheckId};

    // Raw quote extracted from tests/fixtures/dstack/tdx-lite-v1-attest.json.
    const QUOTE: &[u8] = include_bytes!("fixtures/tdx-lite-v1.quote");
    const CAPTURED_AT: u64 = 1_796_156_056;

    fn collateral() -> QuoteCollateralV3 {
        serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/dstack/tdx-lite-v1-attest-collateral.json"
        ))
        .unwrap()
    }

    fn cache_path(dir: &Path) -> PathBuf {
        collateral_cache_path(dir, &Quote::parse(QUOTE).unwrap()).unwrap()
    }

    #[test]
    fn up_to_date_quote_passes_with_all_three_pck_flags() {
        let claims = QuoteVerifier::new_prod()
            .verify_with_policy(
                QUOTE,
                collateral(),
                CAPTURED_AT,
                &AppraisalPolicy::new(CAPTURED_AT),
            )
            .unwrap();
        assert_eq!(claims.tcb.status, TcbStatus::UpToDate);
        assert_eq!(claims.platform.pck.smt_enabled, PckCertFlag::True);
        assert_eq!(claims.platform.pck.dynamic_platform, PckCertFlag::True);
        assert_eq!(claims.platform.pck.cached_keys, PckCertFlag::True);
    }

    #[test]
    fn software_hardening_needed_passes_with_advisories() {
        let mut claims = QuoteVerifier::new_prod()
            .verify_with_policy(
                QUOTE,
                collateral(),
                CAPTURED_AT,
                &AppraisalPolicy::new(CAPTURED_AT),
            )
            .unwrap();
        claims.tcb.status = TcbStatus::SWHardeningNeeded;
        claims.platform.tcb_level.tcb_status = TcbStatus::SWHardeningNeeded;
        claims.tcb.advisory_ids = vec!["INTEL-SA-00289".into()];
        claims.platform.tcb_level.advisory_ids = claims.tcb.advisory_ids.clone();

        AppraisalPolicy::new(CAPTURED_AT).validate(&claims).unwrap();
        let check = online_quote_check(Ok(VerifiedQuote {
            tcb_detail: with_advisories(format!("TCB status {}", claims.tcb.status), &claims),
            tee_type: "tdx",
            collateral_source: DEFAULT_PCCS_URL.into(),
        }));
        assert!(check.passed());
        assert!(check
            .detail
            .contains("SWHardeningNeeded, advisories INTEL-SA-00289"));
    }

    #[tokio::test]
    async fn out_of_date_collateral_fails_id_1_without_falling_back() {
        // Intel PCS early evaluation set for this quote's FMSPC (90C06F000000),
        // captured on December 6, 2026 at 7:49:46 a.m. PST.
        // Production collateral fetches use the standard evaluation set.
        const OUTDATED_AT: u64 = 1_796_572_186;
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            CAPTURED_AT,
            Some(&path),
            |_| async { Ok(collateral()) },
        )
        .await
        .unwrap();
        let result = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            OUTDATED_AT,
            Some(&path),
            |url| async move {
                assert_eq!(url, DEFAULT_PCCS_URL);
                Ok(
                    serde_json::from_str(include_str!("fixtures/tdx-outdated-collateral.json"))
                        .unwrap(),
                )
            },
        )
        .await;
        let Err(error) = result else {
            panic!("outdated TCB passed verification");
        };
        let check = online_quote_check(Err(error));
        assert_eq!(check.id, CheckId::Quote);
        assert!(!check.passed());
        assert!(
            check
                .detail
                .contains("platform security patches out of date: OutOfDate"),
            "{}",
            check.detail
        );
        assert!(check.detail.contains("INTEL-SA-01439"), "{}", check.detail);

        let cached_error = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            OUTDATED_AT,
            Some(&path),
            |url| async move {
                assert_eq!(url, DEFAULT_PCCS_URL);
                anyhow::bail!("PCCS unreachable");
            },
        )
        .await
        .unwrap_err();
        assert_eq!(cached_error.to_string(), check.detail);
    }

    #[tokio::test]
    async fn cache_verifies_the_quote_when_pccs_is_unreachable() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        let (_, first_source) = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            CAPTURED_AT,
            Some(&path),
            |url| async move {
                assert_eq!(url, DEFAULT_PCCS_URL);
                Ok(collateral())
            },
        )
        .await
        .unwrap();
        assert_eq!(first_source, DEFAULT_PCCS_URL);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }

        let (claims, source) = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            CAPTURED_AT,
            Some(&path),
            |url| async move {
                assert_eq!(url, DEFAULT_PCCS_URL);
                anyhow::bail!("PCCS unreachable");
            },
        )
        .await
        .unwrap();
        assert_eq!(claims.tcb.status, TcbStatus::UpToDate);
        assert_eq!(source, "local cache");
    }

    #[tokio::test(start_paused = true)]
    async fn intel_pcs_is_used_when_pccs_times_out_and_cache_is_cold() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        let (_, source) = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            CAPTURED_AT,
            Some(&path),
            |url| async move {
                if url == DEFAULT_PCCS_URL {
                    std::future::pending().await
                } else {
                    assert_eq!(url, INTEL_PCS_URL);
                    Ok(collateral())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(source, INTEL_PCS_URL);
        assert!(path.is_file());
    }

    #[tokio::test]
    async fn expired_cache_is_never_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        let (claims, _) = verify_with_collateral_sources(
            QUOTE,
            DEFAULT_PCCS_URL,
            CAPTURED_AT,
            Some(&path),
            |url| async move {
                assert_eq!(url, DEFAULT_PCCS_URL);
                Ok(collateral())
            },
        )
        .await
        .unwrap();

        let expiry = claims.earliest_expiration_date;
        // Also check that a later timestamp in local metadata cannot extend
        // the lifetime of Intel's signed collateral.
        for expires_at in [expiry, expiry + 3600] {
            cache_collateral(&path, collateral(), expires_at);
            let error = verify_with_collateral_sources(
                QUOTE,
                DEFAULT_PCCS_URL,
                expiry,
                Some(&path),
                |url| async move {
                    if url == INTEL_PCS_URL {
                        anyhow::bail!("Intel PCS unreachable");
                    }
                    anyhow::bail!("PCCS unreachable");
                },
            )
            .await
            .unwrap_err();
            assert!(
                error.to_string().contains("Intel PCS unreachable"),
                "{error}"
            );
        }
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
