//! Typed accounting and gateway heartbeat scheduling. Only the response owner
//! holds the cancellation guard and settles the request.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_util::Stream;
use serde_json::Value;
use tokio::task::JoinHandle;
use tokio::time::{sleep, Sleep};

use super::completion::Meter;
use super::errors::Surface;
use super::request_transform::Endpoint;
use crate::aci::upstream::request_id::request_id_from_body;
use crate::aci::upstream::UpstreamError;
use crate::aggregator::service::ServiceError;
use crate::aggregator::service::{FailedAttempt, MiddlewareForwardResult};
use crate::sse::{EventStream, Record};
use crate::sse_protocol::SseProtocol;

use super::control::ControlClient;
use super::pricing;
use super::request_features::SessionKind;
use super::response_transform;
use super::types::{ErrorClass, ErrorSource, PostReport, SpendMode, TenantIdentity};
use crate::aggregator::service::StreamControl;

/// How a stream failed, for the usage report: the status to record, the class
/// of the failure, and which component broke when it was not the upstream. A
/// stream that ends any other way carries the default.
#[derive(Debug, Clone, Copy)]
pub(crate) struct StreamFailure {
    pub status: u16,
    pub class: Option<ErrorClass>,
    pub source: Option<ErrorSource>,
}

impl Default for StreamFailure {
    fn default() -> Self {
        Self {
            status: 502,
            class: None,
            source: None,
        }
    }
}

impl StreamFailure {
    /// Classify the error that ended the stream. A gateway-enforced read
    /// deadline is 504; any other upstream failure 502; an error raised by a
    /// gateway stage (receipt drafting or a transform) is
    /// still 502 but attributed to the gateway so it does not count against
    /// the serving route.
    pub(crate) fn from_error(err: &ServiceError) -> Self {
        let (status, source) = match err {
            ServiceError::Upstream(UpstreamError::Timeout(_)) => (504, None),
            ServiceError::Upstream(_) => (502, None),
            _ => (502, Some(ErrorSource::Gateway)),
        };
        Self {
            status,
            class: Some(match err {
                ServiceError::Upstream(UpstreamError::SseLineOverflow) => {
                    ErrorClass::StreamLineOverflow
                }
                ServiceError::Upstream(UpstreamError::SseTruncated) => ErrorClass::StreamTruncated,
                _ => ErrorClass::from(err),
            }),
            source,
        }
    }
}

/// Fixed fields for the post-stream usage report; `settle` fills in the rest.
pub(crate) struct StreamReport {
    pub control: ControlClient,
    pub attempt_delivery: Option<JoinHandle<()>>,
    pub request_id: String,
    pub endpoint: String,
    pub request_model: String,
    pub pricing: Option<Value>,
    pub omit_usage_cost: bool,
    /// See `Meter::chat_providers`.
    pub chat_providers: Arc<HashMap<String, String>>,
    pub spend_mode: Option<SpendMode>,
    pub tenant: TenantIdentity,
    pub virtual_key_id: Option<i64>,
    pub selected_route_id: Option<String>,
    pub attempt_index: u32,
    pub upstream_status: u16,
    /// The request id the upstream stated in its response headers. When it
    /// stated none, the first identifier a success stream carries fills in.
    pub upstream_request_id: Option<String>,
    /// Echoed on the settle report; see `PostReport::prefix_hash`.
    pub prefix_hash: Option<String>,
    pub session_kind: Option<SessionKind>,
    pub started: Instant,
    /// The relay paying for the request, told how the stream failed.
    pub relay: Option<super::Relay>,
}

impl StreamReport {
    fn settle(
        &mut self,
        status: u16,
        usage: Option<Value>,
        ttft_ms: Option<u64>,
        failure: Option<StreamFailure>,
    ) {
        let report = PostReport {
            request_id: self.request_id.clone(),
            endpoint: self.endpoint.clone(),
            status,
            terminal: true,
            duration_ms: self.started.elapsed().as_millis() as u64,
            ttft_ms,
            is_streaming: Some(true),
            attempt_index: Some(self.attempt_index),
            selected_route_id: self.selected_route_id.clone(),
            request_model: self.request_model.clone(),
            usage,
            images: None,
            audio: None,
            pricing: self.pricing.clone(),
            spend_mode: self.spend_mode,
            tenant: self.tenant,
            virtual_key_id: self.virtual_key_id,
            error_source: failure.and_then(|failure| failure.source),
            error_message: failure.and_then(|failure| failure.class),
            upstream_request_id: self.upstream_request_id.clone(),
            prefix_hash: self.prefix_hash.clone(),
            session_kind: self.session_kind,
        };
        self.control
            .spawn_posts(self.attempt_delivery.take(), std::iter::once(report));
    }
}

