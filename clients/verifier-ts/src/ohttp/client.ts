/**
 * OHTTP E2EE (E2EE v3) client (spec/ohttp-e2ee.md): a `fetch` that seals
 * every request to the attested gateway key and opens the sealed response.
 */

import { DEFAULT_ARTIFACT_TIMEOUT_MS, readAciJson } from '../attestation-http.js';
import { toHex } from '../crypto.js';
import { reportTranscript, type ReportTranscript } from '../transcript.js';
import { validateAcceptedReleases, type GatewayMeasurements } from '../release.js';
import type { AttestationReport, WorkloadKeyset } from '../types.js';
import { OHTTP_KEY_ALGO } from './algo.js';
import { OhttpError } from './errors.js';
import { concat, gatewayKey, openResponse, relayChunks, seal, type GatewayKey, type InnerRequest } from './wire.js';

const GATEWAY_PATH = '/.well-known/ohttp-gateway';
/** Nothing that identifies the user travels with the outer request. */
const OUTER_INIT = { credentials: 'omit', referrerPolicy: 'no-referrer', redirect: 'error' } as const;
const PROBLEM_JSON = 'application/problem+json';
const KEY_PROBLEM = 'https://iana.org/assignments/http-problem-types#ohttp-key';
const DATE_PROBLEM = 'https://iana.org/assignments/http-problem-types#date';
/** The 300-second window plus one second for rounding (§7). */
const CLOCK_BEHIND_MS = 301_000;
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
  /**
   * `measurements.json` objects of the reviewed releases this client accepts.
   * The compose hash, boot measurements, OS image, VM shape, app ID, KMS CA key,
   * and TLS keys must all match one release. A `sealed-service-measurements/v1`
   * release has no TLS keys and matches only a keyset without any. When set with
   * `acceptedComposeHashes`, both must accept the report.
   */
  acceptedReleases?: readonly GatewayMeasurements[];
  /**
   * Reviewed RTMR3-bound compose hashes of the gateway releases you accept.
   * This does not prove which OS image runs, so use `acceptedReleases` to rely
   * on the result. One of the two is required to confirm a key.
   */
  acceptedComposeHashes?: readonly string[];
  relay?: OhttpRelayOptions;
  /** The underlying `fetch`. Defaults to `globalThis.fetch`. */
  fetch?: FetchLike;
}

/** The confirmed gateway key, for display or audit. */
export interface ConfirmedGatewayKey {
  /** Hex key configuration, as `workload_keyset.e2ee_public_keys` lists it. */
  keyConfig: string;
  keyset: WorkloadKeyset;
  transcript: ReportTranscript;
}

export interface OhttpClient {
  /** Seals each request to the gateway origin; throws for any other origin. */
  fetch: FetchLike;
  /** Confirm the gateway key now rather than on the first request. */
  confirm(): Promise<ConfirmedGatewayKey>;
}

/** Whether a transcript confirms the key it was run for. */
export type Accept = (transcript: ReportTranscript) => boolean;

const passed = (transcript: ReportTranscript, id: string) =>
  transcript.lines.some((line) => line.id === id && line.status === 'pass');

/**
 * A client for an attested service's OHTTP gateway. Pass `fetch` to an
 * OpenAI-compatible SDK. The gateway key is confirmed through attestation
 * before anything sensitive is sealed to it, and is used until the keyset's
 * `not_after`. There is no fallback to E2EE v2, v1, or plaintext.
 */
export function createOhttpFetch(options: OhttpFetchOptions): OhttpClient {
  // VERIFIED, with a fresh binding (id-2), an accepted release (id-4), and the key in the keyset (id-6).
  return ohttpClient(options, (t) => t.verdict.verified && ['id-2', 'id-4', 'id-6'].every((id) => passed(t, id)));
}

