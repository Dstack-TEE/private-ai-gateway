//! Writes `spec/ohttp-e2ee-test-vectors.md` to stdout, with the `ohttp` and
//! `bhttp` crates the reference gateway uses. Responses are sealed the way
//! the gateway seals them (`src/http/app/ohttp.rs`): one chunk for the status
//! and header section, one per body piece, one for the end of the message,
//! then an empty final chunk.

use std::fmt::Write as _;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use futures::executor::block_on;
use futures::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use hpke::kem::{Kem as _, XWing};
use hpke::{aead::AesGcm256, kdf::HkdfSha256, Deserializable, OpModeR};
use ohttp::hpke::{Aead, Kdf, Kem};
use ohttp::{KeyConfig, Server, SymmetricSuite};

const SEED: [u8; 32] = [0x05; 32];
const KEY_ID: u8 = 0x2a;
const REQUEST_LABEL: &[u8] = b"message/bhttp chunked request";
const RESPONSE_LABEL: &[u8] = b"message/bhttp chunked response";
const DATE_PROBLEM: &str = "https://iana.org/assignments/http-problem-types#date";

const INTRO: &str = "# OHTTP E2EE test vectors

These vectors pin the wire format of [OHTTP E2EE](ohttp-e2ee.md): the X-Wing
key configuration, a sealed chunked request, and chunked responses as the
reference gateway seals them, directly and through a relay that holds the API
key.

[`tools/ohttp-vectors`](tools/ohttp-vectors/src/main.rs) writes this file with
the Rust `ohttp` and `bhttp` crates the reference gateway uses:

```sh
cargo run --manifest-path spec/tools/ohttp-vectors/Cargo.toml > spec/ohttp-e2ee-test-vectors.md
```

Sealing is randomized (the request's HPKE encapsulation and each response
nonce), so each run writes different bytes, and any run is a valid set. The
key derives from a fixed seed, so a recipient can open the request. A client
opens the responses with the request's response secret: the 32 bytes its HPKE
context exports under the label `message/bhttp chunked response`, from which
RFC 9458 §4.4 derives each response's key and nonce with `enc` and the
response nonce. The TypeScript client checks every vector
(`clients/verifier-ts/test/ohttp-vectors.test.ts`).

Values are lowercase hex, wrapped at 128 digits.

";

struct Inner {
    status: u16,
    headers: &'static [(&'static str, &'static str)],
    body: &'static [&'static str],
}

const JSON: Inner = Inner {
    status: 200,
    headers: &[
        ("content-type", "application/json"),
        ("x-receipt-id", "rcpt-0001"),
    ],
    body: &[
        r#"{"id":"chatcmpl-1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}]}"#,
    ],
};
const STREAM: Inner = Inner {
    status: 200,
    headers: &[("content-type", "text/event-stream")],
    body: &[
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hel\"}}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: [DONE]\n\n",
    ],
};
const DATE: Inner = Inner {
    status: 400,
    headers: &[
        ("content-type", "application/problem+json"),
        ("date", "Fri, 18 Dec 2026 00:10:00 GMT"),
    ],
    body: &[
        r#"{"type":"https://iana.org/assignments/http-problem-types#date","title":"date field value outside of acceptable range"}"#,
    ],
};

fn main() {
    let suite = SymmetricSuite::new(Kdf::HkdfSha256, Aead::Aes256Gcm);
    let config = KeyConfig::derive(KEY_ID, Kem::XWing, vec![suite], &SEED).unwrap();
    let key_config = config.encode().unwrap();
    let key_list = KeyConfig::encode_list(&[&config]).unwrap();
    assert_eq!(&key_list[2..], &key_config[..]);
    let server = Server::new(config).unwrap();

    let request = request_bhttp();
    let sealed = block_on(async {
        let sent = Buf::default();
        let mut client = ohttp::ClientRequest::from_encoded_config(&key_config)
            .unwrap()
            .encapsulate_stream(sent.clone())
            .unwrap();
        client.write_all(&request).await.unwrap();
        client.close().await.unwrap();
        sent.take()
    });
    let secret = response_secret(&sealed);

    let mut opened = server.decapsulate_stream(&sealed[..]);
    let mut plain = Vec::new();
    block_on(opened.read_to_end(&mut plain)).unwrap();
    assert_eq!(plain, request);
    let seal = |inner: &Inner| -> Vec<Vec<u8>> {
        let sink = Buf::default();
        let writer = opened.response(sink.clone()).unwrap();
        block_on(seal_response(writer, sink, inner))
    };
    let json = seal(&JSON);
    let stream = seal(&STREAM);
    let date = seal(&DATE);
    assert!(DATE.body[0].contains(DATE_PROBLEM));

    let mut doc = String::new();
    write_doc(
        &mut doc,
        &key_config,
        &request,
        &sealed,
        &secret,
        &json,
        &stream,
        &date,
    )
    .unwrap();
    print!("{doc}");
}