/// Shared observations; this handle never settles or reports on drop.
#[derive(Clone)]
pub(crate) struct AccountingHandle(Arc<Mutex<AccountingState>>);

fn filter_observed_usage(
    usage: Option<&mut Value>,
    protocol: SseProtocol,
    endpoint: Option<&str>,
) -> bool {
    if endpoint == Some(crate::aggregator::service::SYSTEMONE_PATH) {
        response_transform::filter_systemone_usage(usage)
    } else {
        response_transform::filter_usage(usage, protocol)
    }
}

struct AccountingState {
    report: StreamReport,
    destination: SseProtocol,
    pending: Option<Meter>,
    last_usage: Option<Value>,
    start_usage: Option<Value>,
    source: Option<SseProtocol>,
    ttft_ms: Option<u64>,
    settled: bool,
}

/// The response owner's sole reporting guard. It survives source EOF and all
/// transform stages; its destructor records abandonment, never receipt work.
pub(crate) struct Accounting {
    pub handle: AccountingHandle,
    pub control: StreamControl,
}
impl Accounting {
    pub fn new(report: StreamReport) -> Self {
        Self {
            handle: AccountingHandle(Arc::new(Mutex::new(AccountingState {
                destination: Endpoint::from_path(&report.endpoint).into(),
                report,
                pending: None,
                last_usage: None,
                start_usage: None,
                source: None,
                ttft_ms: None,
                settled: false,
            }))),
            control: StreamControl::default(),
        }
    }
    pub(super) fn pending(meter: Meter) -> Self {
        let accounting = Self::new(meter.stream_report(None, 0, 200));
        accounting
            .handle
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending = Some(meter);
        accounting
    }
    pub fn settle(&mut self, failure: Option<StreamFailure>) {
        let failure = self.control.report_failure(failure);
        let mut state = self.handle.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.settled {
            let status = failure.map_or(state.report.upstream_status, |failure| failure.status);
            state.emit(status, failure);
        }
    }
}
impl Drop for Accounting {
    fn drop(&mut self) {
        if let Some(failure) = self.control.aborted() {
            self.settle(Some(failure));
            return;
        }
        if let crate::aggregator::service::TerminalPublication::Published { failure } =
            self.control.published_terminal()
        {
            self.settle(failure);
            return;
        }
        let mut state = self.handle.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.settled {
            return;
        }
        if let Some(meter) = state.pending.take() {
            state.settled = true;
            drop(meter);
        } else {
            state.emit(499, None);
        }
    }
}
impl AccountingState {
    fn emit(&mut self, status: u16, failure: Option<StreamFailure>) {
        self.settled = true;
        if let Some(mut meter) = self.pending.take() {
            meter.disarm();
        }
        self.report
            .settle(status, self.last_usage.take(), self.ttft_ms, failure);
    }
    fn price(&self) -> Option<Value> {
        if self.report.omit_usage_cost {
            return None;
        }
        let prices = pricing::for_route(
            self.report.pricing.as_ref(),
            self.report.selected_route_id.as_deref(),
        )?;
        Some(pricing::cost_to_json(pricing::compute_cost(
            self.last_usage.as_ref().unwrap_or(&Value::Null),
            prices,
        )))
    }
    fn projected_usage(&self, destination: SseProtocol) -> Option<Value> {
        let usage = self.last_usage.as_ref()?;
        if self.source == Some(destination) {
            return Some(usage.clone());
        }
        let chat = if self.source == Some(SseProtocol::AnthropicMessages) {
            response_transform::chat_usage(
                Some(usage),
                response_transform::i64_field(usage, "output_tokens"),
            )
        } else {
            usage.clone()
        };
        Some(match destination {
            SseProtocol::OpenaiChat => chat,
            SseProtocol::AnthropicMessages => response_transform::messages_usage(Some(&chat)),
            SseProtocol::OpenaiResponses => response_transform::responses_usage(Some(&chat)),
        })
    }
}
impl AccountingHandle {
    pub(crate) fn first_byte(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.ttft_ms.is_none() {
            state.ttft_ms = Some(state.report.started.elapsed().as_millis() as u64);
        }
    }
    /// Observe the upstream's cumulative usage before any content transform.
    /// Position and destination protocol never select what is billed.
    pub(crate) fn observe_source(&self, record: &Record) {
        let Some(event) = record.event() else { return };
        let Some(body) = event.payload.json() else {
            return;
        };
        let Some(protocol) = event.source_protocol else {
            return;
        };
        self.observe_payload(body, protocol);
    }
    pub(crate) fn observe_payload(&self, body: &Value, protocol: SseProtocol) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.source = Some(protocol);
        if state.report.upstream_request_id.is_none()
            && (200..300).contains(&state.report.upstream_status)
        {
            state.report.upstream_request_id = request_id_from_body(body);
        }
        let Some(mut usage) = source_usage(body, protocol) else {
            return;
        };
        filter_observed_usage(Some(&mut usage), protocol, Some(&state.report.endpoint));
        response_transform::normalize_reasoning_usage_value(&mut usage);
        let state = &mut *state;
        state.last_usage = Some(cumulative_usage(
            &mut state.start_usage,
            body,
            usage,
            protocol,
        ));
    }
    /// Tell the paying relay how the stream failed, in the service's error
    /// classification: the type for its status, narrowed by its class.
    pub(crate) fn report_relay_failure(&self, failure: StreamFailure) {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(relay) = &state.report.relay {
            let surface = super::errors::surface_for_path(&state.report.endpoint);
            relay.report_error(
                super::errors::error_type(surface, failure.status),
                serde_json::json!(failure.class),
            );
        }
    }
    pub fn selected(
        &self,
        route: String,
        attempts: &[FailedAttempt],
        status: u16,
        upstream_request_id: Option<String>,
    ) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mut meter) = state.pending.take() {
            meter.failed_attempts(attempts, true);
            meter.disarm();
            state.report.attempt_delivery = meter.attempt_delivery.take();
        }
        state.report.selected_route_id = Some(route);
        state.report.attempt_index = attempts.len() as u32;
        state.report.upstream_status = status;
        state.report.upstream_request_id = upstream_request_id;
    }
    pub(super) fn forward_failure(
        &self,
        surface: Surface,
        received: &[u8],
        result: Result<MiddlewareForwardResult, ServiceError>,
    ) -> Result<u16, ServiceError> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut meter = state
            .pending
            .take()
            .ok_or(ServiceError::AdmissionInvariant(
                "early forward failure has no pending meter",
            ))?;
        state.settled = true;
        Ok(meter.account_forward_failure(surface, received, result))
    }
    pub(crate) fn omit_usage_cost(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .report
            .omit_usage_cost
    }
    /// Name the provider of the committed route in a chat payload.
    pub(crate) fn name_provider(&self, body: &mut Value) -> bool {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let report = &state.report;
        report
            .selected_route_id
            .as_ref()
            .and_then(|route| report.chat_providers.get(route))
            .is_some_and(|name| response_transform::name_provider(body, name))
    }
    /// Client usage is a projection only; it never feeds accounting.
    pub(crate) fn decorate(&self, record: &mut Record, failure: bool) -> Option<Value> {
        record.event()?;
        self.first_byte();
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let destination = state.destination;
        let mut wire_usage = None;
        record.edit_json(|body| {
            let mut changed =
                state.report.omit_usage_cost && response_transform::omit_usage_cost(body);
            let start = message_start_usage(body).is_some();
            let usage = if body.get("usage").is_some_and(|u| !u.is_null()) {
                body.get_mut("usage")
            } else if start {
                body.get_mut("message").and_then(|m| m.get_mut("usage"))
            } else {
                body.get_mut("response").and_then(|r| r.get_mut("usage"))
            };
            let Some(usage) = usage.filter(|u| !u.is_null()) else {
                return changed;
            };
            if failure && state.source != Some(destination) {
                if let Some(projected) = state.projected_usage(destination) {
                    changed |= *usage != projected;
                    *usage = projected;
                }
            }
            changed |=
                filter_observed_usage(Some(usage), destination, Some(&state.report.endpoint));
            changed |= response_transform::normalize_reasoning_usage_value(usage).unwrap_or(false);
            if start && !failure {
                return changed;
            }
            if let Some(cost) = state.price() {
                changed |= usage.get("cost") != Some(&cost);
                usage["cost"] = cost;
            }
            if failure {
                wire_usage = Some(usage.clone());
            }
            changed
        });
        wire_usage
    }
    pub(crate) fn responses_usage(&self) -> Value {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut usage = state
            .projected_usage(SseProtocol::OpenaiResponses)
            .unwrap_or_else(|| response_transform::responses_usage(None));
        if let Some(cost) = state.price() {
            usage["cost"] = cost;
        }
        usage
    }
}

