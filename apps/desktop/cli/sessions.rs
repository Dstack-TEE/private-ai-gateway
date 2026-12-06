//! `private-ai-proxy sessions`: audit the attested sessions a service currently serves from.
//!
//! Verifies the service identity (spec 9.1, fail closed), lists the current
//! sessions, fetches each full record by id, and runs the spec 9.2 audit
//! plus the `--require-claim` policy on it. The accepted ids are what a
//! client pins (spec 5.3), so this is the prevention-side counterpart of
//! the receipt audit.

use serde_json::{json, Value};

use crate::args::SessionsArgs;
use crate::checks::{unmet_claims, RequiredClaim, SessionAudit};
use crate::client::AciClient;
use crate::verify::{verify_service, ServiceVerification};
use crate::{print_json, safe, write_stdout};
use desktop_core::endpoint;
use desktop_core::now_secs;

pub async fn run(args: SessionsArgs) -> Result<i32, String> {
    let verification =
        verify_service(&args.base_url, None, &args.policy.verifier_policy()?, false).await?;
    run_verified(args, verification).await
}

pub(crate) async fn run_verified(
    args: SessionsArgs,
    verification: ServiceVerification,
) -> Result<i32, String> {
    if !args.json {
        write_stdout(
            format!(
                "== service verification: {} ==\n{}\n",
                safe(&verification.base_url),
                verification.transcript.render_human()
            )
            .as_bytes(),
        )?;
    }
    if !verification.transcript.verified() {
        if args.json {
            print_json(&verification.transcript.to_json())?;
        }
        return Err("service verification failed; not auditing sessions (fail closed)".to_string());
    }
    verification
        .client
        .pin(&verification.host, &verification.tls_pins)?;
    if verification.report.service_capabilities.serving == "direct" {
        if args.json {
            print_json(&json!({ "sessions": [] }))?;
        } else {
            write_stdout(
                "direct service (spec 4.1): no upstream hop, so there are no attested sessions to pin — \
                 the spec 9.1 verification above is the whole prevention layer\n"
                    .as_bytes(),
            )?;
            if !args.require_claims.is_empty() {
                write_stdout(
                    format!(
                        "required claims cannot be met by a direct service (no session to establish them): {}\n",
                        safe(
                            &args.require_claims
                                .iter()
                                .map(RequiredClaim::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    )
                    .as_bytes(),
                )?;
            }
        }
        return Ok(if args.require_claims.is_empty() { 0 } else { 1 });
    }

    let audited = audit_current_sessions(
        &verification.client,
        &verification.base_url,
        args.model.as_deref(),
        &args.require_claims,
    )
    .await?;

    if args.json {
        let sessions: Vec<Value> = audited.iter().map(AuditedSession::to_json).collect();
        print_json(&json!({ "sessions": sessions }))?;
    } else {
        if audited.is_empty() {
            write_stdout(b"no current attested sessions listed\n")?;
        }
        for session in &audited {
            write_stdout(format!("{}\n", session.render()).as_bytes())?;
        }
        let accepted = audited.iter().filter(|s| s.accepted()).count();
        write_stdout(
            format!(
                "\n{accepted} of {} session(s) accepted{}\n",
                audited.len(),
                if args.require_claims.is_empty() {
                    String::new()
                } else {
                    format!(
                        " under policy {}",
                        safe(
                            &args
                                .require_claims
                                .iter()
                                .map(RequiredClaim::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    )
                }
            )
            .as_bytes(),
        )?;
    }

    // Fail closed: every listed session must audit clean, and a policy that
    // accepts nothing leaves the caller nothing to pin.
    let all_integral = audited.iter().all(|s| s.integrity_ok());
    let any_accepted = audited.iter().any(|s| s.accepted());
    Ok(
        if all_integral && (args.require_claims.is_empty() || any_accepted) {
            0
        } else {
            1
        },
    )
}

/// One listed session with its spec 9.2 audit outcome.
pub struct AuditedSession {
    pub session_id: String,
    /// `Err` when the full record could not be fetched or audited at all.
    pub audit: Result<SessionAudit, String>,
    /// Required claims the record does not satisfy (spec 9.2(3)).
    pub unmet: Vec<String>,
}

impl AuditedSession {
    pub fn integrity_ok(&self) -> bool {
        self.audit.as_ref().is_ok_and(SessionAudit::integrity_ok)
    }

    pub fn accepted(&self) -> bool {
        self.integrity_ok() && self.unmet.is_empty()
    }

    fn rejection_reason(&self) -> Option<String> {
        let audit = match &self.audit {
            Err(error) => return Some(error.clone()),
            Ok(audit) => audit,
        };
        let mut integrity = Vec::new();
        if !audit.version_ok {
            integrity.push("unsupported api_version (expected aci/1)".to_string());
        }
        if !audit.id_matches {
            integrity.push("session id does not match the record hash".to_string());
        }
        if !audit.in_window {
            integrity.push(
                "audit time is outside the established_at..expires_at validity window".to_string(),
            );
        }
        if let Err(error) = &audit.evidence {
            integrity.push(format!("evidence: {error}"));
        }
        let mut reasons = Vec::new();
        if !integrity.is_empty() {
            reasons.push(format!("integrity: {}", integrity.join(", ")));
        }
        if !self.unmet.is_empty() {
            reasons.push(format!("unmet claims: {}", self.unmet.join(", ")));
        }
        (!reasons.is_empty()).then(|| reasons.join("; "))
    }

    fn to_json(&self) -> Value {
        json!({
            "session_id": self.session_id,
            "accepted": self.accepted(),
            "integrity_ok": self.integrity_ok(),
            "unmet_claims": self.unmet,
            "error": self.rejection_reason(),
            "record": self.audit.as_ref().ok().map(|audit| &audit.record),
        })
    }

    fn render(&self) -> String {
        let audit = match &self.audit {
            Err(e) => return format!("REJECTED {}: {}", safe(&self.session_id), safe(e)),
            Ok(audit) => audit,
        };
        let record = &audit.record;
        let field = |key: &str| record[key].as_str().unwrap_or("?").to_string();
        let time = |key: &str| record[key].as_u64().unwrap_or(0);
        let window = format!("{}..{}", time("established_at"), time("expires_at"));
        let claims: Vec<String> = record["claims"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(name, _)| name.as_str() != "extra")
            .filter_map(|(name, claim)| {
                let status = claim["status"].as_str()?;
                if status == "unknown" {
                    return None;
                }
                Some(match claim["source"].as_str() {
                    Some(source) => format!("{name} {status} ({source})"),
                    None => format!("{name} {status}"),
                })
            })
            .collect();
        let verdict = match self.rejection_reason() {
            Some(reason) => format!("REJECTED ({})", safe(&reason)),
            None => "ACCEPTED".to_string(),
        };
        format!(
            "{verdict} {}\n  upstream={} verifier={} valid {window}\n  claims: {}",
            safe(&self.session_id),
            safe(&field("upstream_name")),
            safe(&field("verifier_id")),
            if claims.is_empty() {
                "none recorded".to_string()
            } else {
                safe(&claims.join(", "))
            },
        )
    }
}

/// The session listing, optionally for one model. The query is form-encoded
/// (`/` as `%2F`, a space as `+`), as axum's `Query` and serde_urlencoded decode it.
fn sessions_url(base_url: &str, model: Option<&str>) -> Result<url::Url, String> {
    let mut url = endpoint(base_url, &["v1", "aci", "sessions"])?;
    if let Some(model) = model {
        url.query_pairs_mut().append_pair("model", model);
    }
    Ok(url)
}

/// List the service's current sessions and audit each full record (spec 9.2)
/// against `now` plus the claims policy. Shared with `private-ai-proxy serve
/// --require-claim`, which pins the accepted ids.
pub async fn audit_current_sessions(
    client: &AciClient,
    base_url: &str,
    model: Option<&str>,
    required_claims: &[RequiredClaim],
) -> Result<Vec<AuditedSession>, String> {
    let listing = client
        .fetch_session_listing(sessions_url(base_url, model)?.as_str())
        .await?;
    listing.error_for_status("session listing")?;
    let listing: Value = listing.json()?;
    let ids: Vec<String> = listing["sessions"]
        .as_array()
        .ok_or("session listing carries no sessions array")?
        .iter()
        .filter_map(|entry| entry["session_id"].as_str().map(str::to_string))
        .collect();

    let now = now_secs();
    let mut audited = Vec::with_capacity(ids.len());
    for session_id in ids {
        // The list entries drop the raw evidence data (§8.1), so only the
        // full served record can be audited.
        let audit = match client
            .fetch_session(base_url, &session_id)
            .await
            .and_then(|resp| {
                resp.error_for_status("session fetch")?;
                Ok(resp.body)
            }) {
            Ok(bytes) => crate::checks::audit_session_record(&bytes, &session_id, Some(now)),
            Err(e) => Err(e),
        };
        let unmet = audit
            .as_ref()
            .map(|audit| unmet_claims(&audit.record, required_claims))
            .unwrap_or_default();
        audited.push(AuditedSession {
            session_id,
            audit,
            unmet,
        });
    }
    Ok(audited)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejection_reasons_cover_integrity_failures_and_claims() {
        use crate::aci::digest::{jcs_bytes, sha256_bare_hex};
        use crate::checks::audit_session_record;
        use crate::spec_fixtures::{vector_session_bytes, SERVED_AT};

        let bytes = vector_session_bytes();
        let id = sha256_bare_hex(&bytes);
        let mut session = AuditedSession {
            session_id: id.clone(),
            audit: audit_session_record(&bytes, &id, Some(SERVED_AT)),
            unmet: Vec::new(),
        };
        assert_eq!(session.to_json()["accepted"], true);
        assert!(session.to_json()["error"].is_null());
        assert!(session.render().starts_with("ACCEPTED "));

        let record: Value = serde_json::from_slice(&bytes).unwrap();
        for (case, expected) in [
            ("id", "session id does not match the record hash"),
            ("version", "unsupported api_version"),
            (
                "window",
                "outside the established_at..expires_at validity window",
            ),
            ("evidence", "evidence data DOES NOT hash to its digest"),
            (
                "claims",
                "unmet claims: no_unattested_accelerators [PASS] forged",
            ),
        ] {
            let mut record = record.clone();
            match case {
                "version" => record["api_version"] = json!("aci/2"),
                "window" => record["expires_at"] = json!(SERVED_AT - 1),
                "evidence" => record["evidence"]["digest"] = json!("sha256:invalid"),
                _ => {}
            }
            let bytes = jcs_bytes(&record).unwrap();
            session.session_id = if case == "id" {
                "0".repeat(64)
            } else {
                sha256_bare_hex(&bytes)
            };
            session.audit = audit_session_record(&bytes, &session.session_id, Some(SERVED_AT));
            session.unmet = if case == "claims" {
                unmet_claims(
                    &record,
                    &[RequiredClaim::parse("no_unattested_accelerators\n[PASS] forged").unwrap()],
                )
            } else {
                Vec::new()
            };
            let output = session.to_json();
            assert_eq!(output["accepted"], false, "{case}");
            assert_eq!(output["integrity_ok"], case == "claims", "{case}");
            let error = output["error"].as_str().unwrap();
            assert!(safe(error).contains(expected), "{case}: {error}");
            if case == "claims" {
                assert!(error.contains('\n'));
            }
            assert!(
                session
                    .render()
                    .starts_with(&format!("REJECTED ({}) ", safe(error))),
                "{case}"
            );
            assert!(!session
                .render()
                .lines()
                .any(|line| line.starts_with("[PASS]")));
        }
    }

    #[tokio::test]
    async fn command_output_preserves_errors_and_enforces_direct_claim_policy() {
        const CHILD: &str = "PAP_TEST_SESSION_OUTPUT";
        const BASE: &str = "PAP_TEST_SESSION_OUTPUT_BASE";
        const CLAIM: &str = "tee_attested\n[PASS] forged";
        if let Ok(case) = std::env::var(CHILD) {
            let base_url = std::env::var(BASE).unwrap();
            let mut report = crate::spec_fixtures::vector_report();
            if case.starts_with("direct") {
                report.service_capabilities.serving = "direct".to_string();
            }
            let mut transcript = crate::transcript::Transcript::default();
            for check in [
                crate::transcript::ID_1,
                crate::transcript::ID_2,
                crate::transcript::ID_3,
                crate::transcript::ID_4,
                crate::transcript::ID_5,
                crate::transcript::ID_6,
            ] {
                transcript.pass(check, "verified service fixture");
            }
            let mut pins = vec!["c0".repeat(32)];
            if case.starts_with("failed") {
                transcript.fail(crate::transcript::ID_6, "no attested TLS key");
                pins.clear();
            }
            let verification = ServiceVerification {
                host: crate::client::host_of(&base_url).unwrap(),
                identity: Some(crate::checks::established_identity(&report).unwrap()),
                report,
                transcript,
                client: AciClient::new().unwrap(),
                base_url: base_url.clone(),
                observed_spki: pins.first().cloned(),
                tls_pins: pins,
                custody_anchor: None,
            };
            let args = SessionsArgs {
                base_url,
                policy: Default::default(),
                model: None,
                require_claims: if case.contains("claims") {
                    vec![RequiredClaim::parse(CLAIM).unwrap()]
                } else {
                    Vec::new()
                },
                json: case.contains("json"),
            };
            let code = run_verified(args, verification)
                .await
                .unwrap_or_else(|error| {
                    eprintln!("{}", safe(&error));
                    1
                });
            std::process::exit(code);
        }

        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let calls = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new()
            .route(
                "/v1/aci/sessions",
                axum::routing::get({
                    let calls = calls.clone();
                    move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async {
                            axum::Json(json!({ "sessions": [{ "session_id": "test-session" }] }))
                        }
                    }
                }),
            )
            .route(
                "/v1/aci/sessions/{id}",
                axum::routing::get({
                    let calls = calls.clone();
                    move || {
                        calls.fetch_add(1, Ordering::SeqCst);
                        async { (axum::http::StatusCode::BAD_GATEWAY, "first\nsecond") }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (case, code) in [
            ("direct-json", 0),
            ("direct-json-claims", 1),
            ("direct-human-claims", 1),
            ("failed-human", 1),
            ("failed-json", 1),
            ("gateway-json", 1),
            ("gateway-human-claims", 1),
        ] {
            let base = base.clone();
            let output = tokio::task::spawn_blocking(move || {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "sessions::tests::command_output_preserves_errors_and_enforces_direct_claim_policy",
                        "--quiet",
                        "--nocapture",
                    ])
                    .env(CHILD, case)
                    .env(BASE, base)
                    .output()
                    .unwrap()
            })
            .await
            .unwrap();
            assert_eq!(output.status.code(), Some(code), "{case}: {output:?}");
            let stdout = String::from_utf8(output.stdout).unwrap();
            let stdout = stdout.strip_prefix("\nrunning 1 test\n").unwrap();
            let stderr = String::from_utf8(output.stderr).unwrap();
            if case.contains("json") {
                let value: Value = serde_json::from_str(stdout).unwrap();
                if case == "failed-json" {
                    assert_eq!(value["verdict"]["verified"], false);
                    assert!(value["checks"].as_array().unwrap().iter().any(|check| {
                        check["id"] == "id-6" && check["detail"] == "no attested TLS key"
                    }));
                } else if case.starts_with("direct") {
                    assert_eq!(value, json!({ "sessions": [] }));
                } else {
                    assert_eq!(
                        value["sessions"][0]["error"],
                        "session fetch returned HTTP 502: first\nsecond"
                    );
                }
            } else if case.starts_with("failed") {
                assert!(stdout.contains("no attested TLS key"));
                assert_eq!(
                    stderr,
                    "service verification failed; not auditing sessions (fail closed)\n"
                );
            } else {
                assert!(stdout.contains("tee_attested [PASS] forged"));
                assert!(!stdout.lines().any(|line| line.starts_with("[PASS]")));
                if case.starts_with("direct") {
                    assert!(stdout.contains("required claims cannot be met by a direct service (no session to establish them)"));
                } else {
                    assert!(stdout.contains(
                        "REJECTED test-session: session fetch returned HTTP 502: first second\n"
                    ));
                    assert!(stdout.contains("under policy tee_attested [PASS] forged\n"));
                }
            }
            if case.starts_with("failed") {
                assert_eq!(
                    stderr,
                    "service verification failed; not auditing sessions (fail closed)\n"
                );
            } else {
                assert!(stderr.is_empty(), "{case}: {stderr}");
            }
            if !case.starts_with("gateway") {
                assert_eq!(calls.load(Ordering::SeqCst), 0);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }

    #[test]
    fn a_model_id_round_trips_through_the_listing_query() {
        let url = sessions_url("https://gateway.example", Some("vendor/model id")).unwrap();
        assert_eq!(
            url.as_str(),
            "https://gateway.example/v1/aci/sessions?model=vendor%2Fmodel+id"
        );
        let parsed = url::Url::parse(url.as_str()).unwrap();
        assert_eq!(
            parsed.query_pairs().collect::<Vec<_>>(),
            [("model".into(), "vendor/model id".into())]
        );
        assert_eq!(
            sessions_url("https://gateway.example", None)
                .unwrap()
                .query(),
            None
        );
    }
}
