import { AciError } from '../errors.js';

/**
 * Why an OHTTP exchange failed:
 * - `attestation`: the gateway key could not be confirmed (§2.2);
 * - `ohttp-key`: the gateway refused the key and the request was not resent (§7);
 * - `date`: the gateway refused the request's `Date` and it was not resent (§7);
 * - `not-decrypted`, `too-large`, `media-type`: plain `400`, `413`, `415` (§4.3);
 * - `incomplete`: the response ended before its final chunk;
 * - `invalid-response`: the response failed authentication or is malformed;
 * - `relay`: the relay answered with something other than a sealed response;
 * - `unsupported-request`: the request cannot be sent this way (another origin, no `model`).
 */
export type OhttpErrorCode =
  | 'attestation'
  | 'ohttp-key'
  | 'date'
  | 'not-decrypted'
  | 'too-large'
  | 'media-type'
  | 'incomplete'
  | 'invalid-response'
  | 'relay'
  | 'unsupported-request';

/** An OHTTP E2EE failure. Nothing is ever retried in plaintext or an older version. */
export class OhttpError extends AciError {
  constructor(
    readonly code: OhttpErrorCode,
    message: string,
    /** The outer HTTP status, for refusals that came unsealed. */
    readonly status?: number,
  ) {
    super(message);
    this.name = 'OhttpError';
  }
}