/// The usage a payload of `protocol` reports. Accounting reads the source
/// payload, never a converted envelope; the OHTTP gateway reads what a relay's
/// client receives. Control classification does not change the usage schema.
pub(crate) fn source_usage(body: &Value, protocol: SseProtocol) -> Option<Value> {
    let usage = match protocol {
        SseProtocol::AnthropicMessages => message_start_usage(body).or_else(|| body.get("usage")),
        SseProtocol::OpenaiChat => body.get("usage"),
        SseProtocol::OpenaiResponses => body.get("response").unwrap_or(body).get("usage"),
    };
    usage.filter(|usage| usage.is_object()).cloned()
}

/// The usage a complete JSON body of `protocol` reports, building only the
/// members [`source_usage`] reads and skipping the rest of the body.
pub(crate) fn body_usage(body: impl std::io::Read, protocol: SseProtocol) -> Option<Value> {
    struct UsageMembers;
    impl<'de> serde::de::Visitor<'de> for UsageMembers {
        type Value = serde_json::Map<String, Value>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a JSON object")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut map: A,
        ) -> Result<Self::Value, A::Error> {
            let mut members = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if ["type", "message", "usage", "response"].contains(&key.as_str()) {
                    members.insert(key, map.next_value()?);
                } else {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
            Ok(members)
        }
    }
    let mut body = serde_json::Deserializer::from_reader(body);
    let members = serde::Deserializer::deserialize_map(&mut body, UsageMembers).ok()?;
    body.end().ok()?;
    source_usage(&Value::Object(members), protocol)
}

