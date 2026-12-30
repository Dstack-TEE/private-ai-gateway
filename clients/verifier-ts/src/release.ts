/**
 * Match a dstack TDX report against published release measurements
 * (docs/gateway-measurements.md). The compared values and their sources are the
 * ones `scripts/gateway_measurements.py` extracts, and MRTD and RTMR0-2 are
 * compared for equality as dstack's own verifier does (`assert_tdx_mrs_eq`).
 * RTMR0 covers the vCPU count and memory size, so it backs the VM shape. The app
 * ID and the KMS CA public key come from the RTMR3 `app-id` and `key-provider`
 * events, and the TLS keys from the attested keyset. A service that requests are
 * sealed to has its sealing key there instead, and no TLS key.
 */

import { fromHex, toHex } from './crypto.js';
import { findDstackEvent, parseDstackEventLog, type DstackEvent } from './dstack-event-log.js';
import { AciFormatError } from './errors.js';
import { OHTTP_KEY_ALGO } from './ohttp/algo.js';
import type { AttestationReport, WorkloadKeyset } from './types.js';

/** The `os` object of `measurements.json`. */
export interface GatewayOsMeasurements {
  image: string;
  /** SHA-256 of the dstack OS image, as measured in the `os-image-hash` event. */
  image_hash: string;
  mrtd: string;
  rtmr0: string;
  rtmr1: string;
  rtmr2: string;
  vcpus: number;
  memory_bytes: number;
}

/**
 * A release's `measurements.json`, passed as published. This package compares
 * `app.compose_hash`, `app.app_id`, the KMS CA public key, `tls`, and every `os`
 * field. It does not compare `kms.k256_public_key`: no measured event or attested
 * key carries that value. The remaining `app` fields are part of the compose.
 */
export interface GatewayMeasurements {
  schema: string;
  /** Release tag, used to name the release in results. */
  release: string;
  app: { compose_hash: string; app_id: string; [key: string]: unknown };
  kms: {
    /** KMS root CA public key (P-256 SPKI hex), in `gateway-measurements/v2`. */
    ca_public_key?: string;
    /** The same key under its `gateway-measurements/v1` name. */
    root_key?: string;
    [key: string]: unknown;
  };
  /**
   * Hostname to the SHA-256 of its TLS key's SPKI. A gateway release must list
   * at least one. A `sealed-service-measurements/v1` release has no `tls`.
   */
  tls?: Record<string, string>;
  os: GatewayOsMeasurements;
  [key: string]: unknown;
}

/**
 * A service that is reached only through requests sealed to the instance itself
 * (spec/ohttp-e2ee.md). Its keyset holds the sealing key and no TLS key.
 */
const SEALED_SERVICE = 'sealed-service-measurements/v1';
/** The field that holds the KMS CA public key, by schema. */
const KMS_CA_FIELD: Record<string, 'root_key' | 'ca_public_key'> = {
  'gateway-measurements/v1': 'root_key',
  'gateway-measurements/v2': 'ca_public_key',
  [SEALED_SERVICE]: 'ca_public_key',
};
/** Hex fields of `os` and their size in bytes. */
const OS_HEX = { image_hash: 32, mrtd: 48, rtmr0: 48, rtmr1: 48, rtmr2: 48 } as const;
/** Offsets in a v4 TDX quote: the 48-byte header, then the TDReport10 fields. */
const TDX_QUOTE_OFFSETS = { mrtd: 184, rtmr0: 376, rtmr1: 424, rtmr2: 472 } as const;
const TDX_V4_MIN_LENGTH = 48 + 584;

function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isHex(value: unknown, bytes: number): boolean {
  return typeof value === 'string' && value.length === bytes * 2 && /^[0-9a-f]+$/i.test(value);
}

/**
 * Reject a policy that cannot be enforced, before anything is compared to it.
 * An empty list is an error: it accepts no release, which is never intended.
 */
