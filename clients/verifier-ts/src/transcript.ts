/**
 * A session contains an establishing-evidence snapshot. A reused session does not
 * supply evidence from every later verification round. Session and evidence hashes
 * prove integrity; they do not perform provider-specific deep audit. Fixed session
 * pins require explicit replacement after expiry or material migration.
 */

/**
 * The verification transcript engine plus the one-call {@link verifyService}
 * entry point. DOM-free, so any web or node project imports it directly. Check
 * ids, titles, and section cites are the shared ACI transcript vocabulary (the
 * `aci` CLI prints the same lines); a check that cannot run is reported as
 * `skip` with the reason, never as a pass.
 */

import { verifyReportBinding, verifyComposeMeasurement, verifyQuote } from './report.js';
import { verifyReceipt, checkRequestBodyHash, checkResponseBodyHash, findEvent } from './receipt.js';
import { computeSessionId, checkSessionApiVersion, checkSessionEvidence } from './session.js';
import { AciError } from './errors.js';
import { E2EE_V2_1_X25519 } from './e2ee.js';
import { OHTTP_KEY_ALGO } from './ohttp/algo.js';
import { DEFAULT_ARTIFACT_TIMEOUT_MS, readAciJson, timedFetch } from './attestation-http.js';
import { matchRelease, validateAcceptedReleases, type GatewayMeasurements } from './release.js';
import type {
  AttestationReport,
  ReceiptEnvelope,
  ReceiptPayload,
  SessionRecord,
  WorkloadKeyset,
  ReportVerification,
  Check,
} from './types.js';

export type CheckStatus = 'pass' | 'fail' | 'skip' | 'info';

export interface TranscriptLine {
  /** Shared check id, e.g. `id-2` or `receipt-1`. */
  id: string;
  /** Spec section cite, e.g. `9.1(2)`. */
  section: string;
  title: string;
  status: CheckStatus;
  detail?: string;
  /** Short clause for the verdict line; set on `skip` lines. */
  reason?: string;
}

export interface Verdict {
  /** True when no check failed and the hardware root (id-1) passed. */
  verified: boolean;
  /** One-line summary, e.g. `VERIFIED (4 pass, 2 skipped: …)`. */
  line: string;
}

export interface ReportTranscript {
  lines: TranscriptLine[];
  verdict: Verdict;
  verification: ReportVerification;
  /** RTMR3-bound sha256(app_compose), present only when id-4 measured successfully. */
  composeHash?: string;
  /** The channel binding id-6 appraised, when one was supplied. */
  channel?: ChannelBinding;
}

/**
 * How this client's channel is bound to the attested keyset (§9.1(6)). For
 * OHTTP E2EE, `publicKey` is the hex key configuration requests are sealed to.
 */
export type ChannelBinding =
  | { observedSpkiSha256: string; host?: string }
  | { e2ee: string; publicKey?: string };

export interface TranscriptOptions {
  /**
   * @deprecated This option is accepted for compatibility and ignored. Clients
   * do not check whether the gateway runs a production or development dstack
   * OS image.
   */
  requireProductionOs?: boolean;
  /** Fixed clock (Unix seconds) for deterministic runs; defaults to local. */
  now?: number;
  /** PCCS base URL for quote collateral; defaults to the Phala PCCS. */
  pccsUrl?: string;
  /**
   * Live run against the service (`verifyService` sets this). Online, a
   * provenance claim no measurement backs fails id-4 (§9.1(4)) and an
   * unbound channel fails id-6 (§1.1); offline (auditing a stored report)
   * both stay honest skips.
   */
  online?: boolean;
  /**
   * How this client's channel is bound to the attested keyset (§9.1(6)):
   * the TLS leaf SPKI the caller's own stack observed, or E2EE for a client
   * that cannot observe TLS, such as one behind a relay: v2.1
   * (`{ e2ee: E2EE_V2_1_X25519 }`, holds only for requests sent through
   * `createE2eeFetch`) or OHTTP (`{ e2ee: OHTTP_KEY_ALGO, publicKey }`). An
   * E2EE binding needs `acceptedReleases` or `acceptedComposeHashes`.
   */
  channel?: ChannelBinding;
  /**
   * `measurements.json` objects of the reviewed releases this verifier accepts.
   * The compose hash, boot measurements, OS image, VM shape, app ID, KMS CA key,
   * and TLS keys must all match one release. A `sealed-service-measurements/v1`
   * release has no TLS keys and matches only a keyset without any. When set with
   * `acceptedComposeHashes`, both must accept the report.
   */
  acceptedReleases?: readonly GatewayMeasurements[];
  /**
   * Reviewed RTMR3-bound compose hashes accepted by this verifier (§1.3).
   * An empty or omitted list verifies and reports the measurement without
   * claiming that the release was reviewed. This does not prove which OS image
   * runs, so use `acceptedReleases` to rely on the result.
   */
  acceptedComposeHashes?: readonly string[];
}

