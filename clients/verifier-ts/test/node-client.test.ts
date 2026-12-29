import assert from 'node:assert/strict';
import http from 'node:http';
import net from 'node:net';
import type { Duplex } from 'node:stream';
import { after, test } from 'node:test';

import { install } from 'undici';

import { computeKeysetDigest, computeReportData } from '../src/index.js';
import { constrainJsonBody, prepareRequest } from '../src/runtime/connection.js';
import { connectAci, AciConnectionError } from '../src/node/index.js';
import { createPinnedTransport } from '../src/node/transport.js';
import type { AttestationReport, WorkloadKeyset } from '../src/types.js';
import {
  assertPinnedTransport,
  cleanupPinnedTransportFixture,
  pinnedTestCa,
  pinnedTestSpki,
  startPinnedTestServer,
} from './pinned-transport-fixture.js';

install();

test('connectAci rejects a non-HTTPS base URL before making a request', async () => {
  await assert.rejects(
    connectAci({ baseURL: 'http://gateway.example/v1' }),
    (error: unknown) =>
      error instanceof AciConnectionError && error.code === 'invalid_base_url',
  );
});

test('connectAci rejects contradictory or malformed serving policy before network access', async () => {
  for (const serving of [
    { acceptedSessionIds: [] },
    { acceptedSessionIds: ['AB'.repeat(32)] },
    { requireVerified: false, acceptedSessionIds: ['ab'.repeat(32)] },
  ]) {
    await assert.rejects(
      connectAci({ baseURL: 'https://gateway.example/v1', serving }),
      (error: unknown) =>
        error instanceof AciConnectionError && error.code === 'invalid_policy',
    );
  }
});

test('serving policy composes request pins with the locally accepted set', () => {
  const accepted = ['aa'.repeat(32), 'bb'.repeat(32)];
  const encode = (value: object) => new TextEncoder().encode(JSON.stringify(value));
  const decode = (value: Uint8Array) => JSON.parse(new TextDecoder().decode(value));

  const constrained = constrainJsonBody(
    encode({ provider: { aci_session_ids: [accepted[1], 'cc'.repeat(32)] } }),
    { baseURL: 'https://gateway.example/v1', serving: { acceptedSessionIds: accepted } },
  );
  assert.deepEqual(decode(constrained.body).provider, {
    aci_session_ids: [accepted[1]],
    aci_verified: true,
  });
  assert.deepEqual(constrained.pinnedSessions, [accepted[1]]);

  const callerPins = constrainJsonBody(
    encode({ provider: { aci_session_ids: [accepted[0]] } }),
    { baseURL: 'https://gateway.example/v1', serving: { requireVerified: false } },
  );
  assert.deepEqual(callerPins.pinnedSessions, [accepted[0]]);
  assert.equal(decode(callerPins.body).provider.aci_verified, true);

  assert.throws(
    () =>
      constrainJsonBody(encode({ provider: { aci_session_ids: ['cc'.repeat(32)] } }), {
        baseURL: 'https://gateway.example/v1',
        serving: { acceptedSessionIds: accepted },
      }),
    (error: unknown) =>
      error instanceof AciConnectionError && error.code === 'invalid_serving_constraints',
  );
});

