/**
 * OHTTP E2EE wire format (spec/ohttp-e2ee.md): the gateway key, Binary HTTP
 * requests sealed as chunked OHTTP, and chunked responses opened as they
 * stream. An API request seals only to a {@link ConfirmedKey}; an unconfirmed
 * key seals nothing but the attestation request that confirms it (§2.2).
 */

import { AEAD_AES_256_GCM, CipherSuite, KDF_HKDF_SHA256 } from 'hpke';
import { KEM_MLKEM768_X25519 } from '@panva/hpke-noble';
import { BHttpRequestStreamEncoder, BHttpStreamDecoder, type BHttpEvent } from 'bhttp-ts';
import { KeyConfig, Labels, Limits, frameChunk, parseFramedChunk } from 'ohttp-ts';
import { fromBase64, toHex } from '../crypto.js';
import { OhttpError } from './errors.js';
import type { ConfirmedKey } from './client.js';

const suite = new CipherSuite(KEM_MLKEM768_X25519, KDF_HKDF_SHA256, AEAD_AES_256_GCM);
const kdf = KDF_HKDF_SHA256();
const aead = AEAD_AES_256_GCM();
const encoder = new TextEncoder();
const FINAL_AAD = encoder.encode('final');
const NO_AAD = new Uint8Array(0);
/** max(Nn, Nk) for AES-256-GCM (RFC 9458 §4.4). */
const RESPONSE_NONCE_LEN = 32;
/** Key identifier, X-Wing KEM, a 1216-byte key, and the one suite (§2.1). */
const CONFIG_LEN = 1 + 2 + 1216 + 2 + 4;
const KEM = [0x64, 0x7a];
const SUITES = [0x00, 0x04, 0x00, 0x01, 0x00, 0x02];
/** Statuses whose responses have no content (RFC 9110 §6.4.1). */
const NULL_BODY = new Set([204, 205, 304]);

/** A gateway key configuration in the one OHTTP E2EE suite. */
export interface GatewayKey {
  /** The RFC 9458 §3.1 key configuration. */
  readonly config: Uint8Array;
  /** Lowercase hex of `config`: the keyset's `public_key` (§2.1). */
  readonly hex: string;
}

const inSuite = (config: Uint8Array) =>
  config.length === CONFIG_LEN &&
  KEM.every((b, i) => config[1 + i] === b) &&
  SUITES.every((b, i) => config[CONFIG_LEN - SUITES.length + i] === b);

/** Check that `config` is a key configuration in the one suite (§2.1). */
export function gatewayKey(config: Uint8Array): GatewayKey {
  if (!inSuite(config)) {
    throw new OhttpError('ohttp-key', 'the key configuration is not X-Wing with HKDF-SHA256 and AES-256-GCM (§2.1)');
  }
  return { config: config.slice(), hex: toHex(config) };
}