const ID_TITLES: Record<string, [section: string, title: string]> = {
  'id-1': ['9.1(1)', 'hardware quote verifies to the TEE vendor root and binds report_data'],
  'id-2': ['9.1(2)', 'keyset JCS → digest → statement → report_data recomputed for our nonce'],
  'id-3': ['9.1(3)', 'keyset not expired (now < not_after)'],
  'id-4': ['9.1(4)', 'the running compose is measured into the quote (source provenance)'],
  'id-5': ['9.1(5)', 'private-key custody satisfies the verifier policy'],
  'id-6': ['9.1(6)', 'the channel actually used is bound to the attested keyset'],
};

const UPSTREAM_TITLES: Record<string, [section: string, title: string]> = {
  'upstream-1': ['9.3(5)', 'upstream.verified reports a verified upstream and cites a session'],
  'upstream-2': ['9.2(1-2), 9.3(6)', 'cited session: document hashes to the id, served_at in window, evidence digest'],
};

const RECEIPT_TITLES: Record<string, [section: string, title: string]> = {
  'receipt-1': ['9.3(1)', 'signature over JCS(document minus signature) under an attested receipt key'],
  'receipt-2': ['9.3(2)', 'document keyset digest equals the established digest'],
  'receipt-3': ['9.3(3)', 'request.received body hash matches the sent bytes'],
  'receipt-4': ['9.3(4)', 'response.returned body hash matches the received bytes'],
};

function line(
  titles: Record<string, [string, string]>,
  id: string,
  status: CheckStatus,
  detail?: string,
  reason?: string,
): TranscriptLine {
  const [section, title] = titles[id] ?? ['?', id];
  return { id, section, title, status, ...(detail ? { detail } : {}), ...(reason ? { reason } : {}) };
}

/** Verdict wording shared with the CLI: skips are counted and explained, never
 *  passed off, and VERIFIED requires the hardware root (id-1) to have passed. */
export function computeVerdict(lines: TranscriptLine[]): Verdict {
  const pass = lines.filter((l) => l.status === 'pass').length;
  const fails = lines.filter((l) => l.status === 'fail');
  const skips = lines.filter((l) => l.status === 'skip');
  const skipClause = skips.length
    ? `, ${skips.length} skipped: ${skips.map((s) => s.reason ?? s.id).join(', ')}`
    : '';
  if (fails.length > 0) {
    return {
      verified: false,
      line: `NOT VERIFIED (${fails.length} fail: ${fails.map((f) => f.id).join(', ')}; ${pass} pass${skipClause})`,
    };
  }
  const l21 = lines.find((l) => l.id === 'id-1');
  if (l21 && l21.status !== 'pass') {
    return { verified: false, line: `PARTIAL — hardware root not verified (${pass} pass${skipClause})` };
  }
  return { verified: true, line: `VERIFIED (${pass} pass${skipClause})` };
}

function libCheck(checks: Check[], name: string): Check | undefined {
  return checks.find((c) => c.name === name);
}

function unixDate(seconds: number): string {
  return new Date(seconds * 1000).toISOString().replace('.000Z', 'Z');
}

function randomNonceHex(): string {
  const b = new Uint8Array(32);
  crypto.getRandomValues(b);
  return Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
}

let warnedComposeOnly = false;

