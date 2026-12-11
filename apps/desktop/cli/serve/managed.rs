//! Managed mode: the per-user backend runs the verifier in process and hands
//! each verified identity to the agent-bridge Local API proxy.

use std::future::Future;
use std::sync::Arc;

use agent_bridge::proxy::{
    ForwardContext, ProxyEvent, VerifiedResponse, VerifiedService, IMAGE_EDITS_MAX_BODY_BYTES,
    MAX_BODY_BYTES,
};
use axum::body::{to_bytes, Body};
use axum::http::StatusCode;
use desktop_core::protocol::{self, ErrorCode};
use desktop_runtime::verifier_session::{
    VerifierConfig, VerifierEvent, VerifierEventSink, VerifierLauncher, VerifierTask,
};
use serde_json::Value;

use super::{initialize, proxy_request, text_response, ProxyState, Reporter, VerifierOptions};
use crate::checks::VerifierPolicy;
use crate::transcript::{Check, CheckDef, Status, Transcript, ID_1};
use crate::verify::VerifyError;

impl VerifiedService for ProxyState {
    fn call(
        self: Arc<Self>,
        request: axum::http::Request<Body>,
        context: Option<ForwardContext>,
    ) -> VerifiedResponse {
        Box::pin(async move {
            let (parts, body) = request.into_parts();
            let body_limit = if parts.uri.path() == "/v1/images/edits" {
                IMAGE_EDITS_MAX_BODY_BYTES
            } else {
                MAX_BODY_BYTES
            };
            let body = match tokio::select! {
                _ = self.shutdown.cancelled() => {
                    return text_response(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "verifier stopped before the request could be read\n",
                    );
                }
                result = to_bytes(body, body_limit) => result,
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
            let initialized = tokio::select! {
                _ = cancelled.cancelled() => return Ok::<(), String>(()),
                result = initialize(
                    VerifierOptions {
                        base_url: config.remote_url.clone(),
                        policy: VerifierPolicy::default(),
                        enforce_verified: true,
                        fixed_pins: Vec::new(),
                        required_claims: Vec::new(),
                        print_progress: false,
                    },
                    reporter,
                    worker_events.clone(),
                    cancelled.clone(),
                ) => result,
            };
            match initialized {
                Ok((state, identity, remote_url)) => {
                    worker_events(VerifierEvent::Ready {
                        identity,
                        remote_url,
                        service: state,
                    });
                    cancelled.cancelled().await;
                    Ok::<(), String>(())
                }
                Err(error) => {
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
                        VerifyError::Rejected(transcript) => (
                            protocol::Error::new(
                                ErrorCode::ServiceVerificationFailed,
                                rejection(&transcript),
                            )
                            .into(),
                            Some(transcript.to_json()),
                        ),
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
        let speech_characters = (outcome.verified == Some(true)
            && outcome.path == "/v1/audio/speech")
            .then(|| {
                outcome
                    .receipt
                    .as_deref()
                    .and_then(receipt_speech_characters)
            })
            .flatten();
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
            image_count: None,
            audio_seconds: None,
            speech_characters,
        });
    })
}

fn receipt_speech_characters(receipt: &str) -> Option<u64> {
    let value: Value = serde_json::from_str(receipt).ok()?;
    value
        .get("event_log")?
        .as_array()?
        .iter()
        .find(|event| event.get("type").and_then(Value::as_str) == Some("usage.reported"))
        .and_then(|event| event.get("usage"))
        .filter(|usage| usage.get("type").and_then(Value::as_str) == Some("characters"))
        .and_then(|usage| usage.get("characters"))
        .and_then(Value::as_u64)
        .and_then(|characters| (1..=4096).contains(&characters).then_some(characters))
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

    #[test]
    fn speech_usage_reads_only_the_signed_receipt_event_shape() {
        let receipt = r#"{"event_log":[{"type":"response.returned"},{"type":"usage.reported","usage":{"type":"characters","characters":42}}]}"#;
        assert_eq!(receipt_speech_characters(receipt), Some(42));
        assert_eq!(
            receipt_speech_characters(
                r#"{"event_log":[{"type":"usage.reported","usage":{"type":"tokens","characters":42}}]}"#
            ),
            None
        );
        assert_eq!(
            receipt_speech_characters(
                r#"{"event_log":[{"type":"usage.reported","usage":{"type":"characters","characters":4097}}]}"#
            ),
            None
        );
        assert_eq!(receipt_speech_characters("not json"), None);
    }
}
