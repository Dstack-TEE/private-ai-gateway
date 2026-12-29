import { Agent, ProxyAgent, type Dispatcher } from 'undici';

import { AciConnectionError } from '../runtime/types.js';
import { createPinnedServerIdentityCheck, requestUrl } from '../runtime/tls-pin.js';
import {
  isRequestAbortError,
  validateTransportTimeout,
  type PinnedTransport,
  type PinnedTransportOptions,
} from '../runtime/transport.js';

type PinnedDispatcher = Agent | ProxyAgent;
type NodeFetch = (
  input: RequestInfo | URL,
  init?: RequestInit & { dispatcher: Dispatcher },
) => Promise<Response>;

export function createPinnedTransport(options: PinnedTransportOptions): PinnedTransport {
  validateTransportTimeout('headersTimeoutMs', options.headersTimeoutMs);
  validateTransportTimeout('bodyTimeoutMs', options.bodyTimeoutMs);
  let observedSpkiSha256: string | undefined;
  const tls = {
    ...(options.ca === undefined ? {} : { ca: options.ca }),
    checkServerIdentity: createPinnedServerIdentityCheck(
      options.hostname,
      options.spkiPins,
      (value) => {
        observedSpkiSha256 = value;
      },
    ),
  };
  const timeouts = {
    ...(options.headersTimeoutMs === undefined
      ? {}
      : { headersTimeout: options.headersTimeoutMs }),
    ...(options.bodyTimeoutMs === undefined ? {} : { bodyTimeout: options.bodyTimeoutMs }),
  };
  const dispatcher: PinnedDispatcher = options.proxy
    ? new ProxyAgent({ uri: options.proxy, allowH2: false, requestTls: tls, ...timeouts })
    : new Agent({ allowH2: false, connect: tls, ...timeouts });
  let closed = false;

  return {
    fetch(input, init) {
      if (closed) {
        return Promise.reject(new AciConnectionError('closed', 'ACI transport is closed'));
      }
      const target = requestUrl(input);
      if (target.origin !== options.origin) {
        return Promise.reject(
          new AciConnectionError(
            'origin_mismatch',
            `ACI transport for ${options.origin} cannot request ${target.origin}`,
          ),
        );
      }
      const signal = init?.signal ?? (input instanceof Request ? input.signal : undefined);
      // Resolve globalThis.fetch at call time so hosts that call undici.install()
      // after importing this module stay matched with this dispatcher.
      const nodeFetch = globalThis.fetch as NodeFetch;
      return nodeFetch(input, { ...init, dispatcher })
        .catch((error: unknown) => {
          if (isRequestAbortError(error, signal)) throw error;
          const cause =
            error instanceof Error && error.cause instanceof Error ? error.cause : error;
          throw new AciConnectionError(
            'channel_binding',
            `ACI pinned request failed: ${cause instanceof Error ? cause.message : String(cause)}`,
            { cause: error },
          );
        });
    },
    observedSpkiSha256() {
      return observedSpkiSha256;
    },
    async close() {
      if (closed) return;
      closed = true;
      await dispatcher.close();
    },
  };
}