/** Tell existing compose-hash users, once per process, that the check is partial. */
function warnComposeOnly(): void {
  if (warnedComposeOnly) return;
  warnedComposeOnly = true;
  console.warn(
    '@phala/aci-verifier: acceptedComposeHashes alone does not prove which OS image runs. To rely on the result, pass acceptedReleases with the measurements.json of the releases you reviewed.',
  );
}

export interface VerifyServiceOptions extends TranscriptOptions {
  /** Nonce to send; a fresh 32-byte random hex value by default. */
  nonce?: string;
  /** Fetch implementation; the global `fetch` by default. */
  fetchImpl?: typeof fetch;
  /** Attestation HTTP timeout, including the response body. Default: 30 seconds. */
  timeoutMs?: number;
}

/**
 * Fetch a service's attestation report with a fresh nonce and run the §9.1
 * transcript — one call for any web or node project. Verifies the quote (id-1,
 * via @phala/dcap-qvl and the default Phala PCCS), the binding chain (id-2/id-3),
 * and the compose measurement (id-4) when the service publishes `app_compose`.
 * With `acceptedReleases`, id-4 also checks the boot measurements, app, KMS CA,
 * and TLS keys.
 * Custody (id-5) is skipped. Set `channel` to check the TLS or E2EE binding (id-6).
 */
export async function verifyService(
  baseUrl: string,
  options: VerifyServiceOptions = {},
): Promise<ReportTranscript> {
  const nonce = options.nonce ?? randomNonceHex();
  const doFetch = options.fetchImpl ?? fetch;
  const url = `${baseUrl.replace(/\/+$/, '')}/v1/aci/attestation?nonce=${encodeURIComponent(nonce)}`;
  const report = await timedFetch(
    doFetch,
    url,
    {},
    options.timeoutMs ?? DEFAULT_ARTIFACT_TIMEOUT_MS,
    async (response, signal) => {
      if (!response.ok) {
        throw new AciError(`attestation fetch failed: HTTP ${response.status}`);
      }
      return await readAciJson(response, signal) as AttestationReport;
    },
  );
  return reportTranscript(report, nonce, {
    ...(options.now !== undefined ? { now: options.now } : {}),
    ...(options.pccsUrl !== undefined ? { pccsUrl: options.pccsUrl } : {}),
    ...(options.channel !== undefined ? { channel: options.channel } : {}),
    ...(options.acceptedReleases !== undefined
      ? { acceptedReleases: options.acceptedReleases }
      : {}),
    ...(options.acceptedComposeHashes !== undefined
      ? { acceptedComposeHashes: options.acceptedComposeHashes }
      : {}),
    online: true,
  });
}

/**
 * Run the §9.1 checks against a fetched report and render the transcript.
 * `nonce` must be the value this client sent with the request. Throws
 * {@link AciFormatError} when `acceptedReleases` is empty or malformed.
 */
