use super::*;
use agent_bridge::proxy::VerifiedService;
use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderValue, Request};
use std::sync::Arc;

pub async fn account_details(key: &str) -> Result<AccountLoginDetails, Error> {
    let account = response(client()?.get(ACCOUNT_URL).bearer_auth(key)).await?;
    redpill_details(&account).map_err(|_| {
        Error::account("Account: Could not refresh account details. Try again, or sign in again.")
    })
}

pub(super) fn amount(value: &Value, field: &str) -> Result<String, Error> {
    let text = string(value, field)?;
    if !text.parse::<f64>().is_ok_and(f64::is_finite) {
        return Err("Invalid balance response".into());
    }
    Ok(text)
}

pub(crate) async fn account_balance(
    provider: &ServiceProvider,
    secret: &str,
) -> Result<Option<AccountBalance>, Error> {
    let url = match provider {
        ServiceProvider::Phala => "https://cloud-api.phala.com/api/v1/private_ai/self",
        ServiceProvider::Redpill => "https://service.redpill.ai/api/oauth/balance",
        ServiceProvider::Custom => {
            return Err("Balance is only available for Phala and RedPill accounts".into())
        }
    };
    let (status, data) = request_json(client()?.get(url).bearer_auth(secret)).await?;
    parse_account_balance(provider, status, &data)
}

pub(super) fn parse_account_balance(
    provider: &ServiceProvider,
    status: StatusCode,
    data: &Value,
) -> Result<Option<AccountBalance>, Error> {
    if status == StatusCode::UNAUTHORIZED {
        return Ok(None);
    }
    if status == StatusCode::FORBIDDEN
        && (*provider == ServiceProvider::Phala
            || protocol_error(data) == Some("billing_permission_required"))
    {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(match provider {
            ServiceProvider::Phala => phala_error(status, data),
            _ => account_error(status, data),
        });
    }
    match provider {
        ServiceProvider::Phala => {
            let credits = data.get("credits").ok_or("Missing balance response")?;
            let workspace = data.get("workspace").ok_or("Missing workspace")?;
            let key = phala_key_billing(data);
            Ok(Some(AccountBalance {
                balance_usd: Some(amount(credits, "balance")?),
                can_top_up: true,
                organization_id: None,
                granted_usd: Some(amount(credits, "granted_balance")?),
                used_percent: key.used_percent,
                resets_at: key.resets_at,
                plan_name: key.plan_name,
                subscription_inactive: key.subscription_inactive,
                funding: key.funding,
                overflow_to_credits: key.overflow_to_credits,
                scope: AccountScope {
                    workspace_slug: string(workspace, "slug").ok(),
                    workspace: Some(string(workspace, "name")?),
                    ..AccountScope::default()
                },
            }))
        }
        _ => Ok(Some(AccountBalance {
            balance_usd: Some(amount(data, "balance_usd")?),
            can_top_up: data
                .get("can_top_up")
                .and_then(Value::as_bool)
                .ok_or("Invalid billing permissions response")?,
            organization_id: Some(string(data, "organization_id")?),
            granted_usd: None,
            used_percent: data
                .get("used_percent")
                .and_then(Value::as_u64)
                .filter(|percent| *percent <= 100)
                .map(|percent| percent as u8),
            resets_at: data
                .get("resets_at")
                .and_then(Value::as_str)
                .and_then(desktop_core::account::subscription_reset_at)
                .map(str::to_owned),
            plan_name: string(data, "plan_name").ok(),
            subscription_inactive: Some(false),
            funding: None,
            overflow_to_credits: None,
            scope: AccountScope {
                organization_id: Some(string(data, "organization_id")?),
                organization_slug: Some(string(data, "organization_slug")?),
                organization: Some(string(data, "organization_name")?),
                workspace: data
                    .get("workspace_name")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                workspace_slug: None,
                workspace_id: data.get("workspace_id").and_then(Value::as_i64),
            },
        })),
    }
}

