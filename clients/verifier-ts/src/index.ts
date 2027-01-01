/**
 * @phala/aci-verifier — a TypeScript ACI verifier for the browser and node.
 *
 * {@link verifyService} is the one call: fetch a service's attestation report
 * with a fresh nonce and get a full §9.1 transcript, including the hardware
 * quote (id-1, verified with @phala/dcap-qvl against the Phala PCCS) and the
 * compose measurement (id-4). Also exposes the individual checks: report
 * binding (§9.1 checks 2–3), receipts and body hashes (§9.3), and sessions
 * (§8, §9.3). Every check other than the quote uses Web Crypto (Ed25519 and
 * SHA-256). {@link createE2eeFetch} is an E2EE v2.1 client (X25519) for a
 * service you verified.
 */

// Crypto primitives (Web Crypto)
export {
  sha256,
  sha256Hex,
  sha256Prefixed,
  verifyEd25519,
  toHex,
  fromHex,
  toBase64,
  fromBase64,
  jcsBytes,
} from './crypto.js';

// Digest constructions (Appendix A, §3.1, §3.2)
export { computeKeysetDigest, attestationStatement, computeReportData } from './digest.js';

// Attested sessions: content addressing and evidence (§8, §9.3)
export { computeSessionId, checkSessionApiVersion, checkSessionEvidence } from './session.js';

// Receipt verification (§9.3)
export {
  verifyReceipt,
  findEvent,
  hashBody,
  checkRequestBodyHash,
  checkResponseBodyHash,
} from './receipt.js';

// Report binding (§9.1 checks 2–3), quote verification (check 1), compose
// measurement (check 4)
export { verifyReportBinding, verifyComposeMeasurement, verifyQuote } from './report.js';
export type { ReportBindingOptions } from './report.js';

// Release measurements accepted by policy (check 4)
export type { GatewayMeasurements, GatewayOsMeasurements } from './release.js';

// High-level transcript + one-call service verification
export {
  verifyService,
  reportTranscript,
  receiptTranscript,
  receiptTranscriptFromDigests,
  computeVerdict,
} from './transcript.js';
export type { ReceiptBodyDigests, UpstreamAuditInput } from './transcript.js';
export type {
  CheckStatus,
  TranscriptLine,
  Verdict,
  ReportTranscript,
  ReceiptTranscript,
  TranscriptOptions,
  VerifyServiceOptions,
  ChannelBinding,
} from './transcript.js';

// E2EE v2.1 client (E2EE spec §10)
export { createE2eeFetch, E2eeError, E2EE_V2_1_X25519 } from './e2ee.js';
export type { E2eeFetch, E2eeFetchOptions } from './e2ee.js';

// OHTTP E2EE (E2EE v3) key algo, for the id-6 binding; the client is `@phala/aci-verifier/ohttp`
export { OHTTP_KEY_ALGO } from './ohttp/algo.js';

// Errors
export { AciError, AciFormatError } from './errors.js';

// Wire & result types
export type {
  KeysetKey,
  TlsKeyPin,
  WorkloadKeyset,
  SourceProvenance,
  Attestation,
  AttestationReport,
  ReceiptEnvelope,
  ReceiptEvent,
  ReceiptPayload,
  SessionEvidence,
  SessionRecord,
  Check,
  ReceiptVerification,
  ReportVerification,
} from './types.js';
