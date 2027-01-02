//! Control-plane HTTP client.
//!
//! Reaches the control plane at `control_url` with an optional bearer token. The
//! pre-request consult gates authorization and fails closed: any failure blocks
//! the request rather than letting it through unauthorized. The post-request
//! report is best-effort: it never fails the already-served response.
//! Connections are kept alive and reused (default pooling); every request here
//! that does not record a sealed request as seen retries once on a
//! connection-level failure, so a keep-alive connection the control plane
//! closed does not surface as a spurious denial or a dropped usage report.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::config::MiddlewareConfig;
use super::request_features::RequestFeatures;
use super::types::{PostReport, PreConsult, TenantIdentity};

const DEFAULT_CONTROL_TIMEOUT_MS: u64 = 60_000;
const DEFAULT_CONTROL_POST_TIMEOUT_MS: u64 = 10_000;

/// SHA-256 hex of the bearer key — only the hash crosses to the control plane.
pub fn hash_api_key(api_key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(api_key.as_bytes());
    hex::encode(hasher.finalize())
}

/// A failed control-plane request (transport error, timeout, or read failure).
#[derive(Debug)]
pub struct ControlError(String);

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ControlError {}

/// A sealed OHTTP request to record as seen in the record all replicas share.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenRequest {
    /// Lowercase hex of the request's replay id.
    pub id: String,
    /// Unix seconds after which the request's `Date` refuses it anyway.
    pub expires_at: u64,
}

/// The control plane had already seen the consult's sealed request.
#[derive(Debug)]
pub struct AlreadySeen;

/// A relayed control-plane GET response used by catalog and usage routes.
pub struct CatalogResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub cache_control: Option<Vec<u8>>,
}

#[derive(Clone)]
pub struct ControlClient {
    client: reqwest::Client,
    base_url: String,
    token: Option<String>,
    pre_timeout: Duration,
    post_timeout: Duration,
    // Shutdown waits for the last consult or report to drop its receiver.
    pub(super) pending: watch::Sender<()>,
}

impl ControlClient {
    pub fn new(config: &MiddlewareConfig) -> Result<Self, String> {
        let control_url = config.control_url.trim();
        if control_url.is_empty() {
            return Err("middleware.control_url must not be empty".to_string());
        }
        // Keep control-plane connections alive (reqwest's default pooling) so the
        // hot consult path avoids a fresh TCP + TLS handshake per request. A
        // pooled connection the control plane closed can surface as a broken
        // send; the idempotent consult/catalog requests retry once on a fresh
        // connection (see `send_idempotent`) rather than failing the request.
        let client = reqwest::Client::builder()
            .build()
            .map_err(|err| format!("failed to build control HTTP client: {err}"))?;
        Ok(Self {
            client,
            pending: watch::channel(()).0,
            base_url: control_url.trim_end_matches('/').to_string(),
            token: config
                .control_token
                .as_ref()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
            pre_timeout: Duration::from_millis(
                config
                    .control_timeout_ms
                    .unwrap_or(DEFAULT_CONTROL_TIMEOUT_MS),
            ),
            post_timeout: Duration::from_millis(
                config
                    .control_post_timeout_ms
                    .unwrap_or(DEFAULT_CONTROL_POST_TIMEOUT_MS),
            ),
        })
    }