pub(crate) async fn key_usage(
    service: Arc<dyn VerifiedService>,
    key: &str,
) -> Result<Option<AccountBalance>, Error> {
    let unavailable = |reason: &'static str| {
        tracing::debug!(reason, "Key usage unavailable");
        Error::from(reason)
    };
    timeout(Duration::from_secs(35), async {
        let mut bearer = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| unavailable("cannot build request"))?;
        bearer.set_sensitive(true);
        let request = Request::get("/v1/usage")
            .header(header::AUTHORIZATION, bearer)
            .body(Body::empty())
            .map_err(|_| unavailable("cannot build request"))?;
        let response = service.call(request, None).await;
        let status = response.status();
        if !status.is_success() {
            tracing::debug!(status = status.as_u16(), "Key usage unavailable");
            return match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                    Ok(None)
                }
                _ => Err("Key usage request failed".into()),
            };
        }
        let bytes = to_bytes(response.into_body(), 65_536)
            .await
            .map_err(|_| unavailable("cannot read response body"))?;
        let balance = serde_json::from_slice(&bytes)
            .map_err(|_| "invalid JSON")
            .and_then(|data| parse_key_usage(&data).ok_or("no usable data"))
            .inspect_err(|&reason| tracing::debug!(reason, "Key usage unavailable"))
            .ok();
        Ok(balance)
    })
    .await
    .map_err(|_| unavailable("request timed out"))?
}

/// The optional key billing fields of Phala's `GET /api/v1/private_ai/self`.
/// Older Phala servers omit them all; a missing or malformed field stays
/// unknown, so nothing is inferred from it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PhalaKeyBilling {
    pub funding: Option<AccountFunding>,
    pub overflow_to_credits: Option<bool>,
    pub used_percent: Option<u8>,
    pub resets_at: Option<String>,
    pub plan_name: Option<String>,
    pub subscription_inactive: Option<bool>,
}

pub(super) fn phala_key_billing(data: &Value) -> PhalaKeyBilling {
    let funding = match data.get("funding").and_then(Value::as_str) {
        Some("credits") => Some(AccountFunding::Credits),
        Some("subscription") => Some(AccountFunding::Subscription),
        _ => None,
    };
    // Plan details describe a subscription key only.
    if funding != Some(AccountFunding::Subscription) {
        return PhalaKeyBilling {
            funding,
            ..PhalaKeyBilling::default()
        };
    }
    let subscription_inactive = data.get("subscription_inactive").and_then(Value::as_bool);
    let inactive = subscription_inactive == Some(true);
    PhalaKeyBilling {
        funding,
        overflow_to_credits: data.get("overflow_to_credits").and_then(Value::as_bool),
        used_percent: (!inactive)
            .then(|| data.get("used_percent").and_then(Value::as_u64))
            .flatten()
            .filter(|percent| *percent <= 100)
            .map(|percent| percent as u8),
        resets_at: (!inactive)
            .then(|| data.get("resets_at").and_then(Value::as_str))
            .flatten()
            .and_then(desktop_core::account::subscription_reset_at)
            .map(str::to_owned),
        plan_name: string(data, "plan_name").ok(),
        subscription_inactive,
    }
}

pub(super) fn parse_key_usage(data: &Value) -> Option<AccountBalance> {
    let subscription_inactive = data["isValid"].as_bool() == Some(false)
        && data["status"].as_str() == Some("subscription_inactive");
    let quota = &data["quota"];
    let (balance_usd, used_percent, resets_at, plan_name) = if subscription_inactive {
        (None, None, None, None)
    } else if quota["unit"].as_str() == Some("%") {
        let used = quota["used"].as_u64().filter(|percent| *percent <= 100)?;
        let reset = data["rate_limits"][0]["reset_at"]
            .as_str()
            .and_then(desktop_core::account::subscription_reset_at)
            .map(str::to_owned);
        (None, Some(used as u8), reset, string(data, "planName").ok())
    } else if data["unit"].as_str() == Some("USD") {
        let remaining = data["remaining"].as_number()?;
        (Some(remaining.to_string()), None, None, None)
    } else {
        return None;
    };
    Some(AccountBalance {
        balance_usd,
        can_top_up: false,
        organization_id: None,
        granted_usd: None,
        scope: AccountScope::default(),
        used_percent,
        resets_at,
        plan_name,
        subscription_inactive: Some(subscription_inactive),
        funding: None,
        overflow_to_credits: None,
    })
}
