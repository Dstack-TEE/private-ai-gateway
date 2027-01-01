//! Seals the API's response as it is produced (`spec/ohttp-e2ee.md` §4).

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use bytes::Bytes;
use futures_util::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use futures_util::{Stream, TryStreamExt};
use http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode};
use http_body_util::BodyExt;

use crate::CONNECTION_FIELDS;

/// A response body this crate can seal: `Bytes` frames from any HTTP stack.
pub trait ResponseBody:
    http_body::Body<Data = Bytes, Error: Into<BoxError> + Send> + Send + Unpin + 'static
{
}

impl<B> ResponseBody for B where
    B: http_body::Body<Data = Bytes, Error: Into<BoxError> + Send> + Send + Unpin + 'static
{
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Why a chunked sealed request was not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OpenError {
    /// The request does not decrypt under this key: the `ohttp-key` problem.
    #[error("the request is not sealed to this key")]
    Key,
    /// The response could not be set up.
    #[error("the sealed response could not be started")]
    Response,
}

/// Open a chunked sealed request: its plaintext, and the sealer of its response.
pub async fn open_chunked(
    server: ohttp::Server,
    sealed: &[u8],
) -> Result<(Vec<u8>, ChunkSealer), OpenError> {
    let mut request = server.decapsulate_stream(sealed);
    let mut plain = Vec::new();
    // Returns only after the final chunk, which runs to the end of the body,
    // authenticates.
    if request.read_to_end(&mut plain).await.is_err() {
        return Err(OpenError::Key);
    }
    let sink = SharedBuf::default();
    let Ok(writer) = request.response(sink.clone()) else {
        return Err(OpenError::Response);
    };
    Ok((plain, ChunkSealer { writer, sink }))
}

/// One step of sealing a chunked response.
pub enum Piece {
    /// The response nonce, sent before the inner response exists.
    Nonce(Bytes),
    /// The inner response's status and headers, sealed by the chunks that follow.
    Head(StatusCode, HeaderMap),
    /// Inner body content, sealed by the chunks that follow.
    Content(Bytes),
    /// The inner body is complete; the chunks that follow seal its end.
    End,
    /// One sealed chunk with its length prefix.
    Chunk(Bytes),
    /// The final chunk.
    Final(Bytes),
}

/// Seal the inner response as an indeterminate-length Binary HTTP message, as
/// it is produced. A failing inner body ends the pieces without the final
/// chunk, so the client rejects the response.
pub fn sealed_pieces<B: ResponseBody>(
    mut sealer: ChunkSealer,
    response: impl Future<Output = Response<B>> + Send + 'static,
) -> impl Stream<Item = io::Result<Piece>> + Send + 'static {
    async_stream::try_stream! {
        yield Piece::Nonce(sealer.nonce().await?);
        let (parts, mut body) = response.await.into_parts();
        let head = response_head(parts.status, &parts.headers);
        yield Piece::Head(parts.status, parts.headers);
        for chunk in sealer.seal(&head).await? {
            yield Piece::Chunk(chunk);
        }
        let mut trailers = HeaderMap::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(io::Error::other)?;
            match frame.into_data() {
                Ok(data) if data.is_empty() => {}
                Ok(data) => {
                    let mut content = Vec::with_capacity(data.len() + 8);
                    put_varint(&mut content, data.len() as u64);
                    content.extend_from_slice(&data);
                    yield Piece::Content(data);
                    for chunk in sealer.seal(&content).await? {
                        yield Piece::Chunk(chunk);
                    }
                }
                Err(frame) => {
                    if let Ok(fields) = frame.into_trailers() {
                        trailers.extend(fields);
                    }
                }
            }
        }
        yield Piece::End;
        // Content terminator, then the trailer section.
        let mut tail = vec![0];
        put_fields(&mut tail, &trailers);
        put_varint(&mut tail, 0);
        for chunk in sealer.seal(&tail).await? {
            yield Piece::Chunk(chunk);
        }
        yield Piece::Final(sealer.finish().await?);
    }
}

