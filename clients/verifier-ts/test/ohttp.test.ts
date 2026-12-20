import { test } from 'node:test';
import assert from 'node:assert/strict';
import { reportTranscript, type WorkloadKeyset } from '../src/index.js';
import { createOhttpFetch, OhttpError, OHTTP_KEY_ALGO } from '../src/ohttp.js';
import type { OhttpFetchOptions } from '../src/ohttp.js';
import { gatewayKey, sealRequest } from '../src/ohttp/wire.js';
import { bindingOnly, deriveKey, GATEWAY, keyProblem, MockGateway } from './ohttp-gateway.js';
import { KeyConfig } from 'ohttp-ts';

const dec = new TextDecoder();
const CHAT = `${GATEWAY}/v1/chat/completions`;
const chat = (body: Record<string, unknown> = { model: 'tee/model', messages: [] }) => ({
  method: 'POST',
  headers: { 'content-type': 'application/json', authorization: 'Bearer sk-user' },
  body: JSON.stringify(body),
});

function client(gateway: MockGateway, options: Partial<OhttpFetchOptions> = {}) {
  return createOhttpFetch({ gateway: GATEWAY, attestation: bindingOnly, fetch: gateway.fetch, ...options });
}

async function rejects(promise: Promise<unknown>, code: OhttpError['code']): Promise<void> {
  await assert.rejects(promise, (error: unknown) => error instanceof OhttpError && error.code === code);
}

test('ohttp: the key is confirmed once, through a sealed, credential-free attestation request first', async () => {
  const gateway = await MockGateway.create();
  gateway.handler = (inner) => ({
    headers: { 'content-type': 'application/json', 'x-receipt-id': 'rcpt-1' },
    body: [JSON.stringify({ echo: dec.decode(inner.body) })],
  });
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
  const cases: Array<[string, (gateway: MockGateway) => Promise<Partial<OhttpFetchOptions>>]> = [
    ['the report does not list the key', async (gateway) => ((gateway.listed = [await deriveKey(6, 0x2b)]), {})],
    ['the default verification fails on the quote', async () => ({ attestation: { acceptedComposeHashes: ['00'.repeat(32)] } })],
  ];
  for (const [name, setup] of cases) {
    const gateway = await MockGateway.create();
    await rejects(client(gateway, await setup(gateway)).fetch(CHAT, chat()), 'attestation');
    assert.equal(gateway.apiRequests().length, 0, name);
  }
});

test('ohttp: only a confirmed key seals an API request', () => {
  const key = { config: new Uint8Array(), hex: '' };
  const keyset: WorkloadKeyset = { not_after: 0, receipt_signing_keys: [], e2ee_public_keys: [] };
  const inner = { method: 'GET', authority: 'a', path: '/', headers: new Headers(), body: new Uint8Array() };
  // Compile-time check: an object of the same shape is not a ConfirmedKey.
  // @ts-expect-error
  void (() => sealRequest({ key, keyset, transcript: undefined }, inner));
});

test('ohttp: a stream is released chunk by chunk as it authenticates', async () => {
  const gateway = await MockGateway.create();
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  gateway.handler = () => ({
    headers: { 'content-type': 'text/event-stream' },
    body: ['data: {"n":1}\n\n', 'data: {"n":2}\n\n', 'data: [DONE]\n\n'],
    gate: () => released,
  });
  const response = await client(gateway).fetch(CHAT, chat({ model: 'tee/model', stream: true }));
  const reader = response.body!.getReader();
  assert.equal(dec.decode((await reader.read()).value), 'data: {"n":1}\n\n');
  release();
  let rest = '';
  for (let next = await reader.read(); !next.done; next = await reader.read()) rest += dec.decode(next.value);
  assert.equal(rest, 'data: {"n":2}\n\ndata: [DONE]\n\n');
});

test('ohttp: a stream without its final chunk errors, and holdUntilFinal never returns it', async () => {
  const gateway = await MockGateway.create();
  gateway.handler = () => ({ headers: { 'content-type': 'text/event-stream' }, body: ['data: 1\n\n'], cut: true });
  const response = await client(gateway).fetch(CHAT, chat());
  await rejects(response.text(), 'incomplete');
  await rejects(client(gateway, { holdUntilFinal: true }).fetch(CHAT, chat()), 'incomplete');
});

test('ohttp: an empty non-final response chunk fails as a decryption error', async () => {
  const gateway = await MockGateway.create();
  gateway.handler = () => ({ body: ['{}'], empty: true });
  await rejects(client(gateway).fetch(CHAT, chat()), 'invalid-response');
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
  // The first Date is the local clock; the retry and the next request use the gateway's.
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
    assert.equal((await ohttp.confirm()).keyConfig, gatewayKey(KeyConfig.serialize(gateway.keys[0]!)).hex, name);
    assert.equal((await ohttp.fetch(CHAT, chat())).status, 200, name);
  }
});

test('ohttp: nothing is sent or answered in plaintext', async () => {
  const cases: Array<[Response, OhttpError['code']]> = [
    [new Response(null, { status: 400 }), 'not-decrypted'],
    [Response.json({ choices: [] }), 'invalid-response'],
  ];
  for (const [plain, code] of cases) {
    const gateway = await MockGateway.create();
    const ohttp = client(gateway);
    await ohttp.confirm();
    gateway.refuse = plain;
    await rejects(ohttp.fetch(CHAT, chat()), code);
  }
  await rejects(client(await MockGateway.create()).fetch('https://other.example/v1/models'), 'unsupported-request');
});

test('ohttp: behind a relay that holds the API key, the credential and relay headers go outside the seal', async () => {
  const gateway = await MockGateway.create();
  const relayed: string[] = [];
  const ohttp = client(gateway, {
    relay: { origin: 'https://relay.example', holdsApiKey: true },
    cacheSalt: 'salt-1',
    fetch: (input, init) => {
      relayed.push(String(input));
      return gateway.fetch(String(input).replace('https://relay.example', GATEWAY), init);
    },
  });
  gateway.handler = () => ({ headers: { 'content-type': 'application/json' }, body: ['{"ok":', 'true}'] });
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
  assert.equal(dec.decode(api!.body), '{"cache_salt":"salt-1","model":"tee/model","messages":[]}');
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
