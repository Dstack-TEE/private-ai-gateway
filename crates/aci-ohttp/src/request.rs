//! The API request inside a sealed message (`spec/ohttp-e2ee.md` §3.2).

use std::io::Cursor;
use std::time::UNIX_EPOCH;

use bytes::Bytes;
use http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, Version};

use crate::{CONNECTION_FIELDS, OHTTP_GATEWAY_PATH};

/// The API request a sealed Binary HTTP message carries (spec §3.2), and its
/// `Date` in Unix seconds when present and readable.
pub fn inner_request(
    plain: &[u8],
    host: Option<&str>,
) -> Result<(Request<Bytes>, Option<u64>), &'static str> {
    const NOT_BHTTP: &str = "the sealed message is not a valid Binary HTTP request";
    let mut cursor = Cursor::new(plain);
    let message = bhttp::Message::read_bhttp(&mut cursor).map_err(|_| NOT_BHTTP)?;
    // Only zero padding may follow the message (RFC 9292 §3.8).
    if plain[cursor.position() as usize..].iter().any(|&b| b != 0) {
        return Err(NOT_BHTTP);
    }
    let control = message.control();
    let (Some(method), Some(scheme), Some(path)) =
        (control.method(), control.scheme(), control.path())
    else {
        return Err(NOT_BHTTP);
    };
    if scheme != b"https" {
        return Err("the sealed request's scheme is not https");
    }
    let authority = control
        .authority()
        .ok_or("the sealed request has no authority")?;
    let sealed_host = std::str::from_utf8(authority)
        .ok()
        .and_then(normalize_host_domain);
    if sealed_host.is_none() || sealed_host.as_deref() != host {
        return Err("the sealed request's authority is not the host it was sent to");
    }
    let method = Method::from_bytes(method).map_err(|_| NOT_BHTTP)?;
    let target = http::uri::PathAndQuery::try_from(path).map_err(|_| NOT_BHTTP)?;
    if !target.as_str().starts_with('/') {
        return Err(NOT_BHTTP);
    }
    if target.path() == OHTTP_GATEWAY_PATH {
        return Err("a sealed request cannot target the gateway itself");
    }

    let mut fields = HeaderMap::new();
    for field in message.header().fields() {
        let name = HeaderName::from_bytes(field.name()).map_err(|_| NOT_BHTTP)?;
        let value = HeaderValue::from_bytes(field.value()).map_err(|_| NOT_BHTTP)?;
        fields.append(name, value);
    }
    if has_e2ee_headers(&fields)
        || fields
            .keys()
            .any(|name| name.as_str().starts_with("x-e2ee-"))
    {
        return Err("a sealed request cannot carry earlier E2EE headers \
             (X-E2EE-*, X-Client-Pub-Key, X-Model-Pub-Key, X-Signing-Algo)");
    }
    let date = single_value(&fields, header::DATE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| httpdate::parse_http_date(value).ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|since| since.as_secs());
    // Connection-specific fields, framing and `Host` come from the gateway.
    let nominated: Vec<HeaderName> = fields
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|token| HeaderName::from_bytes(token.trim().as_bytes()).ok())
        .collect();
    for name in CONNECTION_FIELDS
        .into_iter()
        .map(HeaderName::from_static)
        .chain([header::CONTENT_LENGTH, header::HOST])
        .chain(nominated)
    {
        fields.remove(name);
    }
    fields.insert(
        header::HOST,
        HeaderValue::from_bytes(authority).map_err(|_| NOT_BHTTP)?,
    );

    let mut request = Request::builder()
        .method(method)
        .uri(target.as_str())
        .version(Version::HTTP_11)
        .body(Bytes::copy_from_slice(message.content()))
        .map_err(|_| NOT_BHTTP)?;
    *request.headers_mut() = fields;
    Ok((request, date))
}

/// The value of a field that appears exactly once.
pub fn single_value(headers: &HeaderMap, name: HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => Some(value),
        _ => None,
    }
}

/// The lowercase hostname of a `Host` or authority, without its port.
pub fn normalize_host_domain(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let host = if let Some(rest) = raw.strip_prefix('[') {
        let end = rest.find(']')?;
        &rest[..end]
    } else {
        raw.split_once(':').map_or(raw, |(host, _)| host)
    };
    let domain = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if domain.is_empty()
        || domain.contains('/')
        || domain.contains('=')
        || domain.contains(',')
        || domain.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(domain)
}

/// Whether a request carries headers of an earlier E2EE version.
pub fn has_e2ee_headers(headers: &HeaderMap) -> bool {
    [
        "x-signing-algo",
        "x-client-pub-key",
        "x-model-pub-key",
        "x-e2ee-version",
        "x-e2ee-nonce",
        "x-e2ee-timestamp",
        "x-e2ee-request-key",
    ]
    .into_iter()
    .any(|name| headers.contains_key(name))
}