/** The keys in this suite from an `application/ohttp-keys` list (RFC 9458 §3.2). */
export function parseKeyList(list: Uint8Array): GatewayKey[] {
  const keys: GatewayKey[] = [];
  let offset = 0;
  while (offset < list.length) {
    const length = ((list[offset] ?? 0) << 8) | (list[offset + 1] ?? 0);
    const config = list.subarray(offset + 2, offset + 2 + length);
    if (offset + 2 > list.length || config.length !== length) {
      throw new OhttpError('ohttp-key', 'malformed application/ohttp-keys list');
    }
    offset += 2 + length;
    if (inSuite(config)) keys.push(gatewayKey(config));
  }
  return keys;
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

/** A sealed request and what its response opens with. */
export interface SealedRequest {
  body: Uint8Array;
  enc: Uint8Array;
  /** The response secret exported from the request's HPKE context (§4). */
  secret: Uint8Array;
}

/** Seal an API request. Only a key confirmed through attestation can carry one. */
export function sealRequest(key: ConfirmedKey, request: InnerRequest): Promise<SealedRequest> {
  return seal(key.key, encodeRequest(request));
}

/** Seal the credential-free attestation request that confirms `key` (§2.2). */
export function sealAttestationRequest(
  key: GatewayKey,
  authority: string,
  nonce: string,
  date: string,
): Promise<SealedRequest> {
  const headers = new Headers({ date });
  const path = `/v1/aci/attestation?nonce=${nonce}`;
  return seal(key, encodeRequest({ method: 'GET', authority, path, headers, body: new Uint8Array(0) }));
}

/** Indeterminate-length Binary HTTP, built from fields: a `Request` would drop `Date`. */
export function encodeRequest(request: InnerRequest): Uint8Array {
  const bhttp = new BHttpRequestStreamEncoder();
  const parts = [bhttp.encodePreamble(request.method, 'https', request.authority, request.path, request.headers)];
  if (request.body.length > 0) parts.push(bhttp.encodeContentChunk(request.body));
  parts.push(bhttp.encodeEnd());
  return concat(parts);
}

/** Chunked OHTTP request (draft-ietf-ohai-chunked-ohttp-08 §6.1), with a fresh HPKE context. */
async function seal(key: GatewayKey, plaintext: Uint8Array): Promise<SealedRequest> {
  const header = concat([key.config.subarray(0, 3), new Uint8Array([0, 1, 0, 2])]);
  const info = concat([encoder.encode(Labels.CHUNKED_REQUEST), new Uint8Array([0]), header]);
  const publicKey = await suite.DeserializePublicKey(KeyConfig.parse(key.config).publicKey);
  const { encapsulatedSecret: enc, ctx } = await suite.SetupSender(publicKey, { info });
  const parts = [header, enc];
  for (let offset = 0; offset < plaintext.length; offset += Limits.MAX_CHUNK_SIZE) {
    const chunk = plaintext.subarray(offset, offset + Limits.MAX_CHUNK_SIZE);
    const final = offset + Limits.MAX_CHUNK_SIZE >= plaintext.length;
    parts.push(frameChunk(await ctx.Seal(chunk, final ? FINAL_AAD : NO_AAD), final));
  }
  const secret = await ctx.Export(encoder.encode(Labels.CHUNKED_RESPONSE), RESPONSE_NONCE_LEN);
  return { body: concat(parts), enc, secret };
}

/**
 * Open a chunked OHTTP response (§4) as it streams. Body bytes are released
 * only once the chunk carrying them authenticates, and the body ends only at
 * the final chunk: a stream cut short errors with `incomplete`. When `hold`
 * says so for the response's status and headers, the whole response is
 * authenticated before it is returned.
 */
export async function openResponse(
  secret: Uint8Array,
  enc: Uint8Array,
  body: ReadableStream<Uint8Array>,
  hold: (status: number, headers: Headers) => boolean,
): Promise<Response> {
  const reader = body.getReader();
  const events = authenticatedEvents(reader, secret, enc);
  let head: BHttpEvent | undefined;
  try {
    do {
      const next = await events.next();
      if (next.done) throw new OhttpError('invalid-response', 'the sealed response has no status');
      head = next.value;
    } while (head.type === 'informational');
  } catch (error) {
    void reader.cancel(error).catch(() => {});
    throw error;
  }
  if (head.type !== 'response-preamble') throw new OhttpError('invalid-response', 'the sealed message is not a response');
  const init = { status: head.status, headers: head.headers };
  if (NULL_BODY.has(head.status) || hold(head.status, head.headers)) {
    const content: Uint8Array[] = [];
    try {
      for await (const event of events) if (event.type === 'content') content.push(event.data);
    } catch (error) {
      void reader.cancel(error).catch(() => {});
      throw error;
    }
    return new Response(NULL_BODY.has(head.status) ? null : concat(content), init);
  }
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        for (;;) {
          const next = await events.next();
          if (next.done) return controller.close();
          if (next.value.type === 'content') return controller.enqueue(next.value.data);
        }
      } catch (error) {
        void reader.cancel(error).catch(() => {});
        throw error;
      }
    },
    async cancel(reason) {
      await reader.cancel(reason);
    },
  });
  return new Response(stream, init);
}

