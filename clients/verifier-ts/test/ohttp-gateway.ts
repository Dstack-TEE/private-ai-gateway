/**
 * An in-process OHTTP gateway for tests, built on ohttp-ts's server so the
 * client's own sealing and opening are checked against another implementation.
 */

import { AEAD_AES_256_GCM, CipherSuite, KDF_HKDF_SHA256 } from 'hpke';
import { KEM_MLKEM768_X25519 } from '@panva/hpke-noble';
import { BHttpResponseStreamEncoder, BHttpStreamDecoder } from 'bhttp-ts';
import { ChunkedOHTTPServer, KeyConfig, frameChunk, parseFramedChunk } from 'ohttp-ts';
import type { ChunkedServerResponseContext, KeyConfigWithPrivate, ResponseCrypto } from 'ohttp-ts';
import { computeKeysetDigest, computeReportData, toBase64, toHex, verifyReportBinding } from '../src/index.js';
import type { AttestationReport, WorkloadKeyset } from '../src/index.js';
import { OHTTP_KEY_ALGO } from '../src/ohttp.js';
import type { OhttpAttestationOptions } from '../src/ohttp.js';
import { concat } from '../src/ohttp/wire.js';

const SUITE = new CipherSuite(KEM_MLKEM768_X25519, KDF_HKDF_SHA256, AEAD_AES_256_GCM);
export const GATEWAY = 'https://api.example.com';
const enc = new TextEncoder();

export interface Inner {
  method: string;
  authority: string;
  path: string;
  headers: Headers;
  body: Uint8Array;
  /** Outer request headers. */
  outer: Headers;
}

export interface Reply {
  status?: number;
  headers?: Record<string, string>;
  /** Body pieces; each is sealed as its own chunk. */
  body?: Array<string | Uint8Array>;
  /** Leave out the final chunk. */
  cut?: boolean;
  /** Seal an empty non-final chunk before the response. */
  empty?: boolean;
  /** Resolves before each body piece is sent. */
  gate?: () => Promise<void>;
}

/** Binding-only verification: quotes cannot verify locally. */
export const bindingOnly: OhttpAttestationOptions = {
  async verify(report, nonce) {
    const result = await verifyReportBinding(report, nonce);
    if (!result.ok || !result.keyset) throw new Error('report binding failed');
    return result.keyset;
  },
};

export class MockGateway {
  /** The keys the gateway decrypts with; the first is served. */
  keys: KeyConfigWithPrivate[] = [];
  /** Keys the attested keyset lists; defaults to `keys`. */
  listed: KeyConfigWithPrivate[] | undefined;
  /** The gateway clock. */
  now: () => number = () => Date.now();
  /** Answers each decrypted API request. */
  handler: (inner: Inner) => Reply | Promise<Reply> = () => ({ body: ['{}'], headers: { 'content-type': 'application/json' } });
  /** Plain answer to the next POST, instead of decrypting it. */
  refuse: Response | undefined;
  /** Every decrypted request, including attestation requests. */
  readonly seen: Inner[] = [];

  static async create(seed = 5, keyId = 0x2a): Promise<MockGateway> {
    const gateway = new MockGateway();
    gateway.keys = [await deriveKey(seed, keyId)];
    return gateway;
  }

  apiRequests(): Inner[] {
    return this.seen.filter((inner) => !inner.path.startsWith('/v1/aci/attestation'));
  }

  readonly fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request = new Request(input, init);
    if (new URL(request.url).pathname !== '/.well-known/ohttp-gateway') return new Response(null, { status: 404 });
    if (request.method === 'GET') {
      const [served] = this.keys;
      return new Response(KeyConfig.serializeMultiple(served ? [served] : []), {
        headers: { 'content-type': 'application/ohttp-keys' },
      });
    }
    const sealed = new Uint8Array(await request.arrayBuffer());
    const refuse = this.refuse;
    this.refuse = undefined;
    if (refuse) return refuse;
    const key = this.keys.find((k) => k.keyId === sealed[0]);
    if (!key) return keyProblem();
    const blank = { on: false };
    const server = new ChunkedOHTTPServer([key], { responseCrypto: blanking(blank) });
    const context = await server.createRequestContext(sealed);
    const parts: Uint8Array[] = [];
    for (let rest = sealed.subarray(context.bytesConsumed); ; ) {
      const chunk = parseFramedChunk(rest, { endOfStream: true });
      if (!chunk) throw new Error('truncated request');
      parts.push(chunk.isFinal ? await context.openFinalChunk(chunk.ciphertext) : await context.openChunk(chunk.ciphertext));
      rest = rest.subarray(chunk.bytesConsumed);
      if (chunk.isFinal) break;
    }
    const inner = decodeRequest(concat(parts), request.headers);
    this.seen.push(inner);
    const reply = await this.reply(inner);
    const response = await context.createResponseContext();
    const pieces = sealPieces(response, reply, blank);
    if (request.headers.has('authorization')) return relayEvents(pieces, reply.status ?? 200);
    return new Response(byteStream(pieces), {
      headers: { 'content-type': 'message/ohttp-chunked-res', incremental: '?1' },
    });
  };

  private async reply(inner: Inner): Promise<Reply> {
    const date = Date.parse(inner.headers.get('date') ?? '');
    const now = this.now();
    if (Number.isNaN(date) || Math.abs(now - date) > 300_000) {
      return {
        status: 400,
        headers: { 'content-type': 'application/problem+json', date: new Date(now).toUTCString() },
        body: [JSON.stringify({ type: 'https://iana.org/assignments/http-problem-types#date' })],
      };
    }
    if (inner.path.startsWith('/v1/aci/attestation?nonce=')) {
      const nonce = inner.path.slice('/v1/aci/attestation?nonce='.length);
      return { headers: { 'content-type': 'application/json' }, body: [JSON.stringify(await this.report(nonce))] };
    }
    return this.handler(inner);
  }

  async report(nonce: string): Promise<AttestationReport> {
    const keyset: WorkloadKeyset = {
      not_after: Math.floor(Date.now() / 1000) + 3600,
      receipt_signing_keys: [],
      e2ee_public_keys: (this.listed ?? this.keys).map((key, i) => ({
        key_id: `ohttp-${i}`,
        algo: OHTTP_KEY_ALGO,
        public_key: toHex(KeyConfig.serialize(key)),
      })),
    };
    const digest = await computeKeysetDigest(keyset);
    return {
      api_version: 'aci/1',
      workload_keyset_digest: digest,
      attestation: {
        tee_type: 'tdx',
        workload_keyset: keyset,
        report_data: await computeReportData(digest, nonce),
        source_provenance: { repo_url: 'https://example.com/repo', repo_commit: '0'.repeat(40) },
        evidence: {},
      },
      service_capabilities: { supported_e2ee_versions: ['3'] },
    } as AttestationReport;
  }
}

