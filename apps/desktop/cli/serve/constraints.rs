//! Prepare bytes, carrier headers and the effective audit policy together.

use crate::aci::types::{
    ServiceCapabilities, AUDIO_TRANSCRIPTIONS_PATH, MAX_MULTIPART_PROVIDER_BYTES,
    MULTIPART_PROVIDER_HEADER, PROVIDER_ACI_SESSION_IDS, PROVIDER_ACI_VERIFIED,
};
use agent_bridge::proxy::{check_carrier_headers, multipart};
use axum::body::Bytes;
use axum::http::HeaderMap;
use serde_json::{json, Map, Value};
use std::{borrow::Cow, collections::HashSet, fmt::Write};

pub(super) struct PreparedRequest<'a> {
    pub body: Bytes,
    pub headers: Cow<'a, HeaderMap>,
    pub policy: EffectivePolicy,
}

#[derive(Default)]
pub(super) struct EffectivePolicy {
    pub pinned_sessions: Vec<String>,
    pub requires_verified: bool,
    pub local_policy_applied: bool,
    pub policy_derived_pins: bool,
}

pub(super) async fn prepare_request<'a>(
    body: Bytes,
    headers: &'a HeaderMap,
    path: &str,
    enforce_verified: bool,
    pins: &[String],
    capabilities: &ServiceCapabilities,
) -> Result<PreparedRequest<'a>, String> {
    let content_type = check_carrier_headers(headers)?;
    let mut carriers = headers.get_all(MULTIPART_PROVIDER_HEADER).iter();
    let carrier = carriers.next();
    if carriers.next().is_some() {
        return Err("duplicate X-ACI-Provider headers".into());
    }
    let mut request = PreparedRequest {
        body,
        headers: Cow::Borrowed(headers),
        policy: EffectivePolicy {
            requires_verified: enforce_verified,
            ..Default::default()
        },
    };
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let transcription = media_type == "multipart/form-data" && path == AUDIO_TRANSCRIPTIONS_PATH;
    let json = media_type == "application/json"
        || (media_type.starts_with("application/") && media_type.ends_with("+json"));
    if carrier.is_some() && !transcription {
        return Err("X-ACI-Provider is only valid on supported multipart endpoints".into());
    }
    let constrained = enforce_verified || !pins.is_empty();
    if transcription {
        let mut provider = match carrier {
            Some(value) => {
                if !value.as_bytes().is_ascii() {
                    return Err("X-ACI-Provider must contain only US-ASCII bytes".into());
                }
                if value.as_bytes().len() > MAX_MULTIPART_PROVIDER_BYTES {
                    return Err("X-ACI-Provider exceeds 8192 bytes".into());
                }
                match serde_json::from_slice(value.as_bytes()) {
                    Ok(Value::Object(provider)) => provider,
                    _ => return Err("X-ACI-Provider must contain a JSON object".into()),
                }
            }
            None => Map::new(),
        };
        request.policy = merge_provider(&mut provider, enforce_verified, pins)?;
        let send_carrier = constrained || carrier.is_some();
        if send_carrier
            && !capabilities
                .supported_multipart_constraint_endpoints
                .iter()
                .any(|endpoint| endpoint == path)
        {
            return Err(
                "gateway does not advertise multipart serving constraints for this endpoint".into(),
            );
        }
        scan_multipart_headers(request.body.clone(), content_type).await?;
        if send_carrier {
            let json =
                serde_json::to_string(&provider).map_err(|_| "cannot encode X-ACI-Provider")?;
            let mut value = String::with_capacity(json.len());
            for unit in json.encode_utf16() {
                if unit < 0x80 {
                    value.push(char::from(unit as u8));
                } else {
                    write!(value, "\\u{unit:04x}").expect("writing to a String cannot fail");
                }
            }
            if value.len() > MAX_MULTIPART_PROVIDER_BYTES {
                return Err("effective X-ACI-Provider exceeds 8192 bytes".into());
            }
            let value = axum::http::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| "X-ACI-Provider cannot be encoded as an HTTP header")?;
            request
                .headers
                .to_mut()
                .insert(MULTIPART_PROVIDER_HEADER, value);
        }
        return Ok(request);
    }
    if !json {
        if constrained && !request.body.is_empty() {
            return Err("cannot apply serving constraints to this request media type".into());
        }
        return Ok(request);
    }
    let mut members = match serde_json::from_slice(&request.body) {
        Ok(Value::Object(members)) => members,
        _ if !constrained => return Ok(request),
        Ok(_) => return Err("JSON request body must have an object top level".into()),
        Err(_) => return Err("JSON request body must be valid JSON".into()),
    };
    let provider = members.entry("provider").or_insert(Value::Null);
    if provider.is_null() {
        *provider = Value::Object(Map::new());
    }
    let Some(provider) = provider.as_object_mut() else {
        if constrained {
            return Err("JSON request provider must be an object or null".into());
        }
        return Ok(request);
    };
    request.policy = merge_provider(provider, enforce_verified, pins)?;
    if request.policy.requires_verified {
        request.body = serde_json::to_vec(&members)
            .map_err(|_| "cannot encode JSON request")?
            .into();
    }
    Ok(request)
}

