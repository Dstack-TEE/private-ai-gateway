/**
 * OHTTP E2EE (E2EE v3) client (spec/ohttp-e2ee.md): a `fetch` that seals
 * every request to the attested gateway key and opens the sealed response.
 */

import { DEFAULT_ARTIFACT_TIMEOUT_MS, readAciJson } from '../attestation-http.js';
import { fromHex, toHex } from '../crypto.js';
import { reportTranscript, type ReportTranscript } from '../transcript.js';
import type { AttestationReport, WorkloadKeyset } from '../types.js';
import { OHTTP_KEY_ALGO } from './algo.js';
import { OhttpError } from './errors.js';
import {
  concat,
  gatewayKey,
  openResponse,
  parseKeyList,
  relayChunks,
  sealAttestationRequest,
  sealRequest,
  type GatewayKey,
  type InnerRequest,
  type SealedRequest,
} from './wire.js';

const GATEWAY_PATH = '/.well-known/ohttp-gateway';
const CHUNKED_REQUEST = 'message/ohttp-chunked-req';
const CHUNKED_RESPONSE = 'message/ohttp-chunked-res';
const KEYS = 'application/ohttp-keys';
const EVENT_STREAM = 'text/event-stream';
const PROBLEM_JSON = 'application/problem+json';
const KEY_PROBLEM = 'https://iana.org/assignments/http-problem-types#ohttp-key';
const DATE_PROBLEM = 'https://iana.org/assignments/http-problem-types#date';
/** The 300-second window plus one second for rounding (§7). */
const CLOCK_BEHIND_MS = 301_000;
const MAX_PLAIN_BYTES = 64 * 1024;
/** Fields the gateway ignores or refuses inside the seal (§3.2). */
const DROPPED_HEADERS = [
  'connection',
  'keep-alive',
  'proxy-connection',
  'te',
  'transfer-encoding',
  'upgrade',
  'content-length',
  'host',
  'date',
  'x-client-pub-key',
  'x-model-pub-key',
  'x-signing-algo',
];
/** Inference endpoints a relay's API key reaches (§3.3). */
const RELAY_PATHS = new Set([
  '/v1/chat/completions',
  '/v1/completions',
  '/v1/responses',
  '/v1/messages',
  '/v1/systemone',
  '/v1/embeddings',
  '/v1/rerank',
  '/v1/images/generations',
  '/v1/images/edits',
  '/v1/audio/speech',
  '/v1/audio/transcriptions',
]);
/** Endpoints with a prompt cache to partition (docs/prefix-cache-isolation.md). */
const CACHE_SALT_PATHS = new Set(['/v1/chat/completions', '/v1/completions', '/v1/responses', '/v1/messages']);

type FetchLike = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

/** How the gateway's attestation report is verified (ACI §9.1). */
export interface OhttpAttestationOptions {
  /** Reviewed RTMR3-bound compose hashes. Required by the default verification. */
  acceptedComposeHashes?: readonly string[];
  /** PCCS base URL for quote collateral; defaults to the Phala PCCS. */
  pccsUrl?: string;
  /**
   * Replace the default verification. Return the keyset the report attests
   * for `nonce`, or throw. The key is confirmed only if that keyset lists it.
   */
  verify?: (report: AttestationReport, nonce: string) => Promise<WorkloadKeyset>;
}

/** A relay that serves `/.well-known/ohttp-gateway` on its own origin. */
export interface OhttpRelayOptions {
  /** The relay's origin, e.g. `https://relay.example`. */
  origin: string;
  /**
   * The relay pays with its own API key (§5). The request's `Authorization`
   * then goes to the relay, outside the seal, as the user's relay credential.
   */
  holdsApiKey?: boolean;
}

export interface OhttpFetchOptions {
  /** The attested service's origin, e.g. `https://api.example.com`. */
  gateway: string;
  attestation: OhttpAttestationOptions;
  relay?: OhttpRelayOptions;
  /** Hex key configuration to use instead of fetching one. It is still confirmed. */
  keyConfig?: string;
  /** `cache_salt` behind a relay that holds the API key; random per client by default. */
  cacheSalt?: string;
  /**
   * Return each response only once it has authenticated in full. By default
   * a streamed body is released chunk by chunk, and a cut stream errors at
   * its end, so do not act on a partial body, such as a tool call, before
   * the stream completes.
   */
  holdUntilFinal?: boolean;
  /** The underlying `fetch`. Defaults to `globalThis.fetch`. */
  fetch?: FetchLike;
}

