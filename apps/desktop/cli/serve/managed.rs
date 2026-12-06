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

use super::{
    initialize_verified, proxy_request, text_response, ProxyState, Reporter, VerifierOptions,
};
use desktop_core::gateway_identity::{GatewayIdentity, GatewayIdentityChange, PinStore};
use desktop_runtime::verifier_session::IdentityEvent;

use crate::aci::verifier::{CustodyAnchor, CustodyPolicy};
use crate::checks::VerifierPolicy;
use crate::transcript::{Check, CheckDef, Status, Transcript, ID_1, ID_5};
use crate::verify::{verify_service, ServiceVerification, VerifyError};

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
            let base_url = config.remote_url.clone();
            let verify = move |policy: VerifierPolicy| {
                let base_url = base_url.clone();
                async move { verify_service(&base_url, None, &policy, false).await }
            };
            let pins = PinStore::open()?;
            let verified = tokio::select! {
                _ = cancelled.cancelled() => return Ok::<(), String>(()),
                result = verify_gateway(config, &pins, verify, reporter, worker_events.clone(), cancelled.clone()) => result,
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
                Err((error, identity_change)) => {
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
                            let error = match &identity_change {
                                Some(change) => protocol::Error::new(
                                    ErrorCode::GatewayIdentityChanged,
                                    identity_changed(change),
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
                        identity_change: identity_change.map(|change| *change),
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
/// in or configured for it, or else the one pinned for its URL. An unpinned
/// gateway that verifies when protection starts is pinned to the identity it
/// reports, as SSH records an unknown host's key in `known_hosts`; one that
/// reports none is verified without (id-5 is skipped). Every re-verification uses the same policy. A
/// failure carries the changed identity of a pinned gateway.
async fn verify_gateway<V, F>(
    config: VerifierConfig,
    pins: &PinStore,
    verify: V,
    reporter: Reporter,
    events: VerifierEventSink,
    cancelled: tokio_util::sync::CancellationToken,
) -> Result<Verified, (VerifyError, Option<Box<GatewayIdentityChange>>)>
where
    V: Fn(VerifierPolicy) -> F,
    F: Future<Output = Result<ServiceVerification, VerifyError>>,
{
    let plain = |error: VerifyError| (error, None);
    let remote_url = config.remote_url;
    let mut pinned = None;
    let mut unpinnable = None;
    if config.anchors.is_none() {
        pinned = pins.get(&remote_url).map_err(|error| plain(error.into()))?;
        if pinned.is_none() {
            let verification = verify(VerifierPolicy::default()).await.map_err(plain)?;
            let verified = verification.transcript.verified();
            match verification
                .custody_anchor
                .as_ref()
                .filter(|_| verified && config.pin_on_first_use)
            {
                Some(anchor) => {
                    let identity = identity(anchor);
                    pins.pin(&remote_url, identity.clone())
                        .map_err(|error| plain(error.into()))?;
                    tracing::info!(
                        "Pinned the gateway identity of {remote_url}: {}, KMS root {}",
                        identity.subject,
                        identity.kms_root
                    );
                    pinned = Some(identity);
                }
                None => unpinnable = Some(verification),
            }
        }
    }
    let custody = config
        .anchors
        .or_else(|| pinned.as_ref().map(GatewayIdentity::anchors))
        .map(|anchors| CustodyPolicy::new(anchors.accepted_subjects, anchors.accepted_kms_roots))
        .transpose()
        .map_err(|error| {
            let detail = format!("the profile's gateway identity is invalid: {error}");
            plain(VerifyError::Failed(detail))
        })?;
    let policy = VerifierPolicy {
        accepted_composes: Vec::new(),
        custody,
    };
    let verification = match unpinnable {
        Some(verification) => verification,
        None => verify(policy.clone()).await.map_err(plain)?,
    };
    // Only a service that passes every other check reports an identity to trust.
    let change = pinned
        .zip(verification.custody_anchor.as_ref().map(identity))
        .filter(|(pinned, presented)| {
            pinned != presented && only_custody_failed(&verification.transcript)
        })
        .map(|(pinned, presented)| {
            Box::new(GatewayIdentityChange {
                remote_url: remote_url.clone(),
                pinned,
                presented,
            })
        });
    initialize_verified(
        verification,
        VerifierOptions {
            base_url: remote_url,
            policy,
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
    .map_err(|error| (error, change))
}

fn identity(anchor: &CustodyAnchor) -> GatewayIdentity {
    GatewayIdentity {
        subject: anchor.subject(),
        kms_root: anchor.kms_root_public_key.clone(),
    }
}

fn only_custody_failed(transcript: &Transcript) -> bool {
    let passed = |id| {
        transcript
            .checks
            .iter()
            .any(|check| check.def.id == id && check.status == Status::Pass)
    };
    passed(ID_1.id)
        && transcript
            .checks
            .iter()
            .all(|check| (check.status == Status::Fail) == (check.def.id == ID_5.id))
}

fn identity_changed(change: &GatewayIdentityChange) -> String {
    let GatewayIdentityChange {
        remote_url,
        pinned,
        presented,
    } = change;
    format!(
        "Gateway identity changed: {remote_url} now presents {}, KMS root {}; pinned is {}, KMS root {}. Protection stays off. If you expected this change, review and trust the new identity: start protection with this profile, then open Privacy verification or run `pap profiles trust-identity`.",
        presented.subject, presented.kms_root, pinned.subject, pinned.kms_root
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
            "id-5" => Some("The service does not report the dstack app-id and KMS root this profile trusts. For a RedPill or Phala profile, check for an app update. Protection stays off."),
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
            response_interruption: outcome.response_interruption,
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
    use crate::transcript::{ID_2, ID_6};
    use desktop_core::gateway_identity::GatewayAnchors;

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

    fn anchor(byte: u8) -> CustodyAnchor {
        CustodyAnchor {
            app_id: vec![byte; 20],
            kms_root_public_key:
                "02a335aea3df11d46ae0a373d3f26fbd1d208572ecc87e630e618dac693b7af721".into(),
        }
    }

    fn policy(anchors: GatewayAnchors) -> CustodyPolicy {
        CustodyPolicy::new(anchors.accepted_subjects, anchors.accepted_kms_roots).unwrap()
    }

    type Attempt = Result<Arc<ProxyState>, (VerifyError, Option<Box<GatewayIdentityChange>>)>;

    /// Verifies a gateway that presents `presented`, passing every check but
    /// custody, which follows the policy as the appraisal does.
    async fn attempt(
        pins: &PinStore,
        anchors: Option<GatewayAnchors>,
        presented: Option<CustodyAnchor>,
        channel_bound: bool,
    ) -> Attempt {
        attempt_as(pins, anchors, presented, channel_bound, true).await
    }

    async fn attempt_as(
        pins: &PinStore,
        anchors: Option<GatewayAnchors>,
        presented: Option<CustodyAnchor>,
        channel_bound: bool,
        pin_on_first_use: bool,
    ) -> Attempt {
        const URL: &str = "https://gw.example";
        let verify = |required: VerifierPolicy| {
            let custody_anchor = presented.clone();
            async move {
                let mut transcript = Transcript::default();
                transcript.pass(ID_1, "ok");
                match required.custody {
                    None => transcript.skip(ID_5, "no policy", "no policy"),
                    Some(required)
                        if custody_anchor.as_ref().is_some_and(|anchor| {
                            policy(identity(anchor).anchors()) == required
                        }) =>
                    {
                        transcript.pass(ID_5, "ok")
                    }
                    Some(_) => transcript.fail(ID_5, "not accepted"),
                }
                if !channel_bound {
                    transcript.fail(ID_6, "not bound");
                }
                let report = crate::spec_fixtures::vector_report();
                Ok(ServiceVerification {
                    transcript,
                    identity: Some(crate::checks::established_identity(&report).unwrap()),
                    report,
                    client: crate::client::AciClient::new().unwrap(),
                    base_url: URL.into(),
                    host: "gw.example".into(),
                    observed_spki: None,
                    tls_pins: vec!["c0".repeat(32)],
                    custody_anchor,
                })
            }
        };
        verify_gateway(
            VerifierConfig {
                remote_url: URL.into(),
                anchors,
                pin_on_first_use,
            },
            pins,
            verify,
            Arc::new(|_| {}),
            Arc::new(|_| {}),
            Default::default(),
        )
        .await
        .map(|(state, _, _)| state)
    }

    fn change(attempt: Attempt) -> Option<GatewayIdentityChange> {
        match attempt {
            Err((VerifyError::Rejected(_), change)) => change.map(|change| *change),
            Err((error, _)) => panic!("{error}"),
            Ok(_) => panic!("the gateway must be blocked"),
        }
    }

    #[tokio::test]
    async fn a_custom_gateway_without_a_custody_chain_works_unpinned_unless_one_is_required() {
        let directory = tempfile::tempdir().unwrap();
        let pins = PinStore::at(directory.path());
        for _ in 0..2 {
            let state = attempt(&pins, None, None, true).await.ok().unwrap();
            assert_eq!(state.policy.custody, None);
            assert_eq!(pins.get("https://gw.example").unwrap(), None);
        }
        // Built-in or configured anchors, then a pin: a missing chain blocks.
        let required = identity(&anchor(0xaa)).anchors();
        assert_eq!(
            change(attempt(&pins, Some(required), None, true).await),
            None
        );
        assert_eq!(pins.get("https://gw.example").unwrap(), None);
        let state = attempt(&pins, None, Some(anchor(0xaa)), true)
            .await
            .ok()
            .unwrap();
        assert_eq!(
            state.policy.custody,
            Some(policy(identity(&anchor(0xaa)).anchors()))
        );
        assert_eq!(change(attempt(&pins, None, None, true).await), None);
        assert_eq!(
            pins.get("https://gw.example").unwrap(),
            Some(identity(&anchor(0xaa)))
        );
    }

    #[tokio::test]
    async fn a_pinned_gateway_accepts_only_the_identity_the_user_trusted() {
        let directory = tempfile::tempdir().unwrap();
        let pins = PinStore::at(directory.path());
        // Nothing is pinned from a service that does not verify.
        assert_eq!(
            change(attempt(&pins, None, Some(anchor(0xaa)), false).await),
            None
        );
        assert_eq!(pins.get("https://gw.example").unwrap(), None);

        // Nor while verifying a configuration that may not be saved.
        let candidate = attempt_as(&pins, None, Some(anchor(0xaa)), true, false).await;
        assert!(candidate.is_ok());
        assert_eq!(pins.get("https://gw.example").unwrap(), None);

        assert!(attempt(&pins, None, Some(anchor(0xaa)), true).await.is_ok());
        // An existing pin still holds there.
        let candidate = attempt_as(&pins, None, Some(anchor(0xbb)), true, false).await;
        assert!(change(candidate).is_some());
        let seen = change(attempt(&pins, None, Some(anchor(0xbb)), true).await).unwrap();
        assert_eq!(seen.pinned, identity(&anchor(0xaa)));
        assert_eq!(seen.presented, identity(&anchor(0xbb)));
        let message = identity_changed(&seen);
        assert!(message.contains(&seen.presented.subject), "{message}");
        // One that fails another check reports nothing to trust.
        assert_eq!(
            change(attempt(&pins, None, Some(anchor(0xbb)), false).await),
            None
        );

        pins.pin(&seen.remote_url, seen.presented).unwrap();
        let third = change(attempt(&pins, None, Some(anchor(0xcc)), true).await).unwrap();
        assert_eq!(third.pinned, identity(&anchor(0xbb)));
        assert!(attempt(&pins, None, Some(anchor(0xbb)), true).await.is_ok());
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