    pub(super) async fn drain(&self) {
        // Allow one retry each for the consult and its terminal report.
        let budget = (self.pre_timeout + self.post_timeout) * 2;
        if tokio::time::timeout(budget, self.pending.closed())
            .await
            .is_err()
        {
            tracing::warn!("timed out draining control requests");
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }

    fn authorize(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.token {
            Some(token) => builder.header("authorization", format!("Bearer {token}")),
            None => builder,
        }
    }

    /// Send an idempotent request, rebuilding it per attempt. Retries once on a
    /// connection-level failure: a keep-alive connection the control plane
    /// closed surfaces as a broken send that a fresh connection succeeds on. It
    /// does not retry a timeout (the control plane is genuinely slow; a retry
    /// would only double the wait) or a connect failure (the control plane is
    /// unreachable; a retry cannot help).
    ///
    /// Catalog GETs are read-only. Consults and reports carry a stable
    /// requestId so the control plane can recognize a resend. Sealed
    /// consults record a replay ID and must bypass this retry.
    async fn send_idempotent(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
    ) -> reqwest::Result<reqwest::Response> {
        match build().send().await {
            Ok(response) => Ok(response),
            Err(err) if !err.is_timeout() && !err.is_connect() => {
                tracing::debug!(
                    error = %err,
                    "control request failed on a pooled connection; retrying once"
                );
                build().send().await
            }
            Err(err) => Err(err),
        }
    }

    /// Pre-request consult:
    /// `{ requestId, endpoint, apiKeyHash?, model?, provider?, seenRequest? }` -> decision.
    /// Fails closed — any non-200, invalid JSON, timeout, or transport error
    /// returns a 503 denial. With a seen request, `409` means it was already
    /// seen, and the consult is sent once: a resend would find it seen.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn consult_pre(
        &self,
        request_id: &str,
        model: Option<&str>,
        endpoint: &str,
        api_key_hash: Option<&str>,
        provider: Option<&Value>,
        tee_only: bool,
        request: Option<&RequestFeatures>,
        seen_request: Option<&SeenRequest>,
    ) -> Result<PreConsult, AlreadySeen> {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Body<'a> {
            request_id: &'a str,
            endpoint: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            api_key_hash: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            model: Option<&'a str>,
            // Forwarded verbatim so the control plane validates it (a malformed
            // block must not silently drop the caller's routing restrictions).
            #[serde(skip_serializing_if = "Option::is_none")]
            provider: Option<&'a Value>,
            // TEE-only host: the control plane 404s a non-TEE model. Only sent
            // when set so the metadata-minimal payload is unchanged off these hosts.
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            tee: bool,
            // Content-derived request features (numbers, enums, a one-way
            // hash — see request_features.rs). Absent when extraction is off
            // or the endpoint's shape is unknown; the control plane treats
            // absent as "route featureless", so the field is omitted rather
            // than sent null.
            #[serde(skip_serializing_if = "Option::is_none")]
            request: Option<&'a RequestFeatures>,
            #[serde(skip_serializing_if = "Option::is_none")]
            seen_request: Option<&'a SeenRequest>,
        }

        let body = Body {
            request_id,
            endpoint,
            api_key_hash,
            model,
            provider,
            tee: tee_only,
            request,
            seen_request,
        };
        let build = || {
            self.authorize(self.client.post(self.url("/consult/pre")))
                .timeout(self.pre_timeout)
                .json(&body)
        };