export async function reportTranscript(
  report: AttestationReport,
  nonce: string | null,
  options: TranscriptOptions = {},
): Promise<ReportTranscript> {
  if (options.acceptedReleases !== undefined) validateAcceptedReleases(options.acceptedReleases);
  else if (options.acceptedComposeHashes?.length) warnComposeOnly();
  const verification = await verifyReportBinding(report, nonce, {
    ...(options.now !== undefined ? { now: options.now } : {}),
  });
  const checks = verification.checks;
  const lines: TranscriptLine[] = [];

  // id-1 — the hardware root: the quote verifies to the Intel vendor root and
  // binds report_data. This is what makes id-4's RTMR3 authentic.
  const quote = await verifyQuote(report, options.pccsUrl);
  lines.push(
    quote.ok
      ? line(ID_TITLES, 'id-1', 'pass', `TDX quote verified to the Intel root (TCB ${quote.status})`)
      : line(ID_TITLES, 'id-1', 'fail', quote.detail ?? 'quote verification failed'),
  );

  // id-2 — the full binding chain, including the aci/1 protocol gate.
  const bindingChecks = ['api_version', 'workload_keyset_digest', 'report_data'].map((name) =>
    libCheck(checks, name),
  );
  const failed = bindingChecks.find((c) => !c?.ok);
  lines.push(
    failed !== undefined
      ? line(ID_TITLES, 'id-2', 'fail', failed?.detail ?? 'binding recomputation failed')
      : nonce === null
        ? line(
            ID_TITLES,
            'id-2',
            'skip',
            `${verification.workloadKeysetDigest} bound for the null statement; freshness needs a caller nonce (§9.1(2))`,
            'binding shown, freshness not established',
          )
        : line(ID_TITLES, 'id-2', 'pass', `${verification.workloadKeysetDigest} bound for our nonce`),
  );

  const expiry = libCheck(checks, 'not_after');
  const notAfter = verification.keyset?.not_after;
  lines.push(
    expiry?.ok
      ? line(
          ID_TITLES,
          'id-3',
          'pass',
          typeof notAfter === 'number' ? `keyset valid until ${unixDate(notAfter)}` : undefined,
        )
      : line(ID_TITLES, 'id-3', 'fail', expiry?.detail ?? 'expiry check did not run'),
  );

  // id-4 — the running compose measured into RTMR3 (authentic once id-1 passed).
  // §4.1: a verifier MUST reject a report without acceptable provenance, and
  // §9.1(4): a claim no measurement backs must not satisfy this check. Only a
  // service that publishes no app_compose at all gets the honest skip; once
  // one is published, any failure to verify it — including malformed
  // evidence — fails the check.
  const provenance = report.attestation.source_provenance;
  const repoUrl = typeof provenance?.repo_url === 'string' ? provenance.repo_url : null;
  const repoCommit = typeof provenance?.repo_commit === 'string' ? provenance.repo_commit : null;
  const imageDigest = typeof provenance?.image_digest === 'string' ? provenance.image_digest : null;
  // §4.1 accepts either repo_url + repo_commit, or image_digest.
  const declared = repoUrl && repoCommit ? `${repoUrl} @ ${repoCommit}` : (imageDigest ?? null);
  const publishesCompose =
    typeof (report.attestation.evidence as Record<string, unknown> | undefined)?.app_compose ===
    'string';
  let composeHash: string | undefined;
  if (!declared) {
    lines.push(line(ID_TITLES, 'id-4', 'fail', 'the report declares no source provenance (§4.1)'));
  } else if (!publishesCompose) {
    // A release policy cannot be met without the evidence it is checked against.
    const pinned = options.acceptedReleases !== undefined || !!options.acceptedComposeHashes?.length;
    lines.push(
      options.online || pinned
        ? line(
            ID_TITLES,
            'id-4',
            'fail',
            `no measurement backs the declared provenance (${declared}): the service publishes no app_compose (§9.1(4), §4.1)`,
          )
        : line(
            ID_TITLES,
            'id-4',
            'skip',
            `service publishes no app_compose; provenance is presence-only: ${declared}`,
            'no app_compose to measure',
          ),
    );
  } else {
    try {
      const compose = await verifyComposeMeasurement(report);
      composeHash = compose.composeHash;
      const bad = compose.checks.find((c) => !c.ok);
      const accepted = options.acceptedComposeHashes ?? [];
      const releaseAccepted =
        composeHash !== undefined &&
        (accepted.length === 0 || accepted.some((hash) => hash.toLowerCase() === composeHash));
      if (!compose.ok) {
        lines.push(line(ID_TITLES, 'id-4', 'fail', bad?.detail ?? 'compose measurement failed'));
      } else if (!releaseAccepted) {
        lines.push(
          line(
            ID_TITLES,
            'id-4',
            'fail',
            `measured compose-hash=${composeHash} is not in the accepted list`,
          ),
        );
      } else if (options.acceptedReleases !== undefined && composeHash !== undefined) {
        const match = matchRelease(report, composeHash, options.acceptedReleases);
        // A sealed service has no TLS keys (docs/gateway-measurements.md).
        const compared = verification.keyset?.tls_public_keys?.length ? 'app, KMS CA, and TLS keys' : 'app, and KMS CA';
        lines.push(
          'release' in match
            ? line(
                ID_TITLES,
                'id-4',
                'pass',
                `compose-hash=${composeHash}, boot measurements, ${compared} match ${match.release}`,
              )
            : line(ID_TITLES, 'id-4', 'fail', match.mismatch),
        );
      } else {
        lines.push(
          line(
            ID_TITLES,
            'id-4',
            'pass',
            accepted.length > 0
              ? `compose-hash=${composeHash} measured into RTMR3 and accepted by policy`
              : `compose-hash=${composeHash} measured into RTMR3 (not pinned by policy)`,
          ),
          {
            id: 'id-4-note',
            section: '9.1(4)',
            title: 'boot measurements match an accepted release',
            status: 'skip',
            detail: 'MRTD, RTMR0-2, OS image, VM shape, app ID, KMS CA, and TLS keys were not compared, so this does not prove which OS image runs; use acceptedReleases to rely on the result',
            reason: 'boot measurements not checked',
          },
        );
      }
    } catch (e) {
      lines.push(
        line(
          ID_TITLES,
          'id-4',
          'fail',
          `published app_compose could not be verified: ${e instanceof Error ? e.message : String(e)}`,
        ),
      );
    }
  }

  lines.push(
    line(
      ID_TITLES,
      'id-5',
      'skip',
      'key-custody appraisal (§3.3) is not implemented in this verifier; the pap CLI checks receipt-key custody with --accept-subject and --accept-dstack-kms-root-public-key',
      'custody not checked by this verifier',
    ),
  );

  lines.push(channelLine(verification.keyset, options));

  return {
    lines,
    verdict: computeVerdict(lines),
    verification,
    ...(composeHash === undefined ? {} : { composeHash }),
    ...(options.channel === undefined ? {} : { channel: options.channel }),
  };
}