export function validateAcceptedReleases(releases: readonly GatewayMeasurements[]): void {
  if (!Array.isArray(releases) || releases.length === 0) {
    throw new AciFormatError('acceptedReleases must be a non-empty array when supplied');
  }
  for (const entry of releases as readonly unknown[]) {
    const invalid = (what: string) =>
      new AciFormatError(`acceptedReleases entries must be release measurements.json objects: invalid ${what}`);
    if (!isObject(entry)) throw invalid('entry');
    const caField = typeof entry.schema === 'string' && Object.hasOwn(KMS_CA_FIELD, entry.schema)
      ? KMS_CA_FIELD[entry.schema]
      : undefined;
    if (!caField) throw invalid('schema');
    if (typeof entry.release !== 'string' || !entry.release) throw invalid('release');
    if (!isObject(entry.app) || !isHex(entry.app.compose_hash, 32)) throw invalid('app.compose_hash');
    if (!isHex(entry.app.app_id, 20)) throw invalid('app.app_id');
    const caPublicKey = isObject(entry.kms) ? entry.kms[caField] : undefined;
    if (typeof caPublicKey !== 'string' || !/^(?:[0-9a-f]{2})+$/i.test(caPublicKey)) throw invalid(`kms.${caField}`);
    if (entry.schema === SEALED_SERVICE) {
      if (entry.tls !== undefined) throw invalid('tls');
    } else if (!isObject(entry.tls) || Object.keys(entry.tls).length === 0) {
      throw invalid('tls');
    }
    for (const [hostname, spki] of Object.entries(entry.tls ?? {})) {
      if (!isHex(spki, 32)) throw invalid(`tls.${hostname}`);
    }
    const os = entry.os;
    if (!isObject(os)) throw invalid('os');
    if (typeof os.image !== 'string' || !os.image) throw invalid('os.image');
    for (const [field, bytes] of Object.entries(OS_HEX)) {
      if (!isHex(os[field], bytes)) throw invalid(`os.${field}`);
    }
    for (const field of ['vcpus', 'memory_bytes']) {
      if (!Number.isSafeInteger(os[field]) || (os[field] as number) <= 0) throw invalid(`os.${field}`);
    }
  }
}

/**
 * The report's `os` measurements. The registers come from the quote, and the
 * image hash from the RTMR3-bound `os-image-hash` event, so they are authentic
 * once the quote is verified and the event log replays to its RTMR3. The image
 * name, vCPU count, and memory size come from `vm_config`, which the host states:
 * they are consistency checks. MRTD and RTMR0-2 matching the release prove which
 * image runs, and RTMR0 covers the VM shape.
 */
function osMeasurements(quoteHex: string, vmConfig: unknown, events: DstackEvent[]): GatewayOsMeasurements {
  const quote = fromHex(quoteHex);
  const view = new DataView(quote.buffer, quote.byteOffset, quote.byteLength);
  if (quote.length < TDX_V4_MIN_LENGTH || view.getUint16(0, true) !== 4 || view.getUint32(4, true) !== 0x81) {
    throw new AciFormatError('boot measurements need a TDX v4 quote');
  }
  const register = (name: keyof typeof TDX_QUOTE_OFFSETS) =>
    toHex(quote.slice(TDX_QUOTE_OFFSETS[name], TDX_QUOTE_OFFSETS[name] + 48));

  let vm = vmConfig;
  if (typeof vm === 'string') {
    try {
      vm = JSON.parse(vm);
    } catch {
      throw new AciFormatError('evidence vm_config is not valid JSON');
    }
  }
  if (!isObject(vm)) throw new AciFormatError('evidence carries no vm_config');
  const measuredImageHash = toHex(bootEvent(events, 'os-image-hash'));
  if (typeof vm.os_image_hash !== 'string' || vm.os_image_hash.toLowerCase() !== measuredImageHash) {
    throw new AciFormatError('vm_config os_image_hash != measured os-image-hash');
  }
  return {
    image: vm.image as string,
    image_hash: measuredImageHash,
    mrtd: register('mrtd'),
    rtmr0: register('rtmr0'),
    rtmr1: register('rtmr1'),
    rtmr2: register('rtmr2'),
    vcpus: vm.cpu_count as number,
    memory_bytes: vm.memory_size as number,
  };
}

/** First boot-time event of this name, as dstack's `find_event` selects it. */
function bootEvent(events: DstackEvent[], name: string): Uint8Array {
  const event = findDstackEvent(events, name);
  if (!event) throw new AciFormatError(`event log has no ${name} boot event`);
  return event.event_payload;
}

