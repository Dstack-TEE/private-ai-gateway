//! A request paid for by a relay that holds the API key (`spec/ohttp-e2ee.md`
//! §5). The OHTTP gateway attaches a [`Relay`] to the decrypted request; the
//! endpoint checks the model the relay declared and records the usage it takes
//! from the request, and metering reports the failure the relay is told about.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use axum::http::HeaderValue;
use serde_json::{json, Value};

/// A relayed request: its request id, the relay's `E2EE-Model`, the usage
/// the service takes from the request, and the failure recorded so far.
#[derive(Clone)]
pub struct Relay(Arc<RelayInner>);

struct RelayInner {
    request_id: String,
    model: HeaderValue,
    request_usage: OnceLock<Value>,
    error: Mutex<Option<Value>>,
}

impl Relay {
    pub(crate) fn new(request_id: String, model: HeaderValue) -> Self {
        Self(Arc::new(RelayInner {
            request_id,
            model,
            request_usage: OnceLock::new(),
            error: Mutex::default(),
        }))
    }

    /// The id the service logs and bills the request under.
    pub fn request_id(&self) -> &str {
        &self.0.request_id
    }

    /// Whether `model` is the decoded value the relay declared, byte for byte.
    pub(crate) fn declares_model(&self, model: &str) -> bool {
        self.0.model.as_bytes() == model.as_bytes()
    }

    /// Usage the service takes from the request rather than the response,
    /// such as speech characters (ACI §7.4 `usage.reported`).
    pub fn request_usage(&self) -> Option<Value> {
        self.0.request_usage.get().cloned()
    }

    pub(crate) fn record_request_usage(&self, usage: Value) {
        let _ = self.0.request_usage.set(usage);
    }

    /// `{type, code}` of a failure inside a successful response, once known.
    pub fn error(&self) -> Option<Value> {
        self.error_slot().clone()
    }

    /// Record the request's failure; the first one stands.
    pub(crate) fn report_error(&self, error_type: &str, code: Value) {
        self.error_slot()
            .get_or_insert_with(|| json!({ "type": error_type, "code": code }));
    }

    fn error_slot(&self) -> std::sync::MutexGuard<'_, Option<Value>> {
        self.0.error.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