/// The sealed request's Binary HTTP message (RFC 9292 indeterminate length).
fn request_bhttp() -> Vec<u8> {
    let mut message = bhttp::Message::request(
        b"POST".to_vec(),
        b"https".to_vec(),
        b"api.example.com".to_vec(),
        b"/v1/chat/completions".to_vec(),
    );
    message.put_header("authorization", "Bearer sk-test");
    message.put_header("content-type", "application/json");
    message.put_header("date", "Fri, 18 Dec 2026 00:00:00 GMT");
    message.write_content(br#"{"model":"tee/model","messages":[{"role":"user","content":"hi"}]}"#);
    let mut out = Vec::new();
    message
        .write_bhttp(bhttp::Mode::IndeterminateLength, &mut out)
        .unwrap();
    out
}

/// The secret the request's HPKE context exports for its response (RFC 9458 §4.4).
fn response_secret(sealed: &[u8]) -> Vec<u8> {
    let (sk, _) = XWing::derive_keypair(&SEED);
    let header = &sealed[..7];
    let enc = <XWing as hpke::Kem>::EncappedKey::from_bytes(&sealed[7..7 + 1120]).unwrap();
    let info = [REQUEST_LABEL, &[0], header].concat();
    let context =
        hpke::setup_receiver::<AesGcm256, HkdfSha256, XWing>(&OpModeR::Base, &sk, &enc, &info)
            .unwrap();
    let mut secret = vec![0; 32];
    context.export(RESPONSE_LABEL, &mut secret).unwrap();
    secret
}

/// The response nonce, then each sealed chunk with its length prefix.
async fn seal_response(
    mut writer: ohttp::stream::ServerResponse<Buf>,
    sink: Buf,
    inner: &Inner,
) -> Vec<Vec<u8>> {
    writer.flush().await.unwrap();
    let mut pieces = vec![sink.take()];
    let mut head = Vec::new();
    put_varint(&mut head, 3);
    put_varint(&mut head, inner.status.into());
    put_fields(&mut head, inner.headers);
    let mut parts = vec![head];
    for piece in inner.body {
        let mut content = Vec::new();
        put_varint(&mut content, piece.len() as u64);
        content.extend_from_slice(piece.as_bytes());
        parts.push(content);
    }
    // Content terminator and an empty trailer section.
    parts.push(vec![0, 0]);
    for part in parts {
        writer.write_all(&part).await.unwrap();
        writer.flush().await.unwrap();
        pieces.push(sink.take());
    }
    writer.close().await.unwrap();
    pieces.push(sink.take());
    pieces
}

fn put_fields(out: &mut Vec<u8>, fields: &[(&str, &str)]) {
    for (name, value) in fields {
        put_varint(out, name.len() as u64);
        out.extend_from_slice(name.as_bytes());
        put_varint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
    put_varint(out, 0);
}

fn put_varint(out: &mut Vec<u8>, value: u64) {
    match value {
        0..=0x3f => out.push(value as u8),
        0x40..=0x3fff => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
        _ => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
    }
}

/// The §5.2 event stream a relay that holds the API key receives.
fn relay_events(pieces: &[Vec<u8>]) -> String {
    let mut out = String::new();
    for (i, chunk) in pieces[1..].iter().enumerate() {
        let wire = if i == 0 {
            [&pieces[0][..], chunk].concat()
        } else {
            chunk.clone()
        };
        let mut event = serde_json::Map::new();
        event.insert("chunk".into(), BASE64.encode(wire).into());
        if i == 0 {
            event.insert("status".into(), 200.into());
            event.insert("request_id".into(), "req-0001".into());
        }
        if i == pieces.len() - 2 {
            event.insert("final".into(), true.into());
        }
        writeln!(out, "data: {}\n", serde_json::Value::Object(event)).unwrap();
    }
    out
}

/// Hex in lines of 128 digits.
fn hex_block(bytes: &[u8]) -> String {
    let hex = hex::encode(bytes);
    let lines: Vec<&str> = hex
        .as_bytes()
        .chunks(128)
        .map(|l| std::str::from_utf8(l).unwrap())
        .collect();
    lines.join("\n")
}

fn block(out: &mut String, name: &str, kind: &str, text: &str) -> std::fmt::Result {
    write!(
        out,
        "**`{name}`**\n\n```{kind}\n{}\n```\n\n",
        text.trim_end()
    )
}

#[allow(clippy::too_many_arguments)]
fn write_doc(
    out: &mut String,
    key_config: &[u8],
    request: &[u8],
    sealed: &[u8],
    secret: &[u8],
    json: &[Vec<u8>],
    stream: &[Vec<u8>],
    date: &[Vec<u8>],
) -> std::fmt::Result {
    let inner = |inner: &Inner| {
        let headers: Vec<String> = inner
            .headers
            .iter()
            .map(|(n, v)| format!("`{n}: {v}`"))
            .collect();
        format!("Status {}, {}", inner.status, headers.join(", "))
    };
    out.push_str(INTRO);
    write!(out, "## 1. Key configuration\n\n")?;
    write!(
        out,
        "| Input | Value |\n| --- | --- |\n| X-Wing `DeriveKeyPair` seed | 32 × `0x05` |\n| OHTTP key identifier | `0x2a` |\n| Suite | KEM `0x647a`, KDF `0x0001`, AEAD `0x0002` |\n\n"
    )?;
    write!(
        out,
        "The {}-byte key configuration is the keyset entry's `public_key`. In `application/ohttp-keys` it follows its 2-byte length, `{:04x}`.\n\n",
        key_config.len(),
        key_config.len()
    )?;
    block(out, "key_config", "text", &hex_block(key_config))?;

    write!(out, "## 2. Request\n\n")?;
    write!(
        out,
        "`POST https://api.example.com/v1/chat/completions` with the fields `authorization: Bearer sk-test`, `content-type: application/json`, and `date: Fri, 18 Dec 2026 00:00:00 GMT`, and the body `{{\"model\":\"tee/model\",\"messages\":[{{\"role\":\"user\",\"content\":\"hi\"}}]}}`, as indeterminate-length Binary HTTP:\n\n"
    )?;
    block(out, "request_bhttp", "text", &hex_block(request))?;
    write!(
        out,
        "Sealed to the key as a `message/ohttp-chunked-req` body: the 7-byte header, the 1120-byte `enc`, then the chunks.\n\n"
    )?;
    block(out, "request_sealed", "text", &hex_block(sealed))?;
    write!(
        out,
        "The response secret this request's HPKE context exports:\n\n"
    )?;
    block(out, "response_secret", "text", &hex::encode(secret))?;

    write!(
        out,
        "## 3. Responses\n\nEach is a `message/ohttp-chunked-res` body for the request in §2: the 32-byte response nonce, a chunk for the status and header section, one per body piece, one for the end of the message, and an empty final chunk.\n\n"
    )?;
    for (name, response, fields) in [
        ("response_json", json, inner(&JSON)),
        ("response_stream", stream, inner(&STREAM)),
        ("response_date", date, inner(&DATE)),
    ] {
        let body = match name {
            "response_json" => JSON.body.concat(),
            "response_stream" => STREAM.body.concat(),
            _ => DATE.body.concat(),
        };
        write!(
            out,
            "{fields}, and the body:\n\n```text\n{}\n```\n\n",
            body.trim_end()
        )?;
        block(out, name, "text", &hex_block(&response.concat()))?;
    }
    write!(
        out,
        "Two variants of `response_stream` must fail. Without its final chunk, the client reports the response incomplete. With its second and third chunks swapped, the chunk now second fails authentication, since each chunk's nonce depends on its position.\n\n"
    )?;

    write!(
        out,
        "## 4. Relay event stream\n\nThe [§5.2](ohttp-e2ee.md#52-response-stream) events a relay that holds the API key receives for `response_stream`. The decoded `chunk` values, concatenated, are `response_stream`.\n\n"
    )?;
    block(out, "relay_events", "text", &relay_events(stream))
}

/// An in-memory writer the caller drains.
#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);

impl Buf {
    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl AsyncWrite for Buf {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}