/** @internal Re-appraise id-6 after a runtime transport observes the TLS peer. */
export function bindReportTranscriptChannel(
  transcript: ReportTranscript,
  channel: { observedSpkiSha256: string; host?: string },
): ReportTranscript {
  const channelCheck = channelLine(transcript.verification.keyset, { online: true, channel });
  const lines = transcript.lines.map((entry) => (entry.id === 'id-6' ? channelCheck : entry));
  return { ...transcript, lines, verdict: computeVerdict(lines), channel };
}

/**
 * id-6 — the channel actually used (§9.1(6)): a TLS SPKI the caller's own
 * stack observed, or the E2EE v2.1 key the caller encrypts to, matched
 * against the attested keyset. Online with none,
 * the channel is unbound (§1.1) and the check fails; offline it is a skip.
 */
function channelLine(
  keyset: WorkloadKeyset | undefined,
  options: TranscriptOptions,
): TranscriptLine {
  const channel = options.channel;
  if (channel !== undefined) {
    if (!keyset) {
      return line(ID_TITLES, 'id-6', 'fail', 'no decoded keyset to match the channel against (see id-2)');
    }
    if ('e2ee' in channel) {
      // Only v2.1 and OHTTP bind the request to the key it is encrypted to, and
      // only a pinned release makes that key one the caller chose (§1.1).
      if (channel.e2ee !== E2EE_V2_1_X25519 && channel.e2ee !== OHTTP_KEY_ALGO) {
        return line(ID_TITLES, 'id-6', 'fail', `channel.e2ee must be ${E2EE_V2_1_X25519} or ${OHTTP_KEY_ALGO} (§1.1)`);
      }
      if (!options.acceptedReleases?.length && !options.acceptedComposeHashes?.length) {
        return line(
          ID_TITLES,
          'id-6',
          'fail',
          'an E2EE binding needs acceptedReleases or acceptedComposeHashes: without a pinned release any dstack workload can present a key (§1.1)',
        );
      }
      const entries = Array.isArray(keyset.e2ee_public_keys) ? keyset.e2ee_public_keys : [];
      if (channel.e2ee === OHTTP_KEY_ALGO) {
        const sealedTo = channel.publicKey?.toLowerCase();
        const key = entries.find((entry) => entry?.algo === OHTTP_KEY_ALGO && entry.public_key.toLowerCase() === sealedTo);
        return key
          ? line(ID_TITLES, 'id-6', 'pass', `OHTTP gateway key ${key.key_id} is in the attested keyset; the binding holds for requests sealed to it`)
          : line(ID_TITLES, 'id-6', 'fail', 'the attested keyset does not list the OHTTP key configuration the requests are sealed to (§1.1)');
      }
      const key = entries.find((entry) => entry?.algo === channel.e2ee);
      return key
        ? line(
            ID_TITLES,
            'id-6',
            'pass',
            `E2EE key ${key.key_id} (${channel.e2ee}) is in the attested keyset; the binding holds only for requests sent through createE2eeFetch`,
          )
        : line(ID_TITLES, 'id-6', 'fail', `the attested keyset lists no ${channel.e2ee} key (§1.1)`);
    }
    const host = channel.host?.toLowerCase().replace(/\.$/, '');
    const observed = channel.observedSpkiSha256.toLowerCase();
    const entries = Array.isArray(keyset.tls_public_keys) ? keyset.tls_public_keys : [];
    // §3.1: a domain-scoped entry binds one hostname; an unscoped entry stays
    // a candidate for any host.
    const candidates = entries.filter(
      (k) => k.domain === undefined || host === undefined || k.domain.toLowerCase().replace(/\.$/, '') === host,
    );
    if (entries.length === 0) {
      return line(
        ID_TITLES,
        'id-6',
        'fail',
        'keyset publishes no TLS role: pin nothing, or encrypt through E2EE instead (§1.1, §9.1(6))',
      );
    }
    return candidates.some((k) => k.spki_sha256.toLowerCase() === observed)
      ? line(ID_TITLES, 'id-6', 'pass', `observed TLS SPKI ${observed} is in the attested keyset`)
      : line(ID_TITLES, 'id-6', 'fail', `observed TLS SPKI ${observed} is not in the attested keyset (§1.1)`);
  }
  if (options.online) {
    return line(
      ID_TITLES,
      'id-6',
      'fail',
      'the channel used is not bound to the attested keyset: browsers cannot observe the TLS certificate — supply the SPKI your own stack observed, set channel.e2ee for E2EE v2.1, or use the `aci` CLI / `aci serve` proxy (§1.1, §9.1(6))',
    );
  }
  return line(
    ID_TITLES,
    'id-6',
    'skip',
    'no live channel to bind (offline audit of a stored report)',
    'no live channel to bind',
  );
}