/** The KMS root CA public key: `id` of dstack's `KeyProviderInfo` for a KMS. */
function kmsCaPublicKey(payload: Uint8Array): string {
  let info: unknown;
  try {
    info = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(payload));
  } catch {
    throw new AciFormatError('key-provider event is not valid JSON');
  }
  if (!isObject(info) || info.name !== 'kms' || typeof info.id !== 'string') {
    throw new AciFormatError('key-provider event does not name a KMS');
  }
  return info.id.toLowerCase();
}

const normalizeHost = (host: string) => host.toLowerCase().replace(/\.$/, '');

/**
 * Whether the attested keyset lists exactly this TLS key for a hostname. An
 * entry without a domain applies to every hostname (§3.1), so it must agree too.
 */
function tlsKeyMatches(report: AttestationReport, hostname: string, spki: string): boolean {
  const keyset = report.attestation.workload_keyset as Partial<WorkloadKeyset> | null | undefined;
  const entries = Array.isArray(keyset?.tls_public_keys) ? keyset.tls_public_keys : [];
  const keys = entries.filter(
    (entry) => entry.domain === undefined || normalizeHost(entry.domain) === normalizeHost(hostname),
  );
  return keys.length > 0 && keys.every((entry) => entry.spki_sha256.toLowerCase() === spki.toLowerCase());
}

/** Whether the attested keyset is one of a sealed service: an OHTTP key, and no TLS key. */
function isSealedService(report: AttestationReport): boolean {
  const keyset = report.attestation.workload_keyset as Partial<WorkloadKeyset> | null | undefined;
  const tls = keyset?.tls_public_keys ?? [];
  const sealing = Array.isArray(keyset?.e2ee_public_keys) ? keyset.e2ee_public_keys : [];
  return Array.isArray(tls) && tls.length === 0 && sealing.some((entry) => entry.algo === OHTTP_KEY_ALGO);
}

/**
 * Find the accepted release that the report matches as a whole. Values from
 * different releases never combine. `composeHash` must be the value
 * `verifyComposeMeasurement` established for the same report. The keyset is
 * authentic once the quote's report_data binds it (id-1 and id-2).
 */
export function matchRelease(
  report: AttestationReport,
  composeHash: string,
  releases: readonly GatewayMeasurements[],
): { release: string } | { mismatch: string } {
  const evidence = (report.attestation.evidence ?? {}) as Record<string, unknown>;
  if (typeof evidence.quote !== 'string' || typeof evidence.event_log !== 'string') {
    throw new AciFormatError('evidence needs string quote and event_log');
  }
  const events = parseDstackEventLog(evidence.event_log);
  const os = osMeasurements(evidence.quote, evidence.vm_config, events);
  const appId = toHex(bootEvent(events, 'app-id'));
  const caPublicKey = kmsCaPublicKey(bootEvent(events, 'key-provider'));

  const candidates = releases.filter((entry) => entry.app.compose_hash.toLowerCase() === composeHash);
  if (candidates.length === 0) {
    return { mismatch: `measured compose-hash=${composeHash} is not in an accepted release` };
  }
  const mismatches: string[] = [];
  for (const entry of candidates) {
    const differing = (Object.keys(os) as (keyof GatewayOsMeasurements)[])
      .filter((field) => {
        const expected = entry.os[field];
        return (field in OS_HEX ? (expected as string).toLowerCase() : expected) !== os[field];
      })
      .map((field) => `os.${field}`);
    if (entry.app.app_id.toLowerCase() !== appId) differing.push('app.app_id');
    const caField = KMS_CA_FIELD[entry.schema]!;
    if ((entry.kms[caField] as string).toLowerCase() !== caPublicKey) differing.push(`kms.${caField}`);
    if (entry.schema === SEALED_SERVICE ? !isSealedService(report) : !entry.tls) differing.push('tls');
    for (const [hostname, spki] of Object.entries(entry.tls ?? {})) {
      if (!tlsKeyMatches(report, hostname, spki)) differing.push(`tls.${hostname}`);
    }
    if (differing.length === 0) return { release: entry.release };
    mismatches.push(`${entry.release} (${differing.join(', ')})`);
  }
  return {
    mismatch: `compose-hash=${composeHash} is accepted, but the report differs from ${mismatches.join('; ')}`,
  };
}
