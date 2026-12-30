/**
 * Match a dstack TDX report against published release measurements
 * (docs/gateway-measurements.md). The compared values and their sources are the
 * ones `scripts/gateway_measurements.py` extracts, and MRTD and RTMR0-2 are
 * compared for equality as dstack's own verifier does (`assert_tdx_mrs_eq`).
 * RTMR0 covers the vCPU count and memory size, so it backs the VM shape.
 */

import { fromHex, toHex } from './crypto.js';
import { findDstackEvent, parseDstackEventLog } from './dstack-event-log.js';
import { AciFormatError } from './errors.js';
import type { AttestationReport } from './types.js';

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
 * `app.compose_hash` and every `os` field; it does not compare the others.
 */
export interface GatewayMeasurements {
  schema: string;
  /** Release tag, used to name the release in results. */
  release: string;
  app: { compose_hash: string; [key: string]: unknown };
  os: GatewayOsMeasurements;
  [key: string]: unknown;
}

const SCHEMAS = ['gateway-measurements/v1', 'gateway-measurements/v2'];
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
    if (!SCHEMAS.includes(entry.schema as string)) throw invalid('schema');
    if (typeof entry.release !== 'string' || !entry.release) throw invalid('release');
    if (!isObject(entry.app) || !isHex(entry.app.compose_hash, 32)) throw invalid('app.compose_hash');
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
 * name, vCPU count, and memory size come from `vm_config`.
 */
function osMeasurements(report: AttestationReport): GatewayOsMeasurements {
  const evidence = (report.attestation.evidence ?? {}) as Record<string, unknown>;
  if (typeof evidence.quote !== 'string' || typeof evidence.event_log !== 'string') {
    throw new AciFormatError('evidence needs string quote and event_log');
  }
  const quote = fromHex(evidence.quote);
  const view = new DataView(quote.buffer, quote.byteOffset, quote.byteLength);
  if (quote.length < TDX_V4_MIN_LENGTH || view.getUint16(0, true) !== 4 || view.getUint32(4, true) !== 0x81) {
    throw new AciFormatError('boot measurements need a TDX v4 quote');
  }
  const register = (name: keyof typeof TDX_QUOTE_OFFSETS) =>
    toHex(quote.slice(TDX_QUOTE_OFFSETS[name], TDX_QUOTE_OFFSETS[name] + 48));

  let vm: unknown = evidence.vm_config;
  if (typeof vm === 'string') {
    try {
      vm = JSON.parse(vm);
    } catch {
      throw new AciFormatError('evidence vm_config is not valid JSON');
    }
  }
  if (!isObject(vm)) throw new AciFormatError('evidence carries no vm_config');
  const imageHash = findDstackEvent(parseDstackEventLog(evidence.event_log), 'os-image-hash');
  if (!imageHash) throw new AciFormatError('event log has no os-image-hash boot event');
  const measuredImageHash = toHex(imageHash.event_payload);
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

/**
 * Find the accepted release that the report matches as a whole. Values from
 * different releases never combine. `composeHash` must be the value
 * `verifyComposeMeasurement` established for the same report.
 */
export function matchRelease(
  report: AttestationReport,
  composeHash: string,
  releases: readonly GatewayMeasurements[],
): { release: string } | { mismatch: string } {
  const live = osMeasurements(report);
  const candidates = releases.filter((entry) => entry.app.compose_hash.toLowerCase() === composeHash);
  if (candidates.length === 0) {
    return { mismatch: `measured compose-hash=${composeHash} is not in an accepted release` };
  }
  const mismatches: string[] = [];
  for (const { release, os } of candidates) {
    const differing = (Object.keys(live) as (keyof GatewayOsMeasurements)[]).filter((field) => {
      const expected = os[field];
      return (field in OS_HEX ? (expected as string).toLowerCase() : expected) !== live[field];
    });
    if (differing.length === 0) return { release };
    mismatches.push(`${release} (${differing.map((field) => `os.${field}`).join(', ')})`);
  }
  return {
    mismatch: `compose-hash=${composeHash} is accepted, but the boot measurements differ from ${mismatches.join('; ')}`,
  };
}
