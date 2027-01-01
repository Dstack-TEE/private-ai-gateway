import { AciError } from '../errors.js';
import type { GatewayMeasurements } from '../release.js';
import type { AttestationReport, ReceiptEnvelope, WorkloadKeyset } from '../types.js';
import type { ReceiptTranscript, ReportTranscript } from '../transcript.js';

export type AciConnectionErrorCode =
  | 'invalid_base_url'
  | 'invalid_policy'
  | 'invalid_request_url'
  | 'origin_mismatch'
  | 'attestation_fetch'
  | 'attestation_verification'
  | 'invalid_tls_pin'
  | 'channel_binding'
  | 'identity_expired'
  | 'invalid_serving_constraints'
  | 'receipt_missing'
  | 'receipt_not_found'
  | 'receipt_fetch'
  | 'receipt_verification'
  | 'closed';

export class AciConnectionError extends AciError {
  constructor(
    public readonly code: AciConnectionErrorCode,
    message: string,
    options?: { cause?: unknown },
  ) {
    super(message);
    this.name = 'AciConnectionError';
    if (options && 'cause' in options) this.cause = options.cause;
  }
}

export interface AciPolicy {
  /**
   * @deprecated This option is accepted for compatibility and ignored. Clients
   * do not check whether the gateway runs a production or development dstack
   * OS image.
   */
  requireProductionOs?: boolean;
  /**
   * `measurements.json` objects of the reviewed releases this client accepts.
   * The compose hash, boot measurements, OS image, VM shape, app ID, KMS CA key,
   * and TLS keys must all match one release. When set with `acceptedComposeHashes`,
   * both must accept the report.
   */
  acceptedReleases?: readonly GatewayMeasurements[];
  /**
   * Reviewed RTMR3-bound compose hashes accepted by this client. This does not
   * prove which OS image runs, so use `acceptedReleases` to rely on the result.
   * Omitting both means hardware-bound measurement without release pinning.
   */
  acceptedComposeHashes?: readonly string[];
}

export interface AciServingPolicy {
  /** Demand provider.aci_verified on JSON POST requests. Default: true. */
  requireVerified?: boolean;
  /** Require a receipt id on successful POST responses. Default: true. */
  requireReceipt?: boolean;
  /** Attested-session ids this connection accepts for verified serving. */
  acceptedSessionIds?: readonly string[];
}

export type AciFetch = (input: RequestInfo | URL, init?: RequestInit) => Promise<Response>;

export interface ConnectAciOptions {
  baseURL: string;
  policy?: AciPolicy;
  /** Gateway serving constraints applied to JSON and supported multipart POSTs. */
  serving?: AciServingPolicy;
  /** Artifact request timeout, including bodies. Defaults to 30 seconds for attestation/session fetches and 10 seconds for receipts. */
  timeoutMs?: number;
  /**
   * Undici `headersTimeout` in milliseconds for the pinned Node transport
   * (time allowed to receive complete response headers). Defaults to undici's
   * 300000 ms (5 minutes). Set to `0` to disable. No effect on the Bun
   * transport.
   */
  headersTimeoutMs?: number;
  /**
   * Undici `bodyTimeout` in milliseconds for the pinned Node transport
   * (maximum idle gap between response body chunks). Defaults to undici's
   * 300000 ms (5 minutes). Set to `0` to disable. No effect on the Bun
   * transport.
   */
  bodyTimeoutMs?: number;
  pccsUrl?: string;
  /** Fetch used only to bootstrap attestation over normal CA-validated TLS. */
  bootstrapFetch?: AciFetch;
  /** Explicit HTTP CONNECT proxy URL for the pinned inference transport. */
  proxy?: string;
  /** Additional CA certificate for private gateway deployments. */
  ca?: string | Buffer;
  /** Number of receipt-bearing POST exchanges retained for audit. Default: 32.
   * Set to 0 to disable receipt recording entirely — useful when the client
   * never calls verifyReceipt() and wants to skip the per-response clone and
   * digest work. */
  receiptHistorySize?: number;
}

export interface VerifiedAciIdentity {
  origin: string;
  hostname: string;
  report: AttestationReport;
  keyset: WorkloadKeyset;
  workloadKeysetDigest: string;
  /** RTMR3-bound sha256(app_compose). */
  composeHash: string;
  tlsSpkiPins: readonly string[];
  verifiedAt: number;
  expiresAt: number;
  transcript: ReportTranscript;
}

export interface RecordedAciExchange {
  receiptId: string;
  method: string;
  path: string;
  status: number;
  recordedAt: number;
  responseComplete: boolean;
  responseError?: string;
}

export interface AciReceiptAudit {
  receiptId: string;
  receipt: ReceiptEnvelope;
  transcript: ReceiptTranscript;
  exchange: RecordedAciExchange;
}

export interface AciConnection {
  readonly baseURL: string;
  readonly identity: VerifiedAciIdentity;
  readonly fetch: AciFetch;
  receipts(): readonly RecordedAciExchange[];
  /** Verify a recorded exchange's receipt, or the latest one when omitted. */
  verifyReceipt(receiptId?: string): Promise<AciReceiptAudit>;
  refresh(): Promise<void>;
  close(): Promise<void>;
}
