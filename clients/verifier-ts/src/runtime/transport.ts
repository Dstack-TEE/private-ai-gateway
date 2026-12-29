import { AciConnectionError, type AciFetch } from './types.js';

export interface PinnedTransportOptions {
  origin: string;
  hostname: string;
  spkiPins: readonly string[];
  proxy?: string;
  ca?: string | Buffer;
  /** Undici headersTimeout in milliseconds (0 disables). */
  headersTimeoutMs?: number;
  /** Undici bodyTimeout in milliseconds (0 disables). */
  bodyTimeoutMs?: number;
}

export interface PinnedTransport {
  fetch: AciFetch;
  /** TLS peer SPKI observed and accepted by the latest handshake. */
  observedSpkiSha256(): string | undefined;
  close(): Promise<void>;
}

export type PinnedTransportFactory = (options: PinnedTransportOptions) => PinnedTransport;

export function validateTransportTimeout(
  name: 'headersTimeoutMs' | 'bodyTimeoutMs',
  value: unknown,
): void {
  if (value !== undefined && (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0)) {
    throw new AciConnectionError(
      'invalid_policy',
      `${name} must be a non-negative integer (0 disables the timeout)`,
    );
  }
}

export function isRequestAbortError(
  error: unknown,
  signal: AbortSignal | null | undefined,
): boolean {
  if (error instanceof Error && error.name === 'AbortError') return true;
  if (!signal?.aborted) return false;
  if (error === signal.reason) return true;
  return error instanceof Error && error.cause !== undefined && error.cause === signal.reason;
}
