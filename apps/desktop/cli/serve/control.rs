//! The standalone `serve` control endpoint: list recorded exchanges and
//! re-verify one on demand.

use std::sync::{Arc, PoisonError};

use axum::body::Body;
use axum::extract::Path;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::{Json, Router};
use serde_json::{json, Value};

use super::audit::verify_exchange;
use super::report::rewrite_noted;
use super::{bearer_token, internal_error, ProxyState, ResponseDelivery};

pub(super) fn build_control_router(state: Arc<ProxyState>) -> Router {
    Router::new()
        .route("/receipts", axum::routing::get(control_list))
        .route("/receipts/{id}/verify", axum::routing::post(control_verify))
        .with_state(state)
}

/// GET /receipts on the standalone control endpoint: newest first.
async fn control_list(
    axum::extract::State(state): axum::extract::State<Arc<ProxyState>>,
) -> Json<Value> {
    let recorded = state
        .recorded
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Json(Value::Array(
        recorded
            .iter()
            .rev()
            .map(|exchange| {
                json!({
                    "receipt_id": exchange.receipt_id,
                    "path": exchange.path,
                    "status": exchange.status,
                    "streamed": exchange.streamed,
                    "truncated": matches!(&exchange.delivery, ResponseDelivery::Failed(_)),
                    "cancelled": exchange.delivery.interruption().is_some(),
                    "at": exchange.at,
                    "verified": exchange.verified,
                })
            })
            .collect(),
    ))
}

/// Re-run receipt verification against the stored digests. Authorization is
/// forwarded only to the out-of-band receipt fetch when the upstream needs it.
async fn control_verify(
    axum::extract::State(state): axum::extract::State<Arc<ProxyState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let exchange = {
        let recorded = state
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        recorded
            .iter()
            .rev()
            .find(|exchange| exchange.receipt_id == id)
            .cloned()
    };
    let Some(exchange) = exchange else {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({ "error": format!("no recorded exchange cites receipt {id}") }),
        );
    };
    let bearer = bearer_token(&headers);
    let trusted = state.snapshot();
    match verify_exchange(&state, &trusted, &exchange, bearer.as_deref()).await {
        Ok((transcript, detail, receipt)) => {
            exchange.report_audit(
                &state,
                Some(transcript.verified()),
                detail,
                Some(rewrite_noted(&transcript)),
                receipt,
            );
            let mut body = transcript.to_json();
            body["receipt_id"] = json!(id);
            json_response(StatusCode::OK, body)
        }
        Err(error) => {
            let detail = format!("receipt {id}: {error}");
            exchange.report_audit(&state, None, detail.clone(), None, None);
            json_response(StatusCode::BAD_GATEWAY, json!({ "error": detail }))
        }
    }
}

pub(super) fn json_response(status: StatusCode, body: Value) -> Response {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap_or_else(|_| internal_error())
}