test('prepared requests retain authorization for receipt lookup', async () => {
  const prepared = await prepareRequest(
    'https://gateway.example/v1/chat/completions',
    {
      method: 'POST',
      headers: {
        Authorization: 'Bearer request-token',
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({ model: 'model', messages: [] }),
    },
    { baseURL: 'https://gateway.example/v1' },
  );

  assert.equal(prepared.authorization, 'Bearer request-token');
});

test('native FormData carries policy in the header without changing its parts', async () => {
  const form = new FormData();
  form.set('model', 'whisper-large-v3');
  form.set('file', new Blob([new Uint8Array([0, 255])], { type: 'audio/wav' }), 'audio.wav');
  const prepared = await prepareRequest('https://gateway.example/v1/audio/transcriptions', {
    method: 'POST', body: form,
  }, { baseURL: 'https://gateway.example/v1' }, {
    supported_multipart_constraint_endpoints: ['/v1/audio/transcriptions'],
  });
  assert.deepEqual(JSON.parse(prepared.request.headers.get('x-aci-provider') ?? ''), { aci_verified: true });
  const outgoing = await prepared.request.formData();
  assert.equal(outgoing.get('provider'), null);
});

test('connectAci rejects a self-consistent report without a hardware quote', async () => {
  const nonceReport = async (url: string): Promise<AttestationReport> => {
    const nonce = new URL(url).searchParams.get('nonce');
    assert.ok(nonce);
    const keyset: WorkloadKeyset = {
      not_after: Math.floor(Date.now() / 1000) + 300,
      receipt_signing_keys: [],
      e2ee_public_keys: [],
      tls_public_keys: [{ domain: 'gateway.example', spki_sha256: '11'.repeat(32) }],
    };
    const digest = await computeKeysetDigest(keyset);
    return {
      api_version: 'aci/1',
      workload_keyset_digest: digest,
      attestation: {
        tee_type: 'tdx',
        workload_keyset: keyset,
        report_data: await computeReportData(digest, nonce),
      },
    };
  };

  await assert.rejects(
    connectAci({
      baseURL: 'https://gateway.example/v1',
      bootstrapFetch: async (input) =>
        Response.json(await nonceReport(typeof input === 'string' ? input : input.toString())),
    }),
    (error: unknown) =>
      error instanceof AciConnectionError &&
      error.code === 'attestation_verification' &&
      error.message.includes('id-1') &&
      error.message.includes('id-4'),
  );
});

after(cleanupPinnedTransportFixture);

test('Node fetch enforces the shared pinned transport contract', () =>
  assertPinnedTransport(createPinnedTransport));

test('connectAci and createPinnedTransport validate headersTimeoutMs and bodyTimeoutMs', async () => {
  for (const bad of [-1, 1.5, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, '100' as unknown as number]) {
    for (const extra of [{ headersTimeoutMs: bad }, { bodyTimeoutMs: bad }]) {
      await assert.rejects(
        connectAci({ baseURL: 'https://gateway.example/v1', ...extra }),
        (error: unknown) =>
          error instanceof AciConnectionError && error.code === 'invalid_policy',
      );
      assert.throws(
        () =>
          createPinnedTransport({
            origin: 'https://gateway.example',
            hostname: 'gateway.example',
            spkiPins: [pinnedTestSpki],
            ...extra,
          }),
        (error: unknown) =>
          error instanceof AciConnectionError && error.code === 'invalid_policy',
      );
    }
  }
});

function errorCauseCode(error: unknown): string | undefined {
  let current: unknown = error;
  while (current && typeof current === 'object') {
    if ('code' in current && typeof current.code === 'string' && current.code.startsWith('UND_ERR_')) {
      return current.code;
    }
    current = 'cause' in current ? current.cause : undefined;
  }
  return undefined;
}

test('Node transport enforces and disables headersTimeoutMs and bodyTimeoutMs', { timeout: 15_000 }, async () => {
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const server = await startPinnedTestServer((request, response) => {
    const path = new URL(request.url ?? '/', 'https://127.0.0.1').pathname;
    const schedule = (fn: () => void, ms: number) => {
      const timer = setTimeout(() => {
        timers.delete(timer);
        if (!response.writableEnded && !response.destroyed) fn();
      }, ms);
      timers.add(timer);
      response.on('close', () => {
        clearTimeout(timer);
        timers.delete(timer);
      });
    };
    if (path === '/slow-headers') {
      schedule(() => {
        response.writeHead(200, { 'content-type': 'text/plain' });
        response.end('headers-ok');
      }, 2_200);
      return;
    }
    if (path === '/slow-body') {
      response.writeHead(200, { 'content-type': 'text/plain' });
      response.write('part1-');
      schedule(() => response.end('part2'), 2_200);
      return;
    }
    response.writeHead(200, { 'content-type': 'text/plain' });
    response.end('fast');
  });

  const strict = createPinnedTransport({
    origin: server.origin,
    hostname: '127.0.0.1',
    spkiPins: [pinnedTestSpki],
    ca: pinnedTestCa,
    headersTimeoutMs: 100,
    bodyTimeoutMs: 100,
  });
  const disabled = createPinnedTransport({
    origin: server.origin,
    hostname: '127.0.0.1',
    spkiPins: [pinnedTestSpki],
    ca: pinnedTestCa,
    headersTimeoutMs: 0,
    bodyTimeoutMs: 0,
  });
  try {
    await assert.rejects(
      strict.fetch(`${server.origin}/slow-headers`),
      (error: unknown) =>
        error instanceof AciConnectionError &&
        errorCauseCode(error) === 'UND_ERR_HEADERS_TIMEOUT',
    );
    await assert.rejects(
      strict.fetch(`${server.origin}/slow-body`).then((response) => response.text()),
      (error: unknown) => errorCauseCode(error) === 'UND_ERR_BODY_TIMEOUT',
    );

    assert.equal(
      await disabled.fetch(`${server.origin}/slow-headers`).then((response) => response.text()),
      'headers-ok',
    );
    assert.equal(
      await disabled.fetch(`${server.origin}/slow-body`).then((response) => response.text()),
      'part1-part2',
    );
  } finally {
    for (const timer of timers) clearTimeout(timer);
    await strict.close();
    await disabled.close();
    await server.close();
  }
});

test('Node transport forwards headersTimeoutMs and bodyTimeoutMs through ProxyAgent', { timeout: 15_000 }, async () => {
  const timers = new Set<ReturnType<typeof setTimeout>>();
  const server = await startPinnedTestServer((_request, response) => {
    const timer = setTimeout(() => {
      timers.delete(timer);
      if (!response.writableEnded && !response.destroyed) {
        response.writeHead(200, { 'content-type': 'text/plain' });
        response.end('proxied-ok');
      }
    }, 2_200);
    timers.add(timer);
    response.on('close', () => {
      clearTimeout(timer);
      timers.delete(timer);
    });
  });

  const proxySockets = new Set<Duplex>();
  const proxy = http.createServer();
  proxy.on('connect', (req, clientSocket, head) => {
    const [host, portStr] = (req.url ?? '').split(':');
    const upstream = net.connect(Number(portStr), host, () => {
      clientSocket.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (head.length > 0) upstream.write(head);
      upstream.pipe(clientSocket);
      clientSocket.pipe(upstream);
    });
    proxySockets.add(clientSocket);
    proxySockets.add(upstream);
    const cleanup = () => {
      proxySockets.delete(clientSocket);
      proxySockets.delete(upstream);
      clientSocket.destroy();
      upstream.destroy();
    };
    clientSocket.on('error', cleanup);
    upstream.on('error', cleanup);
    clientSocket.on('close', () => proxySockets.delete(clientSocket));
    upstream.on('close', () => proxySockets.delete(upstream));
  });
  proxy.listen(0, '127.0.0.1');
  await new Promise<void>((resolve) => proxy.once('listening', resolve));
  const proxyAddr = proxy.address();
  assert.ok(proxyAddr && typeof proxyAddr === 'object');
  const proxyUrl = `http://127.0.0.1:${proxyAddr.port}`;

  const strict = createPinnedTransport({
    origin: server.origin,
    hostname: '127.0.0.1',
    spkiPins: [pinnedTestSpki],
    ca: pinnedTestCa,
    proxy: proxyUrl,
    headersTimeoutMs: 100,
    bodyTimeoutMs: 100,
  });
  const disabled = createPinnedTransport({
    origin: server.origin,
    hostname: '127.0.0.1',
    spkiPins: [pinnedTestSpki],
    ca: pinnedTestCa,
    proxy: proxyUrl,
    headersTimeoutMs: 0,
    bodyTimeoutMs: 0,
  });
  try {
    await assert.rejects(
      strict.fetch(`${server.origin}/slow-headers`),
      (error: unknown) =>
        error instanceof AciConnectionError &&
        errorCauseCode(error) === 'UND_ERR_HEADERS_TIMEOUT',
    );
    assert.equal(
      await disabled.fetch(`${server.origin}/slow-headers`).then((response) => response.text()),
      'proxied-ok',
    );
  } finally {
    for (const timer of timers) clearTimeout(timer);
    await strict.close();
    await disabled.close();
    for (const socket of proxySockets) socket.destroy();
    await new Promise<void>((resolve) => proxy.close(() => resolve()));
    await server.close();
  }
});
