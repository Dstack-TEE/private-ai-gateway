import { test } from 'node:test';
import assert from 'node:assert/strict';
import { reportTranscript, toHex, type WorkloadKeyset } from '../src/index.js';
import { createOhttpFetch, OhttpError, OHTTP_KEY_ALGO } from '../src/ohttp.js';
import type { OhttpFetchOptions } from '../src/ohttp.js';
import { bindingOnlyClient, deriveKey, GATEWAY, keyProblem, MockGateway } from './ohttp-gateway.js';
import { KeyConfig } from 'ohttp-ts';

const dec = new TextDecoder();
const CHAT = `${GATEWAY}/v1/chat/completions`;
const chat = (body: Record<string, unknown> = { model: 'tee/model', messages: [] }) => ({
  method: 'POST',
  headers: { 'content-type': 'application/json', authorization: 'Bearer sk-user' },
  body: JSON.stringify(body),
});

function client(gateway: MockGateway, options: Partial<OhttpFetchOptions> = {}) {
  return bindingOnlyClient({ gateway: GATEWAY, fetch: gateway.fetch, ...options });
}

async function rejects(promise: Promise<unknown>, code: OhttpError['code']): Promise<void> {
  await assert.rejects(promise, (error: unknown) => error instanceof OhttpError && error.code === code);
}

test('ohttp: the key is confirmed once, through a sealed, credential-free attestation request first', async () => {
  const gateway = await MockGateway.create();
  gateway.handler = (inner) => Response.json({ echo: dec.decode(inner.body) }, { headers: { 'x-receipt-id': 'rcpt-1' } });
  const ohttp = client(gateway);
  const [response] = await Promise.all([ohttp.fetch(CHAT, chat()), ohttp.fetch(CHAT, chat())]);
  assert.equal(gateway.seen.length - gateway.apiRequests().length, 1);
  assert.equal(response!.status, 200);
  assert.equal(response!.headers.get('x-receipt-id'), 'rcpt-1');
  assert.deepEqual(await response!.json(), { echo: '{"model":"tee/model","messages":[]}' });

  const [probe, api] = gateway.seen;
  assert.match(probe!.path, /^\/v1\/aci\/attestation\?nonce=[0-9a-f]{64}$/);
  assert.equal(probe!.method, 'GET');
  assert.deepEqual([...probe!.headers.keys()], ['date']);
  assert.equal(api!.method, 'POST');
  assert.equal(api!.authority, 'api.example.com');
  assert.equal(api!.path, '/v1/chat/completions');
  assert.equal(api!.headers.get('authorization'), 'Bearer sk-user');
  assert.ok(Math.abs(Date.parse(api!.headers.get('date')!) - Date.now()) < 2000);
  assert.equal(api!.outer.get('authorization'), null);
  assert.equal(api!.outer.get('content-type'), 'message/ohttp-chunked-req');
});

test('ohttp: a key that is not confirmed is never used for an API request', async () => {
  const listsOther = await MockGateway.create();
  listsOther.listed = [await deriveKey(6, 0x2b)];
  await rejects(client(listsOther).fetch(CHAT, chat()), 'attestation');
  assert.equal(listsOther.apiRequests().length, 0);

  // The default verification needs the quote, which a test report lacks.
  const unverified = await MockGateway.create();
  const ohttp = createOhttpFetch({ gateway: GATEWAY, acceptedComposeHashes: ['00'.repeat(32)], fetch: unverified.fetch });
  await rejects(ohttp.fetch(CHAT, chat()), 'attestation');
  assert.equal(unverified.apiRequests().length, 0);
});

test('ohttp: a clock behind the gateway re-seals once and remembers the offset', async () => {
  const gateway = await MockGateway.create();
  const ohttp = client(gateway);
  await ohttp.confirm();
  gateway.now = () => Date.now() + 600_000;
  assert.equal((await ohttp.fetch(CHAT, chat())).status, 200);
  assert.equal((await ohttp.fetch(CHAT, chat())).status, 200);
  const dates = gateway.apiRequests().map((inner) => Date.parse(inner.headers.get('date')!) - Date.now());
  assert.equal(dates.length, 3);
  // The first Date is the local clock; the re-seal and the next request use the gateway's.
  assert.ok(Math.abs(dates[0]!) < 2_000 && dates[1]! > 595_000 && dates[2]! > 595_000, String(dates));
});

test('ohttp: a clock ahead of the gateway fails without a resend', async () => {
  const gateway = await MockGateway.create();
  const ohttp = client(gateway);
  await ohttp.confirm();
  gateway.now = () => Date.now() - 600_000;
  await rejects(ohttp.fetch(CHAT, chat()), 'date');
  assert.equal(gateway.apiRequests().length, 1);
});

test('ohttp: a date problem during key confirmation leaves the shared clock unchanged', async () => {
  const gateway = await MockGateway.create();
  const ohttp = client(gateway);
  gateway.now = () => Date.now() + 600_000;
  await ohttp.confirm();
  gateway.now = () => Date.now();
  assert.equal((await ohttp.fetch(CHAT, chat())).status, 200);
  const [api] = gateway.apiRequests();
  assert.ok(Math.abs(Date.parse(api!.headers.get('date')!) - Date.now()) < 2_000);
});

