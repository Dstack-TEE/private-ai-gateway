import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { X509Certificate, createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import type { RequestListener } from 'node:http';
import https from 'node:https';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { AciConnectionError } from '../src/runtime/types.js';
import type { PinnedTransportFactory } from '../src/runtime/transport.js';

const certDir = mkdtempSync(join(tmpdir(), 'aci-client-pin-'));

function openssl(args: string[]): void {
  execFileSync('openssl', args, { cwd: certDir, stdio: 'ignore' });
}

openssl([
  'req',
  '-x509',
  '-newkey',
  'rsa:2048',
  '-nodes',
  '-keyout',
  'ca.key',
  '-out',
  'ca.crt',
  '-days',
  '2',
  '-subj',
  '/CN=aci-client-test-ca',
]);
writeFileSync(join(certDir, 'ext.cnf'), 'subjectAltName=DNS:localhost,IP:127.0.0.1\n');
openssl([
  'req',
  '-newkey',
  'rsa:2048',
  '-nodes',
  '-keyout',
  'leaf.key',
  '-out',
  'leaf.csr',
  '-subj',
  '/CN=localhost',
  '-addext',
  'subjectAltName=DNS:localhost,IP:127.0.0.1',
]);
openssl([
  'x509',
  '-req',
  '-in',
  'leaf.csr',
  '-CA',
  'ca.crt',
  '-CAkey',
  'ca.key',
  '-CAcreateserial',
  '-out',
  'leaf.crt',
  '-days',
  '2',
  '-extfile',
  'ext.cnf',
]);

export const pinnedTestCa = readFileSync(join(certDir, 'ca.crt'), 'utf8');
const cert = readFileSync(join(certDir, 'leaf.crt'), 'utf8');
const key = readFileSync(join(certDir, 'leaf.key'), 'utf8');
export const pinnedTestSpki = createHash('sha256')
  .update(new X509Certificate(cert).publicKey.export({ type: 'spki', format: 'der' }))
  .digest('hex');

const ca = pinnedTestCa;
const spki = pinnedTestSpki;

export async function startPinnedTestServer(
  handler: RequestListener,
): Promise<{
  origin: string;
  port: number;
  url: string;
  close(): Promise<void>;
}> {
  const server = https.createServer({ cert, key }, handler);
  server.listen(0, '127.0.0.1');
  await new Promise<void>((resolve) => server.once('listening', resolve));
  const address = server.address();
  assert.ok(address && typeof address === 'object');
  const origin = `https://127.0.0.1:${address.port}`;
  return {
    origin,
    port: address.port,
    url: `${origin}/v1/models`,
    close: () =>
      new Promise<void>((resolve) => {
        server.closeAllConnections();
        server.close(() => resolve());
      }),
  };
}

async function startServer(body: string) {
  return startPinnedTestServer((_request, response) => {
    response.writeHead(200, { 'content-type': 'text/plain' });
    response.end(body);
  });
}

export function cleanupPinnedTransportFixture(): void {
  rmSync(certDir, { recursive: true, force: true });
}

export async function assertPinnedTransport(factory: PinnedTransportFactory): Promise<void> {
  const primary = await startServer('primary');
  const other = await startServer('other');
  const transport = factory({
    origin: primary.origin,
    hostname: '127.0.0.1',
    spkiPins: ['00'.repeat(32), spki],
    ca,
  });
  try {
    assert.equal(transport.observedSpkiSha256(), undefined);
    assert.equal(await transport.fetch(primary.url).then((response) => response.text()), 'primary');
    assert.equal(transport.observedSpkiSha256(), spki);
    await assert.rejects(
      transport.fetch(other.url),
      (error: unknown) =>
        error instanceof AciConnectionError && error.code === 'origin_mismatch',
    );
    await transport.close();
    await assert.rejects(
      transport.fetch(primary.url),
      (error: unknown) => error instanceof AciConnectionError && error.code === 'closed',
    );
  } finally {
    await transport.close();
    await primary.close();
    await other.close();
  }

  const mismatchServer = await startServer('mismatch');
  const mismatched = factory({
    origin: mismatchServer.origin,
    hostname: '127.0.0.1',
    spkiPins: ['00'.repeat(32)],
    ca,
  });
  try {
    await assert.rejects(
      mismatched.fetch(mismatchServer.url),
      (error: unknown) =>
        error instanceof AciConnectionError &&
        error.code === 'channel_binding' &&
        /SPKI pin mismatch/.test(error.message),
    );
    assert.equal(mismatched.observedSpkiSha256(), undefined);
  } finally {
    await mismatched.close();
    await mismatchServer.close();
  }

  const timers = new Set<ReturnType<typeof setTimeout>>();
  const slowServer = await startPinnedTestServer((_request, response) => {
    const timer = setTimeout(() => {
      timers.delete(timer);
      if (!response.writableEnded) {
        response.writeHead(200, { 'content-type': 'text/plain' });
        response.end('late');
      }
    }, 5_000);
    timers.add(timer);
    response.on('close', () => {
      clearTimeout(timer);
      timers.delete(timer);
    });
  });
  const abortable = factory({
    origin: slowServer.origin,
    hostname: '127.0.0.1',
    spkiPins: [spki],
    ca,
  });
  try {
    const defaultAbort = new AbortController();
    const defaultPromise = abortable.fetch(slowServer.url, { signal: defaultAbort.signal });
    setTimeout(() => defaultAbort.abort(), 30);
    await assert.rejects(
      defaultPromise,
      (error: unknown) =>
        !(error instanceof AciConnectionError) &&
        error instanceof Error &&
        error.name === 'AbortError',
    );

    const customReason = new Error('user cancelled');
    const customAbort = new AbortController();
    const customPromise = abortable.fetch(
      new Request(slowServer.url, { signal: customAbort.signal }),
    );
    setTimeout(() => customAbort.abort(customReason), 30);
    await assert.rejects(
      customPromise,
      (error: unknown) =>
        !(error instanceof AciConnectionError) && error === customReason,
    );

    const timeoutSignal = AbortSignal.timeout(50);
    await assert.rejects(
      abortable.fetch(slowServer.url, { signal: timeoutSignal }),
      (error: unknown) =>
        !(error instanceof AciConnectionError) &&
        error instanceof Error &&
        error.name === 'TimeoutError',
    );
  } finally {
    for (const timer of timers) clearTimeout(timer);
    await abortable.close();
    await slowServer.close();
  }
}