/** {@link createOhttpFetch} with its own rule for which transcripts confirm a key. */
export function ohttpClient(options: OhttpFetchOptions, accept: Accept): OhttpClient {
  if (options.acceptedReleases !== undefined) validateAcceptedReleases(options.acceptedReleases);
  const baseFetch: FetchLike = options.fetch ?? ((input, init) => globalThis.fetch(input, init));
  const gateway = new URL(options.gateway);
  const relay = options.relay;
  const target = `${relay ? new URL(relay.origin).origin : gateway.origin}${GATEWAY_PATH}`;
  const cacheSalt = toHex(globalThis.crypto.getRandomValues(new Uint8Array(16)));
  /** The gateway clock minus ours, learned only from responses sealed under a confirmed key. */
  const clock = { offsetMs: 0 };

  // Plain refusals (§4.3) throw.
  const post = async (key: GatewayKey, inner: InnerRequest, outer: Headers, signal: AbortSignal): Promise<Response | 'ohttp-key'> => {
    const { body, context } = await seal(key, inner);
    const response = await baseFetch(target, { ...OUTER_INIT, method: 'POST', headers: outer, body, signal });
    const type = mediaType(response.headers);
    if (response.status === 200 && response.body) {
      if (type === 'message/ohttp-chunked-res') return openResponse(context, response.body);
      if (type === 'text/event-stream') return openResponse(context, response.body.pipeThrough(relayChunks()));
    }
    const text = await response.text();
    if (response.status === 400 && type === PROBLEM_JSON && problemType(text) === KEY_PROBLEM) return 'ohttp-key';
    throw new OhttpError('refused', `the ${relay ? 'relay' : 'gateway'} answered HTTP ${response.status} unsealed`, response.status);
  };

  /** Seal the attestation request to `key` with no credential, and accept the key only if the report confirms it (§2.2). */
  const confirmKey = async (): Promise<ConfirmedGatewayKey & { key: GatewayKey }> => {
    // Shared by every waiting request, so bounded by its own timeout rather than one caller's signal.
    const signal = AbortSignal.timeout(DEFAULT_ARTIFACT_TIMEOUT_MS);
    const keys = await baseFetch(target, { ...OUTER_INIT, signal });
    if (!keys.ok) throw new OhttpError('refused', `the key configuration fetch failed: HTTP ${keys.status}`, keys.status);
    const key = gatewayKey(new Uint8Array(await keys.arrayBuffer()));
    const nonce = toHex(globalThis.crypto.getRandomValues(new Uint8Array(32)));
    const path = `/v1/aci/attestation?nonce=${nonce}`;
    // The key is not confirmed yet, so its date problem moves only a copy of the clock.
    const response = await send(
      (date) => post(key, { method: 'GET', authority: gateway.host, path, headers: new Headers({ date }), body: new Uint8Array() }, outerHeaders(), signal),
      { offsetMs: clock.offsetMs },
    );
    if (response === 'ohttp-key') throw new OhttpError('ohttp-key', 'the gateway refused the key it lists');
    if (response.status !== 200) throw new OhttpError('attestation', `the attestation request failed: HTTP ${response.status}`);
    const transcript = await reportTranscript((await readAciJson(response)) as AttestationReport, nonce, {
      ...(options.acceptedReleases === undefined ? {} : { acceptedReleases: options.acceptedReleases }),
      ...(options.acceptedComposeHashes === undefined
        ? {}
        : { acceptedComposeHashes: options.acceptedComposeHashes }),
      channel: { e2ee: OHTTP_KEY_ALGO, publicKey: key.hex },
      online: true,
    });
    if (!accept(transcript)) throw new OhttpError('attestation', `the gateway key is not confirmed: ${transcript.verdict.line}`);
    // Accepting needs id-6, which needs the decoded keyset.
    return { key, keyConfig: key.hex, keyset: transcript.verification.keyset!, transcript };
  };

  type Confirmed = Awaited<ReturnType<typeof confirmKey>>;
  let current: Promise<Confirmed> | undefined;
  const forget = (stale: Promise<Confirmed>) => {
    if (current === stale) current = undefined;
  };
  const confirmed = async (): Promise<{ pending: Promise<Confirmed>; confirmed: Confirmed }> => {
    const pending = (current ??= confirmKey());
    const value = await pending.catch((error: unknown) => {
      forget(pending);
      throw error;
    });
    if (value.keyset.not_after * 1000 > Date.now()) return { pending, confirmed: value };
    forget(pending);
    return confirmed();
  };

  const ohttpFetch: FetchLike = async (input, init) => {
    const request = new Request(input, init);
    const url = new URL(request.url);
    if (url.origin !== gateway.origin) {
      throw new OhttpError('unsupported-request', `${url.origin} is not the gateway ${gateway.origin}`);
    }
    const { inner, outer } = await prepare(request, url, gateway.host, relay?.holdsApiKey === true, cacheSalt);
    const { pending, confirmed: { key } } = await confirmed();
    const response = await send((date) => {
      const headers = new Headers(inner.headers);
      headers.set('date', date);
      return post(key, { ...inner, headers }, outer, request.signal);
    }, clock);
    if (response !== 'ohttp-key') return response;
    // §7: the problem is unsealed, so anyone on the path can fake it to make a
    // held-back request run twice. Never resend; confirm again for later requests.
    forget(pending);
    throw new OhttpError('ohttp-key', 'the gateway refused the request key; the request may still run, so it was not resent');
  };

  return {
    fetch: ohttpFetch,
    async confirm() {
      const { keyConfig, keyset, transcript } = (await confirmed()).confirmed;
      return { keyConfig, keyset, transcript };
    },
  };
}

