/**
 * @phala/aci-verifier/ohttp: the OHTTP E2EE (E2EE v3) client
 * (spec/ohttp-e2ee.md). {@link createOhttpFetch} seals each request to the
 * attested gateway key, directly or through a relay, and opens the sealed
 * response as it streams.
 */

export { createOhttpFetch } from './ohttp/client.js';
export type {
  ConfirmedGatewayKey,
  OhttpAttestationOptions,
  OhttpClient,
  OhttpFetchOptions,
  OhttpRelayOptions,
} from './ohttp/client.js';
export { OhttpError } from './ohttp/errors.js';
export type { OhttpErrorCode } from './ohttp/errors.js';
export { OHTTP_KEY_ALGO } from './ohttp/algo.js';