fn merge_provider(
    provider: &mut Map<String, Value>,
    enforce_verified: bool,
    pins: &[String],
) -> Result<EffectivePolicy, String> {
    for key in provider.keys() {
        if key.starts_with("aci_")
            && key != PROVIDER_ACI_VERIFIED
            && key != PROVIDER_ACI_SESSION_IDS
        {
            return Err("unknown aci_ serving constraint".into());
        }
    }
    let verified = match provider.get(PROVIDER_ACI_VERIFIED) {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return Err("provider.aci_verified must be a boolean".into()),
    };
    let mut pinned_sessions = Vec::new();
    if let Some(value) = provider.get(PROVIDER_ACI_SESSION_IDS) {
        let ids = value
            .as_array()
            .ok_or("provider.aci_session_ids must be an array of strings")?;
        if ids.is_empty() {
            return Err("provider.aci_session_ids must not be empty".into());
        }
        let mut seen = HashSet::new();
        for id in ids {
            let id = id
                .as_str()
                .ok_or("provider.aci_session_ids must be an array of strings")?;
            if !crate::checks::valid_session_id(id) {
                return Err("provider.aci_session_ids must contain lowercase 64-hex ids".into());
            }
            if seen.insert(id) {
                pinned_sessions.push(id.to_owned());
            }
        }
        if verified == Some(false) {
            return Err(
                "provider.aci_session_ids cannot be combined with aci_verified=false".into(),
            );
        }
    }
    // Intersection only removes IDs, so a count change detects narrowing
    // without treating duplicate removal as a policy change.
    let caller_count = pinned_sessions.len();
    let policy_derived_pins = !pins.is_empty() && caller_count == 0;
    if policy_derived_pins {
        pinned_sessions.extend_from_slice(pins);
    } else if !pins.is_empty() {
        let allowed: HashSet<_> = pins.iter().collect();
        pinned_sessions.retain(|id| allowed.contains(id));
        if pinned_sessions.is_empty() {
            return Err("request pins and local accepted session set are disjoint".into());
        }
    }
    let requires_verified =
        enforce_verified || verified == Some(true) || !pinned_sessions.is_empty();
    let local_policy_applied = pinned_sessions.len() != caller_count
        || (enforce_verified && verified != Some(true) && caller_count == 0);
    if requires_verified {
        provider.insert(PROVIDER_ACI_VERIFIED.into(), Value::Bool(true));
    }
    if !pinned_sessions.is_empty() {
        provider.insert(PROVIDER_ACI_SESSION_IDS.into(), json!(pinned_sessions));
    }
    Ok(EffectivePolicy {
        pinned_sessions,
        requires_verified,
        local_policy_applied,
        policy_derived_pins,
    })
}

/// The standard parser scans boundaries/part headers and skips field data.
/// No audio decoding, field collection or multipart re-encoding takes place.
async fn scan_multipart_headers(body: Bytes, content_type: &str) -> Result<(), String> {
    let mut multipart = multipart(body, content_type, Default::default())?;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| "malformed multipart body")?
    {
        if field.name() == Some("provider") {
            return Err("multipart provider form parts are forbidden; use X-ACI-Provider".into());
        }
    }
    Ok(())
}
