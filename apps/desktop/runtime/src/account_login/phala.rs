use super::billing::phala_key_billing;
use super::*;

pub(super) async fn phala(
    client: Client,
    device: String,
    interval: u64,
) -> Result<Credential, Error> {
    phala_at(client, device, interval, PHALA_API).await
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
            .json(&json!({"device_code":device,"client_id":"private-ai-proxy","grant_type":"urn:ietf:params:oauth:grant-type:device_code"}))).await?;
        if !status.is_success() {
            match protocol_error(&data) {
                Some("authorization_pending") => continue,
                // RFC 8628 §3.5: 5 more seconds for this and every later request.
                Some("slow_down") => {
                    interval += 5;
                    continue;
                }
                _ => return Err(phala_error(status, &data)),
            }
        }
        let key = desktop_core::config::validate_api_key(&string(&data, "access_token")?)?;
        let (status, metadata) = request_json(
            client
                .get(desktop_core::endpoint(
                    base,
                    &["api", "v1", "private_ai", "self"],
                )?)
                .timeout(Duration::from_secs(5))
                .bearer_auth(&key),
        )
        .await?;
        if !status.is_success() {
            return Err(phala_error(status, &metadata));
        }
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
                workspace_slug: Some(string(workspace, "slug")?),
                ..AccountScope::default()
            })),
        };
        return Ok(Credential { key, auth });
    }
}

/// Phala Cloud refusals, in Phala's terms. Its device flow answers RFC 8628
/// errors under `detail`; other refusals use its structured envelope with an
/// `ERR-NN-NNN` code, which is shown for support but its text is not.
pub(super) fn phala_error(status: StatusCode, data: &Value) -> Error {
    let message = match protocol_error(data) {
        Some("expired_token") => "Authorization expired; sign in again.".to_owned(),
        Some("access_denied") => "Phala Cloud did not approve this sign-in. Sign in again; to use a subscription, check your Private AI plan in Phala Cloud first.".to_owned(),
        _ if status == StatusCode::UNAUTHORIZED => "Phala Cloud no longer accepts this key. Sign in again.".to_owned(),
        _ if status == StatusCode::FORBIDDEN => "Private AI is disabled for this Phala Cloud workspace. Check Private AI in Phala Cloud, then sign in again.".to_owned(),
        _ => {
            let code = data
                .get("error_code")
                .or_else(|| data.get("detail").and_then(|detail| detail.get("error_code")))
                .and_then(Value::as_str)
                .filter(|code| is_phala_error_code(code))
                .map(|code| format!(", {code}"))
                .unwrap_or_default();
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