export interface ReceiptTranscript {
  lines: TranscriptLine[];
  verdict: Verdict;
}

/** Precomputed ACI wire-body digests for streaming clients (§9.3(3)-(4)). */
export interface ReceiptBodyDigests {
  request?: string;
  response?: string;
}

/** Aggregator inputs for the §9.3(5)-(6) checks. */
export interface UpstreamAuditInput {
  /** The session record the receipt cites, as served (§9.2). */
  session?: unknown;
  /** Session ids the client pinned with `provider.aci_session_ids` (§5.3). */
  pinnedSessions?: string[];
  /**
   * Whether the client requires verified serving. §9.3(5) rejects
   * `required: false` only for such a client; default true.
   */
  requiresVerified?: boolean;
  /**
   * The report's `service_capabilities.serving` (§4.1); default
   * `"aggregator"` (Appendix B). Only a `direct` service may omit
   * `upstream.verified` (§7.5).
   */
  serving?: string;
}

/**
 * Run the §9.3 checks against a receipt document and the keyset the report
 * verification established. Byte inputs are optional: absent bytes make receipt-3/receipt-4
 * skips, not passes. `upstream` supplies the aggregator inputs for §9.3(5)-(6);
 * without it those checks are skips with their reason, never silent passes.
 */
export async function receiptTranscript(
  envelope: ReceiptEnvelope,
  keyset: WorkloadKeyset,
  establishedDigest: string,
  requestBytes?: Uint8Array | string,
  responseBytes?: Uint8Array | string,
  upstream?: UpstreamAuditInput,
): Promise<ReceiptTranscript> {
  return receiptTranscriptWithEvidence(
    envelope,
    keyset,
    establishedDigest,
    requestBytes,
    responseBytes,
    {},
    upstream,
  );
}

/**
 * Run the same §9.3 transcript from wire digests captured incrementally by a
 * streaming transport. This avoids buffering an entire SSE response while
 * preserving the exact body-hash checks.
 */
