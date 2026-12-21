/**
 * An in-process OHTTP gateway for tests, built on ohttp-ts's server so the
 * client's own sealing and opening are checked against another implementation.
 */

import { AEAD_AES_256_GCM, CipherSuite, KDF_HKDF_SHA256 } from 'hpke';
import { KEM_MLKEM768_X25519 } from '@panva/hpke-noble';
import { ChunkedOHTTPServer, KeyConfig } from 'ohttp-ts';
import type { KeyConfigWithPrivate } from 'ohttp-ts';
import { computeKeysetDigest, computeReportData, toBase64, toHex } from '../src/index.js';
import type { AttestationReport, ReportTranscript, WorkloadKeyset } from '../src/index.js';
import { OHTTP_KEY_ALGO } from '../src/ohttp.js';
import { ohttpClient, type OhttpFetchOptions } from '../src/ohttp/client.js';
import { concat } from '../src/ohttp/wire.js';

const SUITE = new CipherSuite(KEM_MLKEM768_X25519, KDF_HKDF_SHA256, AEAD_AES_256_GCM);
export const GATEWAY = 'https://api.example.com';

export interface Inner {
  method: string;
  authority: string;
  path: string;
  headers: Headers;
  body: Uint8Array;
  /** Outer request headers. */
  outer: Headers;
}

/**
 * A client that confirms a key by the report binding alone (id-2, id-3, id-6),
 * since test quotes cannot verify.
 */
export function bindingOnlyClient(options: Partial<OhttpFetchOptions> & Pick<OhttpFetchOptions, 'gateway'>) {
  const passed = (t: ReportTranscript, id: string) => t.lines.some((line) => line.id === id && line.status === 'pass');
  return ohttpClient({ acceptedComposeHashes: ['00'.repeat(32)], ...options }, (t) =>
    ['id-2', 'id-3', 'id-6'].every((id) => passed(t, id)),
  );
}

export class MockGateway {
  /** The keys the gateway decrypts with; the first is served. */
  keys: KeyConfigWithPrivate[] = [];
  /** Keys the attested keyset lists; defaults to `keys`. */
  listed: KeyConfigWithPrivate[] | undefined;
  /** The gateway clock. */
  now: () => number = () => Date.now();
  /** Answers each decrypted API request. */
  handler: (inner: Inner) => Response = () => Response.json({});
  /** Plain answer to the next POST, instead of decrypting it. */
  refuse: Response | undefined;
  /** Answer as the §5.2 event stream a relay that holds the API key receives. */
  eventStream = false;
  /** End each sealed response cleanly without its final chunk: ohttp-ts seals it empty, so 17 bytes. */
  dropFinalChunk = false;
  /** Every decrypted request, including attestation requests. */
  readonly seen: Inner[] = [];

  static async create(): Promise<MockGateway> {
    const gateway = new MockGateway();
    gateway.keys = [await deriveKey(5, 0x2a)];
    return gateway;
  }

  apiRequests(): Inner[] {
    return this.seen.filter((inner) => !inner.path.startsWith('/v1/aci/attestation'));
  }

  readonly fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request = new Request(input, init);
    if (request.method === 'GET') {
      return new Response(KeyConfig.serializeMultiple(this.keys.slice(0, 1)), {
        headers: { 'content-type': 'application/ohttp-keys' },
      });
    }
    const refuse = this.refuse;
    this.refuse = undefined;
    if (refuse) return refuse;
    let decapsulated;
    try {
      // No padding, so each write is sealed and sent as it comes.
      decapsulated = await new ChunkedOHTTPServer(this.keys, { padding: 0 }).decapsulateRequest(request);
    } catch {
      return keyProblem();
    }
    const url = new URL(decapsulated.request.url);
    const inner: Inner = {
      method: decapsulated.request.method,
      authority: url.host,
      path: url.pathname + url.search,
      headers: decapsulated.request.headers,
      body: new Uint8Array(await decapsulated.request.arrayBuffer()),
      outer: request.headers,
    };
    this.seen.push(inner);
    let sealed = await decapsulated.context.encapsulateResponse(await this.reply(inner));
    if (this.dropFinalChunk) {
      let held = new Uint8Array(0);
      const body = sealed.body!.pipeThrough(
        new TransformStream<Uint8Array, Uint8Array>({
          transform: (chunk, controller) => {
            const bytes = concat([held, chunk]);
            controller.enqueue(bytes.subarray(0, Math.max(0, bytes.length - 17)));
            held = bytes.subarray(bytes.length - Math.min(17, bytes.length));
          },
        }),
      );
      sealed = new Response(body, sealed);
    }
    if (!this.eventStream) return sealed;
    const events = sealed.body!.pipeThrough(
      new TransformStream<Uint8Array, Uint8Array>({
        transform: (chunk, controller) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ chunk: toBase64(chunk) })}\n\n`)),
      }),
    );
    return new Response(events, { headers: { 'content-type': 'text/event-stream' } });
  };

  private async reply(inner: Inner): Promise<Response> {
    const date = Date.parse(inner.headers.get('date') ?? '');
    const now = this.now();
    if (Number.isNaN(date) || Math.abs(now - date) > 300_000) {
      return new Response(JSON.stringify({ type: 'https://iana.org/assignments/http-problem-types#date' }), {
        status: 400,
        headers: { 'content-type': 'application/problem+json', date: new Date(now).toUTCString() },
      });
    }
    const nonce = inner.path.match(/^\/v1\/aci\/attestation\?nonce=(.*)$/)?.[1];
    return nonce === undefined ? this.handler(inner) : Response.json(await this.report(nonce));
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