/// The chunked response body (§4): the nonce at once, then each chunk as it
/// is sealed.
pub fn sealed_chunks<B: ResponseBody>(
    sealer: ChunkSealer,
    response: impl Future<Output = Response<B>> + Send + 'static,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    sealed_pieces(sealer, response).try_filter_map(|piece| {
        std::future::ready(Ok(match piece {
            Piece::Nonce(bytes) | Piece::Chunk(bytes) | Piece::Final(bytes) => Some(bytes),
            Piece::Head(..) | Piece::Content(_) | Piece::End => None,
        }))
    })
}

/// The non-chunked response body: the whole inner response as one
/// known-length Binary HTTP message, sealed once complete. A failing inner
/// body ends the stream before anything is sent.
pub fn sealed_whole<B: ResponseBody>(
    sealer: ohttp::ServerResponse,
    response: impl Future<Output = Response<B>> + Send + 'static,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    async_stream::try_stream! {
        let (parts, body) = response.await.into_parts();
        let collected = body.collect().await.map_err(io::Error::other)?;
        let trailers = collected.trailers().cloned().unwrap_or_default();
        let status =
            bhttp::StatusCode::try_from(parts.status.as_u16()).map_err(io::Error::other)?;
        let mut message = bhttp::Message::response(status);
        for (name, value) in message_fields(&parts.headers) {
            message.put_header(name.as_str(), value.as_bytes());
        }
        message.write_content(collected.to_bytes());
        for (name, value) in message_fields(&trailers) {
            message.put_trailer(name.as_str(), value.as_bytes());
        }
        let mut encoded = Vec::new();
        message
            .write_bhttp(bhttp::Mode::KnownLength, &mut encoded)
            .map_err(io::Error::other)?;
        yield Bytes::from(sealer.encapsulate(&encoded).map_err(io::Error::other)?);
    }
}

/// Start of an indeterminate-length Binary HTTP response (RFC 9292 §3.2):
/// framing indicator, status and header section.
fn response_head(status: StatusCode, headers: &HeaderMap) -> Vec<u8> {
    let mut head = Vec::new();
    put_varint(&mut head, 3);
    put_varint(&mut head, status.as_u16().into());
    put_fields(&mut head, headers);
    put_varint(&mut head, 0);
    head
}

/// Field lines of an indeterminate-length section, without its terminator.
fn put_fields(out: &mut Vec<u8>, fields: &HeaderMap) {
    for (name, value) in message_fields(fields) {
        put_varint(out, name.as_str().len() as u64);
        out.extend_from_slice(name.as_str().as_bytes());
        put_varint(out, value.len() as u64);
        out.extend_from_slice(value.as_bytes());
    }
}

/// Response fields that belong in the message: all but connection-specific ones.
fn message_fields(fields: &HeaderMap) -> impl Iterator<Item = (&HeaderName, &HeaderValue)> {
    fields
        .iter()
        .filter(|(name, _)| !CONNECTION_FIELDS.contains(&name.as_str()))
}

/// QUIC variable-length integer (RFC 9000 §16), as Binary HTTP uses.
fn put_varint(out: &mut Vec<u8>, value: u64) {
    match value {
        0..=0x3f => out.push(value as u8),
        0x40..=0x3fff => out.extend_from_slice(&(value as u16 | 0x4000).to_be_bytes()),
        0x4000..=0x3fff_ffff => out.extend_from_slice(&(value as u32 | 0x8000_0000).to_be_bytes()),
        _ => out.extend_from_slice(&(value | 0xc000_0000_0000_0000).to_be_bytes()),
    }
}

/// Seals response bytes into chunks (at most 16 KiB of plaintext each) and
/// hands back the wire bytes each step produced.
pub struct ChunkSealer {
    writer: ohttp::stream::ServerResponse<SharedBuf>,
    sink: SharedBuf,
}

impl ChunkSealer {
    async fn nonce(&mut self) -> io::Result<Bytes> {
        self.writer.flush().await?;
        Ok(self.sink.take())
    }

    /// Seal `plain`: each item is one chunk with its length prefix.
    async fn seal(&mut self, mut plain: &[u8]) -> io::Result<Vec<Bytes>> {
        let mut chunks = Vec::new();
        while !plain.is_empty() {
            // Each write seals one chunk of up to 16 KiB.
            let written = self.writer.write(plain).await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            plain = &plain[written..];
            self.writer.flush().await?;
            chunks.push(self.sink.take());
        }
        Ok(chunks)
    }

