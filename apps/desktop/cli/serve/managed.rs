//! Managed mode: the per-user backend runs the verifier in process and hands
//! each verified identity to the agent-bridge Local API proxy.

use std::future::Future;
use std::sync::Arc;

use agent_bridge::proxy::{
    ForwardContext, ProxyEvent, VerifiedResponse, VerifiedService, MAX_BODY_BYTES,
};
use axum::body::{to_bytes, Body};
use axum::http::StatusCode;
use desktop_core::protocol::{self, ErrorCode};
use desktop_runtime::verifier_session::{
    VerifierConfig, VerifierEvent, VerifierEventSink, VerifierLauncher, VerifierTask,
};

use super::{initialize, proxy_request, text_response, ProxyState, Reporter, VerifierOptions};
use desktop_core::gateway_identity::{PinStore, PinnedIdentity};
use desktop_runtime::verifier_session::IdentityEvent;

use crate::aci::verifier::{CustodyAnchor, CustodyPolicy};
use crate::checks::VerifierPolicy;
use crate::transcript::{Check, CheckDef, Status, Transcript, ID_1, ID_5};
use crate::verify::{verify_service, VerifyError};

impl VerifiedService for ProxyState {
    fn call(
        self: Arc<Self>,
        request: axum::http::Request<Body>,
        context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let body = match tokio::select! {
                _ = self.shutdown.cancelled() => {
                    return text_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "verifier stopped before the request could be read\n",
                    );
                }
                result = to_bytes(body, MAX_BODY_BYTES) => result,
            } {
                Ok(body) => body,
                Err(_) => {
                    return text_response(
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "request body exceeds the verifier limit\n",
                    )
                }
            };
            proxy_request(self, parts.method, parts.uri, parts.headers, body, context).await
        })
    }

    fn verify_again(
        self: Arc<Self>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), String>> + Send>> {
        Box::pin(async move {
            // One verification at a time, as for a rotation.
            let serialized = self.reverify.lock().await;
            let verified = self.reverify().await;
            drop(serialized);
            // A service that no longer verifies is closed and retried like
            // one a request found so.
            if let Err(reason) = &verified {
                if !self.shutdown.is_cancelled() {
                    (self.event_sink)(VerifierEvent::Blocked {
                        code: None,
                        reason: reason.clone(),
                    });
                }
            }
            verified
        })
    }
}

pub struct InProcessVerifierLauncher {
    runtime: tokio::runtime::Handle,
}

impl InProcessVerifierLauncher {
    pub fn new(runtime: tokio::runtime::Handle) -> Self {
        Self { runtime }
    }

    pub(super) fn spawn_task<F, Fut>(
        &self,
        events: VerifierEventSink,
        worker: F,
    ) -> Box<dyn VerifierTask>
    where
        F: FnOnce(tokio_util::sync::CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), String>> + Send + 'static,
    {
        let cancellation = tokio_util::sync::CancellationToken::new();
        let worker = self.runtime.spawn(worker(cancellation.clone()));
        self.runtime.spawn(async move {
            let error = match worker.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(error),
                Err(error) if error.is_cancelled() => None,
                Err(error) => Some(format!("Verifier task failed: {error}")),
            };
            events(VerifierEvent::Terminated { error });
        });
        Box::new(InProcessVerifierTask { cancellation })
    }
}

struct InProcessVerifierTask {
    cancellation: tokio_util::sync::CancellationToken,
}

impl VerifierTask for InProcessVerifierTask {
    fn stop(&mut self) -> Result<(), String> {
        self.cancellation.cancel();
        Ok(())
    }
}

