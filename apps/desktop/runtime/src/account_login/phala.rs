use super::billing::phala_key_billing;
use super::*;

/// Cloud holds a poll for up to 25 seconds, then may connect the workspace (10),
/// check its plan (30) and create the key (10), which it returns only once.
const TOKEN_TIMEOUT: Duration = Duration::from_secs(120);

/// Cloud asks RedPill about the key (up to 10 seconds) and its plan (up to 30)
/// before it answers `/private_ai/self`.
const KEY_SELF_TIMEOUT: Duration = Duration::from_secs(45);

/// Signs in until the authorization expires after `expires` seconds.
pub(super) async fn phala(
    client: Client,
    device: String,
    interval: u64,
    expires: u64,
    base: &str,
) -> Result<Credential, Error> {
    timeout(
        Duration::from_secs(expires),
        phala_at(client, device, interval, base),
    )
    .await
    .map_err(|_| expired())?
}

/// Polls Phala's device authorization (RFC 8628). Its endpoints take JSON and
/// nest errors under `detail`, as Phala's own CLI expects, rather than the
/// form bodies and top-level errors of RFC 8628 §3.4-3.5 that the `oauth2`
/// crate speaks, so the polling is written out here. Phala's CLI polls the
/// same way (`extractRfc8628Error`,
/// https://github.com/Phala-Network/phala-cloud/blob/main/cli/src/commands/login/error-handling.ts).
pub(super) async fn phala_at(
    client: Client,
    device: String,
    mut interval: u64,
    base: &str,
) -> Result<Credential, Error> {
    loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let (status, data) = request_json(client.post(desktop_core::endpoint(base, &["api", "v1", "auth", "device", "token"])?)
            .timeout(TOKEN_TIMEOUT)
            .json(&json!({"device_code":device,"client_id":"private-ai-proxy","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}))).await?;
        if !status.is_success() {
            match protocol_error(&data) {
                Some("authorization_pending") => continue,
                // RFC 8628 §3.5: 5 more seconds for this and every later request.
                // Phala answers `temporarily_unavailable` when it could not confirm
                // the key: the approval stands and the same device code must be
                // retried, which first disables a key the last attempt left behind.
                Some("slow_down" | "temporarily_unavailable") => {
                    interval += 5;
                    continue;
                }
                _ => return Err(phala_error(status, &data)),
            }
        }
        let key = desktop_core::config::validate_api_key(&string(&data, "access_token")?)?;
        let metadata = key_self(&client, &key, interval, base).await?;
        let workspace = metadata
            .get("workspace")
            .ok_or(Error::account("Account: Missing workspace identity"))?;
        let account = string(
            metadata
                .get("user")
                .ok_or(Error::account("Account: Missing account identity"))?,
            "username",
        )?;
        // Phala's approval page chose the billing method; the key carries it.
        let billing = phala_key_billing(&metadata);
        let auth = ProfileAuth::OAuth {
            account_id: account.clone(),
            account_name: Some(account),
            images: None,
            funding: billing.funding,
            overflow_to_credits: billing.overflow_to_credits,
            scope: Some(Box::new(AccountScope {
                workspace: Some(string(workspace, "name")?),
                // Cloud may have none; only the billing link needs it.
                workspace_slug: string(workspace, "slug").ok(),
                ..AccountScope::default()
            })),
        };
        return Ok(Credential { key, auth });
    }
}

/// Reads what the issued key is for. The approval is spent once Cloud returns
/// the key, so a transient failure repeats only this read, never the sign-in.
pub(super) async fn key_self(
    client: &Client,
    key: &str,
    interval: u64,
    base: &str,
) -> Result<Value, Error> {
    let url = desktop_core::endpoint(base, &["api", "v1", "private_ai", "self"])?;
    loop {
        let request = client
            .get(url.clone())
            .timeout(KEY_SELF_TIMEOUT)
            .bearer_auth(key);
        match request_bytes(request).await {
            Ok((status, Ok(bytes))) if status.is_success() => return parse_json(status, &bytes),
            // A refusal is final even when its body is cut off or not JSON.
            Ok((status, bytes))
                if !status.is_success()
                    && !status.is_server_error()
                    && status != StatusCode::TOO_MANY_REQUESTS =>
            {
                let data = bytes.and_then(|bytes| parse_json(status, &bytes));
                return Err(phala_error(status, &data.unwrap_or_default()));
            }
            _ => tokio::time::sleep(Duration::from_secs(interval)).await,
        }
    }
}

/// Phala Cloud refusals, in Phala's terms. Its device flow answers RFC 8628
/// errors under `detail`; other refusals use its structured envelope with an
/// `ERR-NN-NNN` code, which is shown for support but its text is not.
pub(super) fn phala_error(status: StatusCode, data: &Value) -> Error {
    let code = data
        .get("error_code")
        .or_else(|| {
            data.get("detail")
                .and_then(|detail| detail.get("error_code"))
        })
        .and_then(Value::as_str)
        .filter(|code| is_phala_error_code(code));
    let message = match protocol_error(data) {
        Some("expired_token") => "Authorization expired; sign in again.".to_owned(),
        Some("access_denied") => "Phala Cloud did not approve this sign-in. Sign in again; to use a subscription, check your Private AI plan in Phala Cloud first.".to_owned(),
        Some("private_ai_plans_unavailable") => "New subscription keys are unavailable for this Phala Cloud account. Sign in again and choose Balance, or contact Phala support.".to_owned(),
        Some("subscription_key_limit_reached") => "This Private AI plan has reached its key limit. Delete a subscription key in Phala Cloud, then sign in again, or choose Balance.".to_owned(),
        Some("subscription_not_active") => "The payment for this Private AI plan is not confirmed or is past due. Check the plan in Phala Cloud, then sign in again, or choose Balance.".to_owned(),
        Some("subscription_state_unavailable") => "Phala Cloud could not check your Private AI plan. Sign in again in a moment.".to_owned(),
        Some("no_active_subscription") => "This workspace has no active Private AI plan. Sign in again and choose Balance, or renew the plan in Phala Cloud first.".to_owned(),
        Some("private_ai_disabled") => "Private AI is turned off for this Phala Cloud workspace. Sign in again with another workspace, or contact Phala support.".to_owned(),
        Some("subscription_owner_required") => "Only the owner of a personal workspace can use its Private AI plan. Sign in again and choose Balance, or your own personal workspace.".to_owned(),
        _ if status == StatusCode::UNAUTHORIZED => "Phala Cloud no longer accepts this key. Sign in again.".to_owned(),
        // Cloud's hourly and daily limits count attempts, also those that created no key.
        _ if code == Some("ERR-05-002") => "This workspace has reached Phala Cloud's limit on sign-in attempts for now. Try again later.".to_owned(),
        _ => {
            let code = code.map(|code| format!(", {code}")).unwrap_or_default();
            format!(
                "Phala Cloud rejected the request (HTTP {}{code}). Retry, or check Private AI in Phala Cloud.",
                status.as_u16()
            )
        }
    };
    Error::account(format!("Account: {message}"))
}

fn is_phala_error_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    bytes.len() == 10
        && code.starts_with("ERR-")
        && bytes[6] == b'-'
        && [4, 5, 7, 8, 9].iter().all(|&at| bytes[at].is_ascii_digit())
}