/** Binary HTTP events of the response, each released once its chunk authenticates. */
async function* authenticatedEvents(
  reader: ReadableStreamDefaultReader<Uint8Array>,
  secret: Uint8Array,
  enc: Uint8Array,
): AsyncGenerator<BHttpEvent> {
  let buffer: Uint8Array = new Uint8Array(0);
  let ended = false;
  const read = async () => {
    const next = await reader.read();
    if (next.done) ended = true;
    else buffer = buffer.length === 0 ? next.value : concat([buffer, next.value]);
  };
  while (buffer.length < RESPONSE_NONCE_LEN && !ended) await read();
  if (buffer.length < RESPONSE_NONCE_LEN) throw incomplete();
  const keys = await responseKeys(secret, enc, buffer.subarray(0, RESPONSE_NONCE_LEN));
  buffer = buffer.subarray(RESPONSE_NONCE_LEN);
  const bhttp = new BHttpStreamDecoder();
  for (let counter = 0; ; ) {
    let chunk;
    try {
      chunk = parseFramedChunk(buffer, { endOfStream: ended });
    } catch {
      throw ended ? incomplete() : new OhttpError('invalid-response', 'malformed response chunk');
    }
    if (chunk === undefined) {
      await read();
      continue;
    }
    buffer = buffer.subarray(chunk.bytesConsumed);
    const plaintext = await openChunk(keys, counter++, chunk.ciphertext, chunk.isFinal);
    try {
      yield* bhttp.push(plaintext);
      if (chunk.isFinal) return yield* bhttp.end();
    } catch (error) {
      if (error instanceof OhttpError) throw error;
      throw new OhttpError('invalid-response', 'the sealed response is not valid Binary HTTP');
    }
  }
}

function incomplete(): OhttpError {
  return new OhttpError('incomplete', 'the response ended before its final chunk');
}

interface ResponseKeys {
  key: Uint8Array;
  nonce: Uint8Array;
}

/** RFC 9458 §4.4: key and base nonce from the response secret, `enc`, and the response nonce. */
async function responseKeys(secret: Uint8Array, enc: Uint8Array, responseNonce: Uint8Array): Promise<ResponseKeys> {
  const prk = await kdf.Extract(concat([enc, responseNonce]), secret);
  return {
    key: await kdf.Expand(prk, encoder.encode('key'), aead.Nk),
    nonce: await kdf.Expand(prk, encoder.encode('nonce'), aead.Nn),
  };
}

/**
 * Open the `counter`th chunk: its nonce is the base nonce XOR the counter. An
 * empty non-final chunk counts as a decryption error (chunked OHTTP §6, §6.2).
 */
async function openChunk(keys: ResponseKeys, counter: number, ciphertext: Uint8Array, final: boolean): Promise<Uint8Array> {
  const nonce = keys.nonce.slice();
  for (let i = nonce.length - 1, c = counter; c > 0; i--, c = Math.floor(c / 256)) {
    nonce[i] = (nonce[i] ?? 0) ^ (c & 0xff);
  }
  const plaintext = await aead.Open(keys.key, nonce, final ? FINAL_AAD : NO_AAD, ciphertext).catch(() => undefined);
  if (plaintext === undefined || (!final && plaintext.length === 0)) {
    throw new OhttpError('invalid-response', 'a response chunk failed authentication');
  }
  return plaintext;
}

/**
 * The chunked response inside a relay's event stream (§5.2): the decoded
 * `chunk` of each event, in order. Comment lines are keep-alives.
 */
export function relayChunks(): TransformStream<Uint8Array, Uint8Array> {
  const decoder = new TextDecoder();
  let text = '';
  let data: string[] = [];
  const line = (value: string, controller: TransformStreamDefaultController<Uint8Array>) => {
    if (value === '') {
      if (data.length > 0) controller.enqueue(eventChunk(data.join('\n')));
      data = [];
    } else if (value.startsWith('data:')) {
      data.push(value.slice(5).replace(/^ /, ''));
    } else if (!value.startsWith(':')) {
      throw new OhttpError('relay', 'unexpected line in the relay event stream');
    }
  };
  return new TransformStream({
    transform(bytes, controller) {
      text += decoder.decode(bytes, { stream: true });
      const lines = text.split('\n');
      text = lines.pop() ?? '';
      for (const value of lines) line(value.replace(/\r$/, ''), controller);
    },
    // An event cut off before its blank line is dropped (flush does nothing),
    // so the chunked response ends early and fails as incomplete.
  });
}

function eventChunk(data: string): Uint8Array {
  let event: unknown;
  try {
    event = JSON.parse(data);
  } catch {
    throw new OhttpError('relay', 'a relay event is not JSON');
  }
  const chunk = (event as { chunk?: unknown } | null)?.chunk;
  if (typeof chunk !== 'string') throw new OhttpError('relay', 'a relay event has no chunk');
  try {
    return fromBase64(chunk);
  } catch {
    throw new OhttpError('relay', 'a relay event chunk is not base64');
  }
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