export async function receiptTranscriptFromDigests(
  envelope: ReceiptEnvelope,
  keyset: WorkloadKeyset,
  establishedDigest: string,
  digests: ReceiptBodyDigests,
  upstream?: UpstreamAuditInput,
): Promise<ReceiptTranscript> {
  return receiptTranscriptWithEvidence(
    envelope,
    keyset,
    establishedDigest,
    undefined,
    undefined,
    digests,
    upstream,
  );
}

async function receiptTranscriptWithEvidence(
  envelope: ReceiptEnvelope,
  keyset: WorkloadKeyset,
  establishedDigest: string,
  requestBytes: Uint8Array | string | undefined,
  responseBytes: Uint8Array | string | undefined,
  digests: ReceiptBodyDigests,
  upstream: UpstreamAuditInput | undefined,
): Promise<ReceiptTranscript> {
  const result = await verifyReceipt(envelope, keyset, establishedDigest);
  const lines: TranscriptLine[] = [];

  const sig = libCheck(result.checks, 'signature');
  lines.push(
    sig?.ok
      ? line(RECEIPT_TITLES, 'receipt-1', 'pass', `key "${envelope.key_id}"`)
      : line(RECEIPT_TITLES, 'receipt-1', 'fail', sig?.detail ?? 'signature verification failed'),
  );

  // receipt-2 covers both §9.3(2) clauses: the Appendix B api_version gate and the
  // keyset-digest binding. A foreign version must reach the verdict.
  const version = libCheck(result.checks, 'api_version');
  const digest = libCheck(result.checks, 'workload_keyset_digest');
  lines.push(
    version?.ok === false
      ? line(RECEIPT_TITLES, 'receipt-2', 'fail', version.detail ?? 'api_version is not "aci/1"')
      : digest?.ok
        ? line(RECEIPT_TITLES, 'receipt-2', 'pass', 'the document binds to the verified keyset')
        : line(RECEIPT_TITLES, 'receipt-2', 'fail', digest?.detail ?? 'binding mismatch'),
  );

  const requestDigest = digests.request;
  if (result.payload === undefined || (requestBytes === undefined && requestDigest === undefined)) {
    lines.push(line(RECEIPT_TITLES, 'receipt-3', 'skip', 'request body evidence not supplied', 'request body evidence not supplied'));
  } else {
    const ok =
      requestDigest === undefined
        ? await checkRequestBodyHash(result.payload, requestBytes as Uint8Array | string)
        : findEvent(result.payload, 'request.received')?.body_hash === requestDigest;
    lines.push(
      line(RECEIPT_TITLES, 'receipt-3', ok ? 'pass' : 'fail', ok ? undefined : 'request.received.body_hash does not match the supplied bytes'),
    );
  }

  // receipt-note — the §9.3 rewrite observation the CLI also prints: a
  // request.forwarded hash differing from request.received is the service-side
  // rewrite; whether one is acceptable is the caller's policy.
  if (result.payload !== undefined) {
    const received = findEvent(result.payload, 'request.received')?.body_hash;
    const forwarded = findEvent(result.payload, 'request.forwarded')?.body_hash;
    if (
      typeof received === 'string' &&
      typeof forwarded === 'string' &&
      received !== forwarded
    ) {
      lines.push({
        id: 'receipt-note',
        section: '9.3',
        title: 'service-side rewrite observed',
        status: 'info',
        detail: `request.forwarded differs from request.received (${forwarded})`,
      });
    }
  }

  const responseDigest = digests.response;
  if (result.payload === undefined || (responseBytes === undefined && responseDigest === undefined)) {
    lines.push(line(RECEIPT_TITLES, 'receipt-4', 'skip', 'response body evidence not supplied', 'response body evidence not supplied'));
  } else {
    const ok =
      responseDigest === undefined
        ? await checkResponseBodyHash(result.payload, responseBytes as Uint8Array | string)
        : findEvent(result.payload, 'response.returned')?.body_hash === responseDigest;
    lines.push(
      line(RECEIPT_TITLES, 'receipt-4', ok ? 'pass' : 'fail', ok ? undefined : 'response.returned.body_hash does not match the supplied bytes'),
    );
  }

  lines.push(...(await upstreamLines(result.payload, upstream)));

  return { lines, verdict: computeVerdict(lines) };
}