/** The confirmed gateway key, for display or audit. */
export interface ConfirmedGatewayKey {
  /** Hex key configuration, as `workload_keyset.e2ee_public_keys` lists it. */
  keyConfig: string;
  keyset: WorkloadKeyset;
  /** The §9.1 transcript, unless `attestation.verify` replaced it. */
  transcript?: ReportTranscript;
}

export interface OhttpClient {
  /** Seals each request to the gateway origin; throws for any other origin. */
  fetch: FetchLike;
  /** Confirm the gateway key now rather than on the first request. */
  confirm(): Promise<ConfirmedGatewayKey>;
}

/** Sends sealed requests to the gateway, directly or through the relay. */
interface Channel {
  authority: string;
  fetchKeys(signal: AbortSignal): Promise<GatewayKey[]>;
  post(sealed: SealedRequest, headers: Headers, init: RequestInit, hold: Hold): Promise<Response | 'ohttp-key'>;
}

type Hold = (status: number, headers: Headers) => boolean;

/**
 * A gateway key confirmed through attestation (§2.2). Only
 * {@link ConfirmedKey.confirm} creates one, and only a confirmed key seals
 * an API request.
 */
export class ConfirmedKey {
  private constructor(
    readonly key: GatewayKey,
    readonly keyset: WorkloadKeyset,
    readonly transcript: ReportTranscript | undefined,
  ) {}

  /** Whether the confirmed keyset lists the key configuration `hex`. */
  lists(hex: string): boolean {
    const entries = Array.isArray(this.keyset.e2ee_public_keys) ? this.keyset.e2ee_public_keys : [];
    return entries.some((entry) => entry?.algo === OHTTP_KEY_ALGO && entry.public_key.toLowerCase() === hex);
  }

  /**
   * Seal the attestation request to `key` with no credential, verify the
   * report for its nonce, and accept the key only if the report lists it.
   */
  static async confirm(
    channel: Channel,
    key: GatewayKey,
    options: OhttpAttestationOptions,
    signal: AbortSignal,
  ): Promise<ConfirmedKey> {
    const nonce = toHex(globalThis.crypto.getRandomValues(new Uint8Array(32)));
    const headers = new Headers({ 'content-type': CHUNKED_REQUEST, incremental: '?1' });
    const response = await send(
      channel,
      (date) => sealAttestationRequest(key, channel.authority, nonce, date),
      headers,
      { signal },
      () => true,
      // Not the client's clock: an answer under an unconfirmed key must not set it.
      { offsetMs: 0 },
    );
    if (response === 'ohttp-key') throw new OhttpError('ohttp-key', 'the gateway refused the key it lists');
    if (response.status !== 200) {
      throw new OhttpError('attestation', `the attestation request failed: HTTP ${response.status}`);
    }
    const report = (await readAciJson(response)) as AttestationReport;
    let keyset: WorkloadKeyset | undefined;
    let transcript: ReportTranscript | undefined;
    if (options.verify) {
      keyset = await options.verify(report, nonce);
    } else {
      transcript = await reportTranscript(report, nonce, {
        ...(options.acceptedComposeHashes ? { acceptedComposeHashes: options.acceptedComposeHashes } : {}),
        ...(options.pccsUrl ? { pccsUrl: options.pccsUrl } : {}),
        channel: { e2ee: OHTTP_KEY_ALGO, publicKey: key.hex },
        online: true,
      });
      const passed = (id: string) => transcript?.lines.some((line) => line.id === id && line.status === 'pass');
      if (!transcript.verdict.verified || !['id-2', 'id-4', 'id-6'].every(passed)) {
        throw new OhttpError('attestation', `the gateway key is not confirmed: ${transcript.verdict.line}`);
      }
      keyset = transcript.verification.keyset;
    }
    if (!keyset) throw new OhttpError('attestation', 'the report verified no keyset');
    const confirmed = new ConfirmedKey(key, keyset, transcript);
    if (!confirmed.lists(key.hex)) {
      throw new OhttpError('attestation', 'the verified keyset does not list the gateway key');
    }
    if (!(typeof keyset.not_after === 'number' && keyset.not_after * 1000 > Date.now())) {
      throw new OhttpError('attestation', 'the verified keyset has expired');
    }
    return confirmed;
  }
}