/** The plain `ohttp-key` problem (§4.3). */
export function keyProblem(): Response {
  return new Response(JSON.stringify({ type: 'https://iana.org/assignments/http-problem-types#ohttp-key' }), {
    status: 400,
    headers: { 'content-type': 'application/problem+json' },
  });
}

export function deriveKey(seed: number, keyId: number): Promise<KeyConfigWithPrivate> {
  return KeyConfig.derive(SUITE, new Uint8Array(32).fill(seed), keyId);
}

function decodeRequest(bhttp: Uint8Array, outer: Headers): Inner {
  const decoder = new BHttpStreamDecoder();
  const events = [...decoder.push(bhttp), ...decoder.end()];
  const head = events.find((event) => event.type === 'request-preamble');
  if (!head || head.type !== 'request-preamble') throw new Error('not a request');
  const body = concat(events.flatMap((event) => (event.type === 'content' ? [event.data] : [])));
  return { method: head.method, authority: head.authority, path: head.path, headers: head.headers, body, outer };
}

/**
 * AES-256-GCM that seals an empty plaintext while `blank.on` is set, since
 * ohttp-ts refuses to seal an empty non-final chunk itself.
 */
function blanking(blank: { on: boolean }): ResponseCrypto {
  return {
    aead: () => {
      const aead = AEAD_AES_256_GCM();
      return { ...aead, Seal: (key, nonce, aad, pt) => aead.Seal(key, nonce, aad, blank.on ? new Uint8Array(0) : pt) };
    },
  };
}

/** The response nonce, then one sealed chunk per piece, as the gateway sends them. */
async function* sealPieces(
  context: ChunkedServerResponseContext,
  reply: Reply,
  blank: { on: boolean },
): AsyncGenerator<{ bytes: Uint8Array; final?: boolean }> {
  const bhttp = new BHttpResponseStreamEncoder();
  const plain = [bhttp.encodePreamble(reply.status ?? 200, new Headers(reply.headers ?? {}))];
  for (const piece of reply.body ?? []) plain.push(bhttp.encodeContentChunk(typeof piece === 'string' ? enc.encode(piece) : piece));
  plain.push(bhttp.encodeEnd());
  const chunks: Uint8Array[] = [];
  if (reply.empty) {
    blank.on = true;
    chunks.push(frameChunk(await context.sealChunk(new Uint8Array(1)), false));
    blank.on = false;
  }
  for (const part of plain) chunks.push(frameChunk(await context.sealChunk(part), false));
  yield { bytes: context.responseNonce };
  for (const [i, chunk] of chunks.entries()) {
    if (reply.gate && i > 1) await reply.gate();
    yield { bytes: chunk };
  }
  if (!reply.cut) yield { bytes: frameChunk(await context.sealFinalChunk(new Uint8Array(0)), true), final: true };
}

function byteStream(pieces: AsyncGenerator<{ bytes: Uint8Array }>): ReadableStream<Uint8Array> {
  return new ReadableStream({
    async pull(controller) {
      const next = await pieces.next();
      if (next.done) controller.close();
      else controller.enqueue(next.value.bytes);
    },
  });
}

/** The §5.2 event stream: one event per chunk, the nonce on the first, `final` on the last. */
function relayEvents(pieces: AsyncGenerator<{ bytes: Uint8Array; final?: boolean }>, status: number): Response {
  let nonce: Uint8Array | undefined;
  let first = true;
  const stream = new ReadableStream<Uint8Array>({
    async pull(controller) {
      const next = await pieces.next();
      if (next.done) return controller.close();
      const { bytes, final } = next.value;
      if (nonce === undefined) {
        nonce = bytes;
        controller.enqueue(enc.encode(': keep-alive\n\n'));
        return;
      }
      const event: Record<string, unknown> = { chunk: toBase64(first ? concat([nonce, bytes]) : bytes) };
      if (first) Object.assign(event, { status, request_id: 'req-1' });
      if (final) event.final = true;
      first = false;
      controller.enqueue(enc.encode(`data: ${JSON.stringify(event)}\n\n`));
    },
  });
  return new Response(stream, { headers: { 'content-type': 'text/event-stream' } });
}