/**
 * §9.3(5)-(6): the serving upstream was verified and cites a session, and that
 * session verifies (§9.2(1)-(2)), covers `served_at`, and is one the client
 * pinned. Each check that cannot run is a skip with its reason.
 */
async function upstreamLines(
  payload: ReceiptPayload | undefined,
  upstream: UpstreamAuditInput | undefined,
): Promise<TranscriptLine[]> {
  const u = (id: 'upstream-1' | 'upstream-2', status: CheckStatus, detail: string, reason?: string) =>
    line(UPSTREAM_TITLES, id, status, detail, reason);
  const inputSupplied = upstream !== undefined;
  upstream = upstream ?? {};
  if (payload === undefined) {
    const why = 'the receipt did not verify';
    return [u('upstream-1', 'skip', why, why), u('upstream-2', 'skip', why, why)];
  }

  const strict = upstream.requiresVerified ?? true;
  const events = (payload.event_log ?? []).filter((e) => e.type === 'upstream.verified');
  const verified = events.find((e) => e.result === 'verified');
  const cited = typeof verified?.session_id === 'string' ? verified.session_id : undefined;

  // §9.3(5). Only aggregator receipts carry this event (§7.5), so its absence
  // means the check does not apply — a skip, never a silent pass.
  const serving = upstream.serving;
  const u1 =
    events.length === 0
      ? serving === 'direct'
        ? u('upstream-1', 'pass', 'direct service (§4.1): no upstream hop; the §9.1-verified workload serves')
        : serving === undefined
          ? u(
              'upstream-1',
              'skip',
              'no upstream.verified event; pass `serving` from the verified report to decide §7.5 conformance',
              'serving mode not supplied',
            )
          : u(
              'upstream-1',
              'fail',
              `receipt carries no upstream.verified event, and serving=${JSON.stringify(serving)} is not "direct" (§7.5)`,
            )
      : verified === undefined
        ? u('upstream-1', strict ? 'fail' : 'info', 'the receipt records unverified serving')
        : strict && verified.required !== true
          ? u('upstream-1', 'fail', 'verified upstream but required is not true')
          : cited === undefined
            ? u('upstream-1', 'fail', 'verified upstream but cites no session_id')
            : u('upstream-1', 'pass', `session ${cited}`);

  // §9.3(6) membership needs only the receipt, so it is checked before the
  // record; §9.2(1)-(2) need the record itself.
  if (cited === undefined) return [u1, u('upstream-2', 'skip', 'no cited session', 'no cited session')];
  if (upstream.pinnedSessions && upstream.pinnedSessions.length === 0) {
    return [u1, u('upstream-2', 'fail', 'pinnedSessions must be non-empty when supplied (§5.3)')];
  }
  if (upstream.pinnedSessions && !upstream.pinnedSessions.includes(cited)) {
    return [u1, u('upstream-2', 'fail', `cited session ${cited} is not in the pinned list (§5.3)`)];
  }
  if (upstream.session === undefined) {
    // §8 retention: a client that demanded verified serving cannot accept an
    // unauditable cited session. Applies only when the caller supplied the
    // aggregator inputs — i.e. actually tried to fetch the record.
    if (strict && inputSupplied) {
      return [u1, u('upstream-2', 'fail', 'the cited session could not be audited: no record supplied (§8 retention)')];
    }
    const why = 'no session record supplied';
    return [u1, u('upstream-2', 'skip', why, why)];
  }

  const record = upstream.session as SessionRecord;
  const problems: string[] = [];
  if ((await computeSessionId(record)) !== cited) problems.push('does not hash to the cited id');
  if (!checkSessionApiVersion(record)) problems.push('api_version is not "aci/1"');
  if (!(payload.served_at >= record.established_at && payload.served_at < record.expires_at)) {
    problems.push('served_at is outside the validity window');
  }
  if (!(await checkSessionEvidence(record.evidence))) problems.push('evidence does not hash');
  return [
    u1,
    problems.length === 0
      ? u('upstream-2', 'pass', `session ${cited} verifies`)
      : u('upstream-2', 'fail', `session ${cited}: ${problems.join('; ')}`),
  ];
}