/**
 * A client for an attested service's OHTTP gateway. Pass `fetch` to an
 * OpenAI-compatible SDK. The gateway key is confirmed through attestation
 * before anything sensitive is sealed to it, and is cached until the
 * keyset's `not_after`. There is no fallback to E2EE v2, v1, or plaintext.
 */
export function createOhttpFetch(options: OhttpFetchOptions): OhttpClient {
  const baseFetch: FetchLike = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  const gateway = new URL(options.gateway);
  const relay = options.relay;
  const target = `${relay ? new URL(relay.origin).origin : gateway.origin}${GATEWAY_PATH}`;
  const cacheSalt = options.cacheSalt ?? toHex(globalThis.crypto.getRandomValues(new Uint8Array(16)));
  const channel: Channel = {
    authority: gateway.host,
    async fetchKeys(signal) {
      const response = await baseFetch(target, { signal, credentials: 'omit', referrerPolicy: 'no-referrer', redirect: 'error' });
      if (response.status !== 200 || mediaType(response.headers) !== KEYS) {
        void response.body?.cancel().catch(() => {});
        throw new OhttpError(relay ? 'relay' : 'ohttp-key', `the key configuration fetch failed: HTTP ${response.status}`);
      }
      return parseKeyList(await boundedBytes(response));
    },
    post: (sealed, headers, init, hold) => post(baseFetch, target, relay, sealed, headers, init, hold),
  };

  const clock: Clock = { offsetMs: 0 };
  let current: Promise<ConfirmedKey> | undefined;
  const confirmNew = (): Promise<ConfirmedKey> => {
    const pending = (async () => {
      // Shared by every waiting request, so bounded by its own timeout rather than one caller's signal.
      const signal = AbortSignal.timeout(DEFAULT_ARTIFACT_TIMEOUT_MS);
      const keys = options.keyConfig ? [gatewayKey(fromHex(options.keyConfig))] : await channel.fetchKeys(signal);
      const key = keys[0];
      if (!key) throw new OhttpError('ohttp-key', 'the gateway lists no X-Wing key configuration');
      return ConfirmedKey.confirm(channel, key, options.attestation, signal);
    })();
    current = pending;
    pending.catch(() => {
      if (current === pending) current = undefined;
    });
    return pending;
  };
  const confirmed = async (): Promise<ConfirmedKey> => {
    const key = await (current ?? confirmNew());
    return key.keyset.not_after * 1000 > Date.now() ? key : confirmNew();
  };
  // After an `ohttp-key` problem: confirm again, unless another request already has.
  const reconfirm = async (stale: ConfirmedKey): Promise<ConfirmedKey> => {
    const pending = current;
    const latest = pending ? await pending.catch(() => undefined) : undefined;
    return latest && latest !== stale ? latest : confirmNew();
  };

  const ohttpFetch: FetchLike = async (input, init) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.origin !== gateway.origin) {
      throw new OhttpError('unsupported-request', `${url.origin} is not the gateway ${gateway.origin}`);
    }
    const prepared = await prepare(request, url, gateway.host, relay?.holdsApiKey === true, cacheSalt);
    const outerInit: RequestInit = { ...init, signal: request.signal };
    const hold: Hold = (status, headers) =>
      options.holdUntilFinal === true || (status === 400 && mediaType(headers) === PROBLEM_JSON);
    let key = await confirmed();
    for (let keyRetried = false; ; keyRetried = true) {
      const sealingKey = key;
      const response = await send(
        channel,
        (date) => {
          const headers = new Headers(prepared.inner.headers);
          headers.set('date', date);
          return sealRequest(sealingKey, { ...prepared.inner, headers });
        },
        prepared.outer,
        outerInit,
        hold,
        clock,
      );
      if (response !== 'ohttp-key') return response;
      // §7: the problem is unsealed, so anyone on the path can forge it to have a
      // held-back request run twice: resend only if the key is really gone.
      if (keyRetried) throw new OhttpError('ohttp-key', 'the gateway refused the request key twice');
      key = await reconfirm(key);
      if (key.lists(sealingKey.key.hex)) {
        throw new OhttpError('ohttp-key', 'the gateway refused a key its attested keyset still lists; the request may still run, so it was not resent');
      }
    }
  };

  return {
    fetch: ohttpFetch,
    async confirm() {
      const key = await confirmed();
      return {
        keyConfig: key.key.hex,
        keyset: key.keyset,
        ...(key.transcript ? { transcript: key.transcript } : {}),
      };
    },
  };
}

