//! A request paid for by a relay that holds the API key (`spec/ohttp-e2ee.md`
//! §5). The OHTTP gateway attaches a [`Relay`] to the decrypted request; the
//! endpoint checks the model the relay declared, and metering reports the
//! usage and failure the relay is told about.

use std::sync::{Arc, Mutex, PoisonError};

use axum::http::HeaderValue;
use serde_json::{json, Value};

/// A relayed request: its request id, the relay's `E2EE-Model`, and what the
/// service has recorded for it so far.
#[derive(Clone)]
pub struct Relay(Arc<RelayInner>);

struct RelayInner {
    request_id: String,
    model: HeaderValue,
    report: Mutex<Report>,
}

#[derive(Default)]
struct Report {
    usage: Option<Value>,
    error: Option<Value>,
}

impl Relay {
    pub(crate) fn new(request_id: String, model: HeaderValue) -> Self {
        Self(Arc::new(RelayInner {
            request_id,
            model,
            report: Mutex::default(),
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

    /// The latest cumulative usage, in the endpoint's own `usage` format.
    pub fn usage(&self) -> Option<Value> {
        self.report().usage.clone()
    }

    /// `{type, code}` of a failure inside a successful response, once known.
    pub fn error(&self) -> Option<Value> {
        self.report().error.clone()
    }

    pub(crate) fn report_usage(&self, usage: Value) {
        self.report().usage = Some(usage);
    }

    /// Record the request's failure; the first one stands.
    pub(crate) fn report_error(&self, error_type: &str, code: Value) {
        self.report()
            .error
            .get_or_insert_with(|| json!({ "type": error_type, "code": code }));
    }

    fn report(&self) -> std::sync::MutexGuard<'_, Report> {
        self.0.report.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
