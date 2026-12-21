import { AciError } from '../errors.js';

/**
 * Why the client failed an OHTTP exchange. Network and library errors pass
 * through unchanged, as with `fetch`; a stream cut short always errors.
 *
 * - `attestation`: the gateway key could not be confirmed (§2.2);
 * - `ohttp-key`: the gateway refused the key and the request was not resent (§7);
 * - `date`: the gateway refused the request's `Date` and it was not resent (§7);
 * - `refused`: the gateway or relay answered unsealed, with `status` (§4.3);
 * - `incomplete`: the response ended cleanly before its final chunk;
 * - `invalid-response`: a response chunk is malformed or failed authentication;
 * - `unsupported-request`: the request cannot be sent this way (another origin, no `model`).
 */
export type OhttpErrorCode =
  | 'attestation'
  | 'ohttp-key'
  | 'date'
  | 'refused'
  | 'incomplete'
  | 'invalid-response'
  | 'unsupported-request';

/** An OHTTP E2EE failure. Nothing is ever retried in plaintext or an older version. */
export class OhttpError extends AciError {
  constructor(
    readonly code: OhttpErrorCode,
    message: string,
    /** The outer HTTP status of an unsealed answer. */
    readonly status?: number,
  ) {
    super(message);
    this.name = 'OhttpError';
  }
}