pub(super) fn message_start_usage(value: &Value) -> Option<&Value> {
    // Usage follows the payload schema, independently of the event's classified
    // control meaning.
    if value.get("type").and_then(Value::as_str) != Some("message_start") {
        return None;
    }
    value
        .get("message")?
        .get("usage")
        .filter(|usage| usage.is_object())
}

/// The stream's cumulative usage once `body` reports `usage`. A Messages
/// `message_delta` reports only what changed, so it completes the usage its
/// `message_start` reported, kept in `start`.
pub(crate) fn cumulative_usage(
    start: &mut Option<Value>,
    body: &Value,
    usage: Value,
    protocol: SseProtocol,
) -> Value {
    if protocol != SseProtocol::AnthropicMessages {
        return usage;
    }
    if message_start_usage(body).is_some() {
        *start = Some(usage.clone());
    } else if body.get("type").and_then(Value::as_str) == Some("message_delta") {
        if let Some(start) = start {
            return complete_usage(start.clone(), &usage);
        }
    }
    usage
}

fn complete_usage(mut start: Value, delta: &Value) -> Value {
    if let (Some(merged), Some(delta)) = (start.as_object_mut(), delta.as_object()) {
        for (key, value) in delta {
            let keeps_start = match (merged.get(key).and_then(Value::as_f64), value.as_f64()) {
                (Some(started), Some(latest)) => started > latest,
                _ => value.is_null(),
            };
            if !keeps_start {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    start
}

/// Wraps a stream with an idle keep-alive heartbeat: a `: PROCESSING` SSE comment
/// is emitted when no bytes have flowed for `interval`. `None` disables it.
pub(crate) struct KeepAliveStream {
    inner: EventStream,
    interval: Option<Duration>,
    sleep: Option<Pin<Box<Sleep>>>,
    done: bool,
}

impl KeepAliveStream {
    pub fn new(inner: EventStream, interval: Option<Duration>) -> Self {
        let sleep = interval.map(|d| Box::pin(sleep(d)));
        Self {
            inner,
            interval,
            sleep,
            done: false,
        }
    }

    fn arm(&mut self) {
        if let (Some(interval), Some(sleep)) = (self.interval, self.sleep.as_mut()) {
            sleep.as_mut().reset(tokio::time::Instant::now() + interval);
        }
    }
}

impl Stream for KeepAliveStream {
    type Item = Result<Record, ServiceError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        match this.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(item)) => {
                if item
                    .as_ref()
                    .is_ok_and(|record| matches!(record, Record::NonSse(_) | Record::BeginNonSse))
                {
                    this.interval = None;
                    this.sleep = None;
                }
                this.arm();
                Poll::Ready(Some(item))
            }
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
            Poll::Pending => {
                if let Some(sleep) = this.sleep.as_mut() {
                    if sleep.as_mut().poll(cx).is_ready() {
                        this.arm();
                        return Poll::Ready(Some(Ok(Record::Heartbeat)));
                    }
                }
                Poll::Pending
            }
        }
    }
}