impl Drop for InProcessVerifierTask {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

impl VerifierLauncher for InProcessVerifierLauncher {
    fn spawn(
        &self,
        config: VerifierConfig,
        events: VerifierEventSink,
        requests: tokio::sync::mpsc::Sender<ProxyEvent>,
    ) -> Result<Box<dyn VerifierTask>, String> {
        let worker_events = events.clone();
        let task = self.spawn_task(events, move |cancelled| async move {
            let reporter = managed_reporter(requests);
            let remote_url = config.remote_url.clone();
            let verified = tokio::select! {
                _ = cancelled.cancelled() => return Ok::<(), String>(()),
                result = verify_gateway(config, reporter, worker_events.clone(), cancelled.clone()) => result,
            };
            match verified {
                Ok((state, identity, remote_url)) => {
                    worker_events(VerifierEvent::Ready {
                        identity,
                        remote_url,
                        service: state,
                    });
                    cancelled.cancelled().await;
                    Ok::<(), String>(())
                }
                Err((error, pinned)) => {
                    let detail = error.to_string();
                    let (error, verification) = match error {
                        VerifyError::Service(error) => (
                            protocol::Error::new(
                                ErrorCode::ServiceConnectionFailed,
                                error.to_string(),
                            )
                            .into(),
                            None,
                        ),
                        VerifyError::Rejected(transcript) => {
                            let error = match pinned.filter(|_| custody_failed(&transcript)) {
                                Some(pinned) => protocol::Error::new(
                                    ErrorCode::GatewayIdentityChanged,
                                    identity_changed(&remote_url, &pinned, &transcript),
                                ),
                                None => protocol::Error::new(
                                    ErrorCode::ServiceVerificationFailed,
                                    rejection(&transcript),
                                ),
                            };
                            (error.into(), Some(transcript.to_json()))
                        }
                        VerifyError::Failed(detail) => (detail.into(), None),
                    };
                    worker_events(VerifierEvent::Fatal {
                        error,
                        verification,
                    });
                    Err(detail)
                }
            }
        });
        Ok(task)
    }
}

type Verified = (Arc<ProxyState>, IdentityEvent, String);

/// Verifies the service as the gateway its profile trusts: the identity built
/// in or configured for it, or else the one pinned on first use. Every later
/// re-verification holds it to the same identity. A failure carries the pinned
/// identity, when there was one, to tell a changed gateway apart.
async fn verify_gateway(
    config: VerifierConfig,
    reporter: Reporter,
    events: VerifierEventSink,
    cancelled: tokio_util::sync::CancellationToken,
) -> Result<Verified, (VerifyError, Option<PinnedIdentity>)> {
    let (anchors, pinned) = match config.anchors {
        Some(anchors) => (anchors, None),
        None => {
            let pinned = pin_on_first_use(&config.remote_url)
                .await
                .map_err(|error| (error, None))?;
            (pinned.anchors(), Some(pinned))
        }
    };
    let custody = CustodyPolicy::new(anchors.accepted_subjects, anchors.accepted_kms_roots)
        .map_err(|error| {
            let detail = format!("the profile's gateway identity is invalid: {error}");
            (VerifyError::Failed(detail), pinned.clone())
        })?;
    initialize(
        VerifierOptions {
            base_url: config.remote_url,
            policy: VerifierPolicy {
                accepted_composes: Vec::new(),
                custody: Some(custody),
            },
            enforce_verified: true,
            fixed_pins: Vec::new(),
            required_claims: Vec::new(),
            print_progress: false,
        },
        reporter,
        events,
        cancelled,
    )
    .await
    .map_err(|error| (error, pinned))
}

/// The identity pinned for a gateway without anchors: the stored one, or the
/// app-id and KMS root a first full verification proves, as SSH records an
/// unknown host's key in `known_hosts`. Nothing is pinned from a service that
/// does not verify.
async fn pin_on_first_use(remote_url: &str) -> Result<PinnedIdentity, VerifyError> {
    let store = PinStore::open()?;
    if let Some(pinned) = store.get(remote_url)? {
        return Ok(pinned);
    }
    let verification = verify_service(remote_url, None, &VerifierPolicy::default(), false).await?;
    let pinned = first_use_identity(verification.transcript, verification.custody_anchor)?;
    store.pin(remote_url, pinned.clone())?;
    tracing::info!(
        "Pinned the gateway identity of {remote_url} on first use: {} under KMS root {}",
        pinned.subject,
        pinned.kms_root
    );
    Ok(pinned)
}

/// The identity to pin from a first verification: only a VERIFIED service
/// whose custody chain names its app-id and KMS root.
fn first_use_identity(
    mut transcript: Transcript,
    anchor: Option<CustodyAnchor>,
) -> Result<PinnedIdentity, VerifyError> {
    if !transcript.verified() {
        return Err(VerifyError::Rejected(transcript));
    }
    let Some(anchor) = anchor else {
        if let Some(custody) = transcript
            .checks
            .iter_mut()
            .find(|check| check.def.id == ID_5.id)
        {
            custody.status = Status::Fail;
            custody.skip_reason = None;
            custody.detail = "the service proves no dstack KMS key custody chain, so its gateway identity cannot be pinned".into();
        }
        return Err(VerifyError::Rejected(transcript));
    };
    Ok(PinnedIdentity {
        subject: anchor.subject(),
        kms_root: anchor.kms_root_public_key,
        pinned_at: desktop_core::now_secs(),
    })
}

fn custody_failed(transcript: &Transcript) -> bool {
    transcript
        .checks
        .iter()
        .any(|check| check.def.id == ID_5.id && check.status == Status::Fail)
}

/// A pinned gateway that no longer proves its identity: what was pinned, what
/// the service presented, and the explicit way to accept it.
fn identity_changed(remote_url: &str, pinned: &PinnedIdentity, transcript: &Transcript) -> String {
    let presented = transcript
        .checks
        .iter()
        .find(|check| check.def.id == ID_5.id)
        .map_or("", |check| check.detail.as_str());
    format!(
        "Gateway identity changed: {remote_url} no longer proves the identity pinned when it was first verified ({}, KMS root {}): {presented}. Protection stays off. If you expected this, for example after the gateway was redeployed, trust the new identity from Privacy verification or with `pap profiles trust-identity <profile>`.",
        pinned.subject, pinned.kms_root
    )
}

/// Why the service failed verification, for the user and the service log:
/// each failed check as `pap verify` prints it, then what to do. Protection
/// stays off either way.
fn rejection(transcript: &Transcript) -> String {
    // What blocks the verdict: a failure, or a hardware root that did not
    // pass (PARTIAL).
    let blocking: Vec<&Check> = transcript
        .checks
        .iter()
        .filter(|check| {
            check.status == Status::Fail
                || (check.def.id == ID_1.id && check.status != Status::Pass)
        })
        .collect();
    let checks = blocking
        .iter()
        .map(|check| {
            let CheckDef { id, section, title } = check.def;
            format!("{id} {title} [{section}] — {}", check.detail)
        })
        .collect::<Vec<_>>()
        .join("; ");
    let verdict = transcript.verdict_line();
    let reason = if checks.is_empty() {
        format!("the service report was incomplete ({verdict})")
    } else if transcript.count(Status::Fail) == 0 {
        format!("{verdict}; {checks}")
    } else {
        checks
    };
    let hint = blocking
        .iter()
        .find_map(|check| match check.def.id {
            "id-6" => Some("The service's TLS certificate is not in its attested keyset. The operator must restart or fix the gateway; protection stays off."),
            "id-3" => Some("The service's attested keys have expired. The operator must renew them; protection stays off."),
            "id-5" => Some("The service is not the gateway this profile trusts: its dstack app-id or KMS root does not match. If the provider moved to a new gateway, update the app; protection stays off."),
            _ => None,
        })
        .unwrap_or("Protection stays off until the service passes verification.");
    format!("Service verification failed: {reason}. {hint}")
}

pub(super) fn managed_reporter(events: tokio::sync::mpsc::Sender<ProxyEvent>) -> Reporter {
    // Receipt verdicts are correctness-sensitive. Serialize them through a
    // lossless handoff and await the runtime's bounded queue off the response
    // hot path. The agent-bridge proxy's own usage-progress emitter remains
    // intentionally lossy when its bounded queue is saturated.
    let (verdicts, mut pending) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = pending.recv().await {
            if events.send(event).await.is_err() {
                break;
            }
        }
    });
    Arc::new(move |outcome| {
        let Some(context) = outcome.context else {
            return;
        };
        let _ = verdicts.send(ProxyEvent {
            generation: context.generation,
            request_id: context.request_id,
            session_id: context.session_id,
            agent: Some(context.agent),
            method: outcome.method.as_str().to_string(),
            path: outcome.path,
            model: context.model,
            status: outcome.status,
            streamed: outcome.streamed,
            receipt_id: outcome.receipt_id,
            receipt: outcome.receipt,
            verified: outcome.verified,
            detail: outcome.detail,
            at: context.at,
            local_policy_applied: Some(outcome.local_policy_applied),
            rewritten: outcome.rewritten,
            left_device: true,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_usd: None,
        });
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{ID_2, ID_5, ID_6};

    /// A verdict without a failed check still says what was not verified.
    #[test]
    fn a_rejection_without_a_failed_check_names_the_verdict() {
        assert_eq!(
            rejection(&Transcript::default()),
            "Service verification failed: the service report was incomplete (NOT VERIFIED (0 pass, 0 failed)). Protection stays off until the service passes verification."
        );
        let mut partial = Transcript::default();
        partial.skip(
            ID_1,
            "quote collateral unavailable",
            "quote collateral offline",
        );
        partial.pass(ID_2, "ok");
        assert_eq!(
            rejection(&partial),
            "Service verification failed: PARTIAL — hardware root not verified (1 pass, 1 skipped: quote collateral offline); id-1 hardware quote verifies to TEE vendor root and binds report_data (dstack tdx policy) [9.1(1)] — quote collateral unavailable. Protection stays off until the service passes verification."
        );
    }

    fn verified_without_custody() -> Transcript {
        let mut transcript = Transcript::default();
        transcript.pass(ID_1, "ok");
        transcript.pass(ID_2, "ok");
        transcript.skip(ID_5, "no custody policy", "no custody policy");
        transcript
    }

    fn anchor() -> CustodyAnchor {
        CustodyAnchor {
            app_id: vec![0xab; 20],
            kms_root_public_key:
                "02a335aea3df11d46ae0a373d3f26fbd1d208572ecc87e630e618dac693b7af721".into(),
        }
    }

    #[test]
    fn first_use_pins_only_a_verified_gateway_that_proves_its_identity() {
        let pinned = first_use_identity(verified_without_custody(), Some(anchor())).unwrap();
        assert_eq!(pinned.subject, format!("app-id:0x{}", "ab".repeat(20)));
        assert_eq!(pinned.kms_root, anchor().kms_root_public_key);

        // No custody chain: nothing to pin, and the custody check says why.
        let Err(VerifyError::Rejected(transcript)) =
            first_use_identity(verified_without_custody(), None)
        else {
            panic!("a gateway without a custody chain must not be pinned");
        };
        assert!(custody_failed(&transcript));
        assert!(!transcript.verified());

        let mut failed = verified_without_custody();
        failed.fail(ID_6, "observed SPKI is not attested");
        assert!(matches!(
            first_use_identity(failed, Some(anchor())),
            Err(VerifyError::Rejected(_))
        ));
    }

    #[test]
    fn a_pinned_gateway_proving_another_identity_is_reported_as_changed() {
        let pinned = first_use_identity(verified_without_custody(), Some(anchor())).unwrap();
        let mut transcript = Transcript::default();
        transcript.pass(ID_1, "ok");
        transcript.fail(
            ID_5,
            "measured app-id 0xcd is not accepted by the custody policy",
        );
        assert!(custody_failed(&transcript));
        let message = identity_changed("https://gw.example", &pinned, &transcript);
        assert!(
            message.starts_with("Gateway identity changed: https://gw.example"),
            "{message}"
        );
        assert!(message.contains(&pinned.subject), "{message}");
        assert!(message.contains("measured app-id 0xcd"), "{message}");
        assert!(message.contains("pap profiles trust-identity"), "{message}");
        assert!(!custody_failed(&verified_without_custody()));
    }

    #[test]
    fn a_rejection_names_the_failed_check_and_what_to_do() {
        let mut transcript = Transcript::default();
        transcript.pass(ID_2, "ok");
        transcript.skip(ID_5, "no custody policy", "no custody policy");
        transcript.fail(
            ID_6,
            "observed SPKI sha256:ab for https://tee.example is NOT an attested entry clients pin",
        );
        assert_eq!(
            rejection(&transcript),
            "Service verification failed: id-6 the channel actually used is bound to the attested keyset (TLS SPKI or E2EE key) [9.1(6)] — observed SPKI sha256:ab for https://tee.example is NOT an attested entry clients pin. The service's TLS certificate is not in its attested keyset. The operator must restart or fix the gateway; protection stays off."
        );
    }
}
