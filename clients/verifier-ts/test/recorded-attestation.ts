import { once } from 'node:events';
import { createServer } from 'node:http';
import type { TestContext } from 'node:test';
import type { AttestationReport } from '../src/index.js';

/** A public attestation report with the PCCS collateral served at capture time. */
export interface RecordedAttestation {
  nonce: string;
  captured_at: string;
  report: AttestationReport;
  pccs_responses: {
    url: string;
    status: number;
    headers: Record<string, string>;
    body_base64: string;
  }[];
}

/**
 * Serve the recorded collateral and fix the clock at the capture time, so real
 * quote signatures, vendor roots and report_data verify offline.
 */
export async function replayCollateral(
  t: TestContext,
  recorded: RecordedAttestation,
): Promise<{ now: number; pccsUrl: string }> {
  const now = Math.floor(Date.parse(recorded.captured_at) / 1000);
  t.mock.method(Date, 'now', () => now * 1000);
  const responses = new Map(
    recorded.pccs_responses.map((response) => {
      const url = new URL(response.url);
      return [url.pathname + url.search, response];
    }),
  );
  const server = createServer((request, response) => {
    const saved = responses.get(request.url ?? '');
    if (!saved) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(saved.status, saved.headers);
    response.end(Buffer.from(saved.body_base64, 'base64'));
  });
  t.after(
    () =>
      new Promise<void>((resolve, reject) => {
        server.close((error) => (error ? reject(error) : resolve()));
        server.closeAllConnections();
      }),
  );
  const listening = once(server, 'listening');
  server.listen(0, '127.0.0.1');
  await listening;
  const address = server.address();
  if (!address || typeof address !== 'object') throw new Error('no server address');
  return { now, pccsUrl: `http://127.0.0.1:${address.port}` };
}