/** Clock offset to the gateway, learned from its authenticated `date` problem. */
interface Clock {
  offsetMs: number;
}

/**
 * Seal and post a request, applying the §7 date rule: re-seal once with the
 * gateway's `Date` only if it is more than 301 seconds ahead of the request's
 * own `Date` plus the time elapsed since sending it. Otherwise the request may
 * have run, or may still run, so it fails without a resend.
 */
async function send(
  channel: Channel,
  seal: (date: string) => Promise<SealedRequest>,
  headers: Headers,
  init: RequestInit,
  hold: Hold,
  clock: Clock,
): Promise<Response | 'ohttp-key'> {
  for (let dateRetried = false; ; dateRetried = true) {
    const sentMs = Math.floor((Date.now() + clock.offsetMs) / 1000) * 1000;
    const sealed = await seal(new Date(sentMs).toUTCString());
    const started = performance.now();
    const response = await channel.post(sealed, headers, init, hold);
    if (response === 'ohttp-key' || !(await isDateProblem(response))) return response;
    const serverMs = Date.parse(response.headers.get('date') ?? '');
    if (Number.isNaN(serverMs)) throw new OhttpError('date', 'the date problem carries no readable Date');
    clock.offsetMs = serverMs - Date.now();
    const clientMs = sentMs + (performance.now() - started);
    if (dateRetried || serverMs - clientMs <= CLOCK_BEHIND_MS) {
      throw new OhttpError('date', 'the gateway refused the request Date; the request may still run, so it was not resent');
    }
  }
}

async function isDateProblem(response: Response): Promise<boolean> {
  if (response.status !== 400 || mediaType(response.headers) !== PROBLEM_JSON) return false;
  return problemType(await response.clone().text()) === DATE_PROBLEM;
}

/** Post one sealed request and open its response; plain refusals (§4.3) throw. */
async function post(
  baseFetch: FetchLike,
  target: string,
  relay: OhttpRelayOptions | undefined,
  sealed: SealedRequest,
  headers: Headers,
  init: RequestInit,
  hold: Hold,
): Promise<Response | 'ohttp-key'> {
  const response = await baseFetch(target, {
    ...init,
    method: 'POST',
    headers,
    body: sealed.body as BufferSource,
    credentials: 'omit',
    referrerPolicy: 'no-referrer',
    redirect: 'error',
  });
  const type = mediaType(response.headers);
  if (response.status === 200 && response.body !== null) {
    if (type === CHUNKED_RESPONSE) return openResponse(sealed.secret, sealed.enc, response.body, hold);
    if (type === EVENT_STREAM && relay?.holdsApiKey) {
      return openResponse(sealed.secret, sealed.enc, response.body.pipeThrough(relayChunks()), hold);
    }
  }
  const text = new TextDecoder().decode(await boundedBytes(response));
  const status = response.status;
  if (status === 400) {
    if (type === PROBLEM_JSON && problemType(text) === KEY_PROBLEM) return 'ohttp-key';
    throw new OhttpError('not-decrypted', 'the gateway could not decrypt the request', status);
  }
  if (status === 413) throw new OhttpError('too-large', 'the sealed request is too large', status);
  if (status === 415) throw new OhttpError('media-type', 'the gateway refused the request media type', status);
  const where = relay ? 'relay' : 'gateway';
  throw new OhttpError(relay ? 'relay' : 'invalid-response', `the ${where} answered HTTP ${status} ${type}`, status);
}

