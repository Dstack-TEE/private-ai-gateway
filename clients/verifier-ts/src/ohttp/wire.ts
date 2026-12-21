/**
 * OHTTP E2EE wire format (spec/ohttp-e2ee.md) on ohttp-ts: the gateway key,
 * Binary HTTP requests sealed as chunked OHTTP, and chunked responses opened
 * as they stream.
 */

import { AEAD_AES_256_GCM, CipherSuite, KDF_HKDF_SHA256 } from 'hpke';
import { KEM_MLKEM768_X25519 } from '@panva/hpke-noble';
import { BHttpDecoder, BHttpError, BHttpRequestStreamEncoder } from 'bhttp-ts';
import { ChunkedOHTTPClient, KeyConfig, Limits, frameChunk, parseFramedChunk } from 'ohttp-ts';
import type { ChunkedRequestContext, ChunkedResponseContext } from 'ohttp-ts';
import { fromBase64, toHex } from '../crypto.js';
import { OhttpError } from './errors.js';

const SUITE = new CipherSuite(KEM_MLKEM768_X25519, KDF_HKDF_SHA256, AEAD_AES_256_GCM);
/** max(Nn, Nk) for AES-256-GCM (RFC 9458 §4.4). */
const RESPONSE_NONCE_LEN = 32;

/** A gateway key in the one OHTTP E2EE suite (§2.1). */
export interface GatewayKey {
  /** Lowercase hex of the key configuration: the keyset's `public_key`. */
  readonly hex: string;
  readonly client: ChunkedOHTTPClient;
}

/** The first key in an `application/ohttp-keys` list (RFC 9458 §3.2) that the suite can use. */
export function gatewayKey(list: Uint8Array): GatewayKey {
  let config;
  try {
    config = KeyConfig.select(SUITE, KeyConfig.parseMultiple(list));
  } catch {
    throw new OhttpError('ohttp-key', 'the gateway lists no usable X-Wing key configuration');
  }
  return { hex: toHex(KeyConfig.serialize(config)), client: new ChunkedOHTTPClient(SUITE, config) };
}

/** The API request a sealed Binary HTTP message carries (§3.2). */
export interface InnerRequest {
  method: string;
  /** The gateway's host, even behind a relay. */
  authority: string;
  /** Path and query. */
  path: string;
  /** Including `Date`. */
  headers: Headers;
  body: Uint8Array;
}

/** Indeterminate-length Binary HTTP, built from fields: a `Request` would drop `Date`. */
export function encodeRequest(request: InnerRequest): Uint8Array {
  const bhttp = new BHttpRequestStreamEncoder();
  const parts = [bhttp.encodePreamble(request.method, 'https', request.authority, request.path, request.headers)];
  if (request.body.length > 0) parts.push(bhttp.encodeContentChunk(request.body));
  parts.push(bhttp.encodeEnd());
  return concat(parts);
}

/** Seal a request as chunked OHTTP, with a fresh HPKE context. */
export async function seal(key: GatewayKey, request: InnerRequest): Promise<{ body: Uint8Array<ArrayBuffer>; context: ChunkedRequestContext }> {
  const context = await key.client.createRequestContext();
  const plaintext = encodeRequest(request);
  const parts = [context.header];
  for (let offset = 0; ; offset += Limits.MAX_CHUNK_SIZE) {
    const chunk = plaintext.subarray(offset, offset + Limits.MAX_CHUNK_SIZE);
    if (offset + Limits.MAX_CHUNK_SIZE >= plaintext.length) {
      parts.push(frameChunk(await context.sealFinalChunk(chunk), true));
      return { body: concat(parts), context };
    }
    parts.push(frameChunk(await context.sealChunk(chunk), false));
  }
}

/**
 * Open a chunked OHTTP response (§4) as it streams. Body bytes are released
 * only once their chunk authenticates, and the body ends only at the final
 * chunk: a stream cut short errors with `incomplete`.
 */
export async function openResponse(
  context: Pick<ChunkedRequestContext, 'createResponseContext'>,
  body: ReadableStream<Uint8Array>,
): Promise<Response> {
  let buffer: Uint8Array = new Uint8Array(0);
  let response: ChunkedResponseContext | undefined;
  let final = false;
  const open = async (controller: TransformStreamDefaultController<Uint8Array>, ended: boolean) => {
    if (!response) {
      if (buffer.length < RESPONSE_NONCE_LEN) return;
      response = await context.createResponseContext(buffer.slice(0, RESPONSE_NONCE_LEN));
      buffer = buffer.subarray(RESPONSE_NONCE_LEN);
    }
    for (;;) {
      let chunk;
      try {
        chunk = parseFramedChunk(buffer, { endOfStream: ended });
      } catch {
        throw ended ? incomplete() : new OhttpError('invalid-response', 'malformed response chunk');
      }
      if (!chunk) return;
      buffer = buffer.subarray(chunk.bytesConsumed);
      const opened = chunk.isFinal ? response.openFinalChunk(chunk.ciphertext) : response.openChunk(chunk.ciphertext);
      controller.enqueue(await opened.catch(() => {
        throw new OhttpError('invalid-response', 'a response chunk failed authentication');
      }));
      if ((final = chunk.isFinal)) return;
    }
  };
  const plaintext = new TransformStream<Uint8Array, Uint8Array>({
    async transform(bytes, controller) {
      buffer = concat([buffer, bytes]);
      await open(controller, false);
    },
    async flush(controller) {
      await open(controller, true);
      if (!final) throw incomplete();
    },
  });
  const decoded = await new BHttpDecoder().decodeResponseStream(body.pipeThrough(plaintext)).catch(malformed);
  if (!decoded.body) return decoded;
  const reader = decoded.body.getReader();
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      const { done, value } = await reader.read().catch(malformed);
      if (done) controller.close();
      else controller.enqueue(value);
    },
    cancel: (reason) => reader.cancel(reason),
  });
  return new Response(stream, decoded);
}

/** Binary HTTP that does not decode, inside an authenticated response. */
function malformed(error: unknown): never {
  throw error instanceof BHttpError ? new OhttpError('invalid-response', 'the response is not valid Binary HTTP') : error;
}

function incomplete(): OhttpError {
  return new OhttpError('incomplete', 'the response ended before its final chunk');
}

/** The chunked response inside a relay's event stream (§5.2): the decoded `chunk` of each event. */
export function relayChunks(): TransformStream<Uint8Array, Uint8Array> {
  const decoder = new TextDecoder();
  let text = '';
  return new TransformStream({
    transform(bytes, controller) {
      text += decoder.decode(bytes, { stream: true });
      const lines = text.split('\n');
      text = lines.pop() ?? '';
      for (const line of lines) {
        if (!line.startsWith('data:')) continue;
        try {
          controller.enqueue(fromBase64((JSON.parse(line.slice(5)) as { chunk: string }).chunk));
        } catch {
          throw new OhttpError('invalid-response', 'malformed relay event');
        }
      }
    },
  });
}

export function concat(parts: readonly Uint8Array[]): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(parts.reduce((n, part) => n + part.length, 0));
  let offset = 0;
  for (const part of parts) {
    out.set(part, offset);
    offset += part.length;
  }
  return out;
}