test('ohttp: an ohttp-key problem fails without a resend, and later requests use the confirmed key', async () => {
  const cases: Array<[string, (gateway: MockGateway) => Promise<void>]> = [
    ['forged on the path', async (gateway) => void (gateway.refuse = keyProblem())],
    ['after a key change', async (gateway) => void (gateway.keys = [await deriveKey(7, 0x2c)])],
  ];
  for (const [name, change] of cases) {
    const gateway = await MockGateway.create();
    const ohttp = client(gateway);
    await ohttp.confirm();
    await change(gateway);
    await rejects(ohttp.fetch(CHAT, chat()), 'ohttp-key');
    assert.equal(gateway.apiRequests().length, 0, name);
    assert.equal((await ohttp.confirm()).keyConfig, toHex(KeyConfig.serialize(gateway.keys[0]!)), name);
    assert.equal((await ohttp.fetch(CHAT, chat())).status, 200, name);
  }
});

test('ohttp: nothing is sent or answered in plaintext', async () => {
  for (const plain of [new Response(null, { status: 400 }), Response.json({ choices: [] })]) {
    const gateway = await MockGateway.create();
    const ohttp = client(gateway);
    await ohttp.confirm();
    gateway.refuse = plain;
    await rejects(ohttp.fetch(CHAT, chat()), 'refused');
  }
  await rejects(client(await MockGateway.create()).fetch('https://other.example/v1/models'), 'unsupported-request');
});

test('ohttp: behind a relay that holds the API key, the credential and relay headers go outside the seal', async () => {
  const gateway = await MockGateway.create();
  const relayed: string[] = [];
  const ohttp = client(gateway, {
    relay: { origin: 'https://relay.example', holdsApiKey: true },
    fetch: (input, init) => {
      relayed.push(String(input));
      return gateway.fetch(String(input).replace('https://relay.example', GATEWAY), init);
    },
  });
  gateway.handler = () => Response.json({ ok: true });
  const response = await ohttp.fetch(CHAT, chat({ model: 'tee/model', messages: [] }));
  assert.deepEqual(await response.json(), { ok: true });
  assert.ok(relayed.every((url) => url === 'https://relay.example/.well-known/ohttp-gateway'));

  const [probe, api] = gateway.seen;
  assert.equal(probe!.outer.get('authorization'), null);
  assert.equal(probe!.outer.get('e2ee-model'), null);
  assert.equal(api!.authority, 'api.example.com');
  assert.equal(api!.headers.get('authorization'), null);
  assert.equal(api!.outer.get('authorization'), 'Bearer sk-user');
  assert.equal(api!.outer.get('e2ee-model'), 'tee/model');
  assert.equal(api!.outer.get('e2ee-path'), '/v1/chat/completions');
  assert.match(dec.decode(api!.body), /^\{"cache_salt":"[0-9a-f]{32}","model":"tee\/model","messages":\[\]\}$/);
});

test('ohttp: a streamed response reaches the caller chunk by chunk', { timeout: 5000 }, async () => {
  const gateway = await MockGateway.create();
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  const enc = new TextEncoder();
  gateway.handler = () =>
    new Response(
      new ReadableStream({
        async start(controller) {
          controller.enqueue(enc.encode('data: 1\n\n'));
          await held;
          controller.enqueue(enc.encode('data: 2\n\n'));
          controller.close();
        },
      }),
      { headers: { 'content-type': 'text/event-stream' } },
    );
  const reader = (await client(gateway).fetch(CHAT, chat())).body!.getReader();
  assert.equal(dec.decode((await reader.read()).value), 'data: 1\n\n');
  release();
  assert.equal(dec.decode((await reader.read()).value), 'data: 2\n\n');
  assert.equal((await reader.read()).done, true);
});

test('ohttp: a response in the relay event stream opens', async () => {
  const gateway = await MockGateway.create();
  gateway.eventStream = true;
  gateway.handler = () => Response.json({ ok: true });
  const response = await client(gateway, { relay: { origin: GATEWAY, holdsApiKey: true } }).fetch(CHAT, chat());
  assert.deepEqual(await response.json(), { ok: true });
});

test('ohttp: a response that ends without its final chunk fails with incomplete', async () => {
  const gateway = await MockGateway.create();
  const ohttp = client(gateway);
  await ohttp.confirm();
  gateway.dropFinalChunk = true;
  await rejects(ohttp.fetch(CHAT, chat()).then((response) => response.text()), 'incomplete');
});

test('ohttp: a relay reads the model of a multipart request', async () => {
  const gateway = await MockGateway.create();
  const ohttp = client(gateway, { relay: { origin: GATEWAY, holdsApiKey: true } });
  const form = new FormData();
  form.set('model', 'tee/whisper');
  form.set('file', new Blob(['RIFF']), 'a.wav');
  await ohttp.fetch(`${GATEWAY}/v1/audio/transcriptions`, { method: 'POST', body: form });
  const [api] = gateway.apiRequests();
  assert.equal(api!.outer.get('e2ee-model'), 'tee/whisper');
  assert.equal(api!.outer.get('e2ee-path'), '/v1/audio/transcriptions');
});

test('ohttp: id-6 binds the transcript to the OHTTP key configuration requests are sealed to', async () => {
  const gateway = await MockGateway.create();
  const nonce = '00'.repeat(32);
  const report = await gateway.report(nonce);
  const hex = (report.attestation.workload_keyset as WorkloadKeyset).e2ee_public_keys[0]!.public_key;
  const id6 = async (publicKey: string) =>
    (
      await reportTranscript(report, nonce, {
        acceptedComposeHashes: ['00'],
        channel: { e2ee: OHTTP_KEY_ALGO, publicKey },
      })
    ).lines.find((line) => line.id === 'id-6')!.status;
  assert.equal(await id6(hex), 'pass');
  assert.equal(await id6(hex.replace(/^../, 'ff')), 'fail');
});