        let sent = match seen_request {
            Some(_) => build().send().await,
            None => self.send_idempotent(build).await,
        };
        Ok(match sent {
            Ok(response) => {
                let status = response.status().as_u16();
                if status == 409 && seen_request.is_some() {
                    return Err(AlreadySeen);
                }
                let text = response.text().await.unwrap_or_default();
                if status != 200 {
                    tracing::error!(
                        status,
                        body_len = text.len(),
                        "consult_pre returned non-200"
                    );
                    return Ok(fail_closed());
                }
                match serde_json::from_str::<PreConsult>(&text) {
                    Ok(consult) => consult,
                    Err(err) => {
                        tracing::error!(
                            category = ?err.classify(),
                            line = err.line(),
                            column = err.column(),
                            body_len = text.len(),
                            "consult_pre returned invalid JSON"
                        );
                        fail_closed()
                    }
                }
            }
            Err(err) => {
                tracing::error!(error = %err, "consult_pre request failed");
                fail_closed()
            }
        })
    }

    /// Record a sealed request as seen in the record all replicas share: `200`
    /// means it is new (`true`), `409` means it was already seen (`false`).
    /// Anything else is an error. Sent once, never retried: a resend would
    /// find the id already seen.
    pub async fn record_seen_request(&self, request: &SeenRequest) -> Result<bool, ControlError> {
        let response = self
            .authorize(self.client.post(self.url("/seen-requests")))
            .timeout(self.pre_timeout)
            .json(request)
            .send()
            .await
            .map_err(|err| ControlError(err.to_string()))?;
        match response.status().as_u16() {
            200 => Ok(true),
            409 => Ok(false),
            status => Err(ControlError(format!("seen-requests returned {status}"))),
        }
    }

    /// Post-request usage report. Best-effort: a control-plane hiccup must never
    /// fail the already-served response. Retried once on a broken pooled
    /// connection, like the consult — otherwise a keep-alive connection the peer
    /// has closed silently drops the report. A broken send cannot tell us whether
    /// the report was already processed, so the replay relies on the contract's
    /// idempotent-ingest requirement: the report carries a `request_id` for
    /// exactly that purpose.
    pub async fn consult_post(&self, report: &PostReport) {
        let build = || {
            self.authorize(self.client.post(self.url("/consult/post")))
                .timeout(self.post_timeout)
                .json(report)
        };
        if let Err(err) = self.send_idempotent(build).await {
            tracing::error!(error = %err, "consult_post request failed");
        }
    }

    /// Deliver reports in request order without waiting in the response path.
    /// Stream settlement can follow a batch already started at route selection.
    pub(super) fn spawn_posts(
        &self,
        preceding: Option<JoinHandle<()>>,
        reports: impl Iterator<Item = PostReport> + Send + 'static,
    ) -> Option<JoinHandle<()>> {
        let handle = tokio::runtime::Handle::try_current().ok()?;
        let control = self.clone();
        let pending = self.pending.subscribe();
        Some(handle.spawn(async move {
            let _pending = pending;
            if let Some(preceding) = preceding {
                // The terminal is still needed if an earlier delivery task failed.
                let _ = preceding.await;
            }
            for report in reports {
                control.consult_post(&report).await;
            }
        }))
    }

    /// Fetch a model catalog from the control plane and relay it verbatim.
    /// Bounded by the consult timeout so a hung control plane cannot stall a
    /// catalog request.
    ///
    /// `api_key_hash` is the hash of the caller's key when the request carried
    /// one, sent as `x-api-key-hash`: the same hash a consult carries, and the
    /// only thing about the caller that leaves the gateway.
    pub async fn catalog_get(
        &self,
        path: &str,
        api_key_hash: Option<&str>,
    ) -> Result<CatalogResponse, ControlError> {
        let build = || {
            let request = self
                .authorize(self.client.get(self.url(path)))
                .timeout(self.pre_timeout);
            match api_key_hash {
                Some(hash) => request.header("x-api-key-hash", hash),
                None => request,
            }
        };
        let response = self
            .send_idempotent(build)
            .await
            .map_err(|err| ControlError(err.to_string()))?;
        let status = response.status().as_u16();
        let cache_control = response
            .headers()
            .get(reqwest::header::CACHE_CONTROL)
            .map(|value| value.as_bytes().to_vec());
        let body = response
            .bytes()
            .await
            .map_err(|err| ControlError(err.to_string()))?;
        Ok(CatalogResponse {
            status,
            body: body.to_vec(),
            cache_control,
        })
    }
}

fn fail_closed() -> PreConsult {
    PreConsult {
        allow: false,
        status: Some(503),
        message: Some("control plane unavailable".to_string()),
        pricing: None,
        omit_usage_cost: false,
        candidates: None,
        tenant: TenantIdentity::default(),
        virtual_key_id: None,
        spend_mode: None,
        user_tier: None,
        rate_limit: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(url: &str) -> MiddlewareConfig {
        MiddlewareConfig {
            control_url: url.to_string(),
            control_token: None,
            control_timeout_ms: Some(200),
            control_post_timeout_ms: Some(200),
            sse_keepalive_ms: None,
            send_request_features: None,
            provider_names: Default::default(),
        }
    }

    #[test]
    fn hash_api_key_matches_known_vector() {
        // SHA-256 of the empty string.
        assert_eq!(
            hash_api_key(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn new_strips_trailing_slash() {
        let client = ControlClient::new(&config("http://control.example/")).unwrap();
        assert_eq!(
            client.url("/consult/pre"),
            "http://control.example/consult/pre"
        );
    }

    #[tokio::test]
    async fn consult_pre_fails_closed_on_transport_error() {
        // Port 1 is unroutable in practice; the request fails fast within the
        // configured timeout and must deny.
        let client = ControlClient::new(&config("http://127.0.0.1:1")).unwrap();
        let consult = client
            .consult_pre(
                "req-test",
                Some("m"),
                "/v1/chat/completions",
                None,
                None,
                false,
                None,
                None,
            )
            .await
            .unwrap();
        assert!(!consult.allow);
        assert_eq!(consult.status, Some(503));
        assert_eq!(
            consult.message.as_deref(),
            Some("control plane unavailable")
        );
    }
}