/**
 * Send a request under the §7 date rule: re-seal once, with the gateway's
 * `Date`, only if that is more than 301 seconds ahead of the request's own
 * `Date` plus the time since it was sent. Otherwise the request may have run,
 * or may still run, so it fails without a resend. A re-seal keeps the
 * gateway's clock in `clock`, so later requests do not need one.
 */
async function send(
  post: (date: string) => Promise<Response | 'ohttp-key'>,
  clock: { offsetMs: number },
): Promise<Response | 'ohttp-key'> {
  let offsetMs = clock.offsetMs;
  for (let retried = false; ; retried = true) {
    const sentMs = Math.floor((Date.now() + offsetMs) / 1000) * 1000;
    const started = performance.now();
    const response = await post(new Date(sentMs).toUTCString());
    // Reading the problem in full authenticates the whole response, `Date` included.
    if (response === 'ohttp-key' || response.status !== 400 || mediaType(response.headers) !== PROBLEM_JSON) return response;
    if (problemType(await response.clone().text()) !== DATE_PROBLEM) return response;
    const gatewayMs = Date.parse(response.headers.get('date') ?? '');
    if (retried || !(gatewayMs - (sentMs + performance.now() - started) > CLOCK_BEHIND_MS)) {
      throw new OhttpError('date', 'the gateway refused the request Date; the request may still run, so it was not resent');
    }
    // Re-seal with this response's Date, and keep the gateway's clock for later requests.
    offsetMs = clock.offsetMs = gatewayMs - Date.now();
  }
}

function outerHeaders(): Headers {
  return new Headers({ 'content-type': 'message/ohttp-chunked-req', incremental: '?1' });
}

/** The API request as fields, and the outer headers that carry it (§3, §5.1). */
async function prepare(
  request: Request,
  url: URL,
  authority: string,
  relayHoldsKey: boolean,
  cacheSalt: string,
): Promise<{ inner: InnerRequest; outer: Headers }> {
  let body: Uint8Array = new Uint8Array(await request.arrayBuffer());
  const headers = new Headers(request.headers);
  const outer = outerHeaders();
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
  return { inner: { method: request.method, authority, path: url.pathname + url.search, headers, body }, outer };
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
    json = JSON.parse(new TextDecoder().decode(body)) as Record<string, unknown>;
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