interface Prepared {
  inner: InnerRequest;
  /** Outer request headers. */
  outer: Headers;
}

/** The API request as fields, and the outer headers that carry it (§3, §5.1). */
async function prepare(
  request: Request,
  url: URL,
  authority: string,
  relayHoldsKey: boolean,
  cacheSalt: string,
): Promise<Prepared> {
  let body: Uint8Array = new Uint8Array(await request.arrayBuffer());
  const headers = new Headers(request.headers);
  for (const name of DROPPED_HEADERS) headers.delete(name);
  for (const name of Array.from(headers.keys()).filter((n) => n.startsWith('x-e2ee-'))) headers.delete(name);
  const outer = new Headers({ 'content-type': CHUNKED_REQUEST, incremental: '?1' });
  if (relayHoldsKey) {
    const credential = headers.get('authorization');
    headers.delete('authorization');
    const path = url.pathname;
    if (request.method === 'POST' && url.search === '' && RELAY_PATHS.has(path)) {
      const fields = await modelOf(body, headers.get('content-type'));
      if (CACHE_SALT_PATHS.has(path) && fields.json && fields.json.cache_salt === undefined) {
        body = withCacheSalt(body, cacheSalt);
      }
      if (credential !== null) outer.set('authorization', credential);
      outer.set('e2ee-model', fields.model);
      outer.set('e2ee-path', path);
    }
  }
  const inner = { method: request.method, authority, path: url.pathname + url.search, headers, body };
  return { inner, outer };
}

/** The `model` a relay header names: the JSON member or the multipart field (§5.1). */
async function modelOf(
  body: Uint8Array,
  contentType: string | null,
): Promise<{ model: string; json?: Record<string, unknown> }> {
  const type = contentType?.split(';')[0]?.trim().toLowerCase();
  let model: unknown;
  let json: Record<string, unknown> | undefined;
  if (type === 'application/json') {
    try {
      json = JSON.parse(new TextDecoder().decode(body)) as Record<string, unknown>;
    } catch {
      throw new OhttpError('unsupported-request', 'the request body is not JSON');
    }
    model = json?.model;
  } else if (type === 'multipart/form-data' && contentType) {
    const form = await new Response(body as BufferSource, { headers: { 'content-type': contentType } }).formData();
    model = form.get('model');
  }
  if (typeof model !== 'string') {
    throw new OhttpError('unsupported-request', 'a relay that holds the API key needs the request\'s "model"');
  }
  return json ? { model, json } : { model };
}

/**
 * Add `cache_salt` as the first member of a JSON object that has a `model`,
 * leaving every other byte as sent: only whitespace precedes its `{`.
 */
function withCacheSalt(body: Uint8Array, salt: string): Uint8Array {
  const open = body.indexOf(0x7b) + 1;
  return concat([body.subarray(0, open), new TextEncoder().encode(`"cache_salt":${JSON.stringify(salt)},`), body.subarray(open)]);
}

function problemType(text: string): unknown {
  try {
    return (JSON.parse(text) as { type?: unknown }).type;
  } catch {
    return undefined;
  }
}

function mediaType(headers: Headers): string {
  return (headers.get('content-type') ?? '').split(';')[0]?.trim().toLowerCase() ?? '';
}

/** A plain (unsealed) body, read up to 64 KiB. */
async function boundedBytes(response: Response): Promise<Uint8Array> {
  const reader = response.body?.getReader();
  const parts: Uint8Array[] = [];
  let size = 0;
  while (reader) {
    const next = await reader.read();
    if (next.done) break;
    size += next.value.length;
    if (size > MAX_PLAIN_BYTES) {
      void reader.cancel().catch(() => {});
      throw new OhttpError('invalid-response', 'an unsealed response body is too large', response.status);
    }
    parts.push(next.value);
  }
  return concat(parts);
}