    /// The final chunk.
    async fn finish(&mut self) -> io::Result<Bytes> {
        self.writer.close().await?;
        Ok(self.sink.take())
    }
}

/// An in-memory writer the caller drains: the ohttp stream types own their
/// destination, so this is how each sealed chunk is taken out.
#[derive(Clone, Default)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl SharedBuf {
    fn take(&self) -> Bytes {
        std::mem::take(&mut *self.0.lock().expect("sealed buffer poisoned")).into()
    }
}

impl AsyncWrite for SharedBuf {
    fn poll_write(
        self: Pin<&mut Self>,
        _: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0
            .lock()
            .expect("sealed buffer poisoned")
            .extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::OhttpGatewayKey;
    use futures_util::StreamExt;
    use http_body::Frame;
    use http_body_util::StreamBody;
    use std::io::Cursor;

    fn frames<const N: usize>(items: [io::Result<Bytes>; N]) -> impl ResponseBody {
        StreamBody::new(futures_util::stream::iter(items).map(|item| item.map(Frame::data)))
    }

    /// A request sealed to `key`, the gateway's response sealer, and the
    /// client-side request that opens the response.
    async fn exchange(
        key: &OhttpGatewayKey,
    ) -> (ChunkSealer, ohttp::stream::ClientRequest<SharedBuf>) {
        let sent = SharedBuf::default();
        let mut client = ohttp::ClientRequest::from_encoded_config(key.encoded_config())
            .unwrap()
            .encapsulate_stream(sent.clone())
            .unwrap();
        client.write_all(b"request").await.unwrap();
        client.close().await.unwrap();
        let sealed = sent.take();
        let mut request = key.server().decapsulate_stream(&sealed[..]);
        let mut plain = Vec::new();
        request.read_to_end(&mut plain).await.unwrap();
        let sink = SharedBuf::default();
        let writer = request.response(sink.clone()).unwrap();
        (ChunkSealer { writer, sink }, client)
    }

    async fn open(
        client: &ohttp::stream::ClientRequest<SharedBuf>,
        items: &[io::Result<Bytes>],
    ) -> io::Result<Vec<u8>> {
        let wire: Vec<u8> = items
            .iter()
            .filter_map(|item| item.as_ref().ok())
            .flat_map(|bytes| bytes.iter().copied())
            .collect();
        let mut plain = Vec::new();
        client
            .response(&wire[..])
            .unwrap()
            .read_to_end(&mut plain)
            .await?;
        Ok(plain)
    }

    #[tokio::test]
    async fn chunked_response_opens_as_binary_http() {
        let key = OhttpGatewayKey::derive("k", &[9; 32]).unwrap();
        let (sealer, client) = exchange(&key).await;
        // Larger than one chunk, so it is split at 16 KiB.
        let large = vec![b'a'; 40 * 1024];
        let body = frames([
            Ok::<_, io::Error>(Bytes::from_static(b"data: 1\n\n")),
            Ok(Bytes::new()),
            Ok(Bytes::from(large.clone())),
        ]);
        let response = Response::builder()
            .status(201)
            .header("content-type", "text/event-stream")
            .body(body)
            .unwrap();
        let items: Vec<_> = sealed_chunks(sealer, async move { response })
            .collect()
            .await;
        assert!(items.iter().all(Result::is_ok));
        let plain = open(&client, &items).await.unwrap();
        let message = bhttp::Message::read_bhttp(&mut Cursor::new(&plain[..])).unwrap();
        assert_eq!(message.control().status().unwrap().code(), 201);
        assert_eq!(
            message.header().get(b"content-type"),
            Some(&b"text/event-stream"[..])
        );
        assert_eq!(message.content(), [&b"data: 1\n\n"[..], &large].concat());
    }

    #[tokio::test]
    async fn a_failing_inner_body_leaves_out_the_final_chunk() {
        let key = OhttpGatewayKey::derive("k", &[9; 32]).unwrap();
        let (sealer, client) = exchange(&key).await;
        let body = frames([
            Ok(Bytes::from_static(b"data: 1\n\n")),
            Err(io::Error::other("upstream went away")),
        ]);
        let response = Response::new(body);
        let items: Vec<_> = sealed_chunks(sealer, async move { response })
            .collect()
            .await;
        assert!(items.last().unwrap().is_err());
        assert!(open(&client, &items).await.is_err());
    }
}
