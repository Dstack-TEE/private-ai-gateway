/**
 * Cross-test against a running reference gateway, directly and through the
 * reference relay (examples/ohttp-relay.mjs). Skipped unless
 * OHTTP_GATEWAY_URL names one, e.g. the gateway's test server. Its quote
 * cannot verify, so the key is confirmed by the report binding alone.
 */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { createOhttpFetch, OhttpError } from '../src/ohttp.js';
import type { OhttpFetchOptions } from '../src/ohttp.js';
import { bindingOnly } from './ohttp-gateway.js';

const GATEWAY = process.env.OHTTP_GATEWAY_URL;
const skip = GATEWAY ? false : 'set OHTTP_GATEWAY_URL to run against a gateway';
const chat = (stream = false) => ({
  method: 'POST',
  headers: { 'content-type': 'application/json', authorization: 'Bearer user-token' },
  body: JSON.stringify({ model: 'tee/model', stream, messages: [{ role: 'user', content: 'hi' }] }),
});

function client(options: Partial<OhttpFetchOptions> = {}) {
  return createOhttpFetch({ gateway: GATEWAY!, attestation: bindingOnly, ...options });
}

async function rejects(promise: Promise<unknown>, code: OhttpError['code']): Promise<void> {
  await assert.rejects(promise, (error: unknown) => error instanceof OhttpError && error.code === code);
}

/** Run `body` with the client's clock shifted by `offsetMs`. */
async function withClock<T>(offsetMs: number, body: () => Promise<T>): Promise<T> {
  const now = Date.now;
  Date.now = () => now() + offsetMs;
  try {
    return await body();
  } finally {
    Date.now = now;
  }
}

test('live: buffered and streamed chat through the gateway', { skip }, async () => {
  const ohttp = client();
  const response = await ohttp.fetch(`${GATEWAY}/v1/chat/completions`, chat());
  assert.equal(response.status, 200);
  assert.ok(response.headers.get('x-receipt-id'));
  const body = (await response.json()) as { choices: Array<{ message: { content: string } }> };
  assert.equal(body.choices[0]!.message.content, 'hi');

  const streamed = await ohttp.fetch(`${GATEWAY}/v1/chat/completions`, chat(true));
  assert.equal(streamed.headers.get('content-type'), 'text/event-stream');
  assert.match(await streamed.text(), /"hel"[\s\S]*"lo"[\s\S]*data: \[DONE\]/);
});

test('live: a clock behind re-seals once; a clock ahead fails', { skip }, async () => {
  const ohttp = client();
  await ohttp.confirm();
  const behind = await withClock(-600_000, () => ohttp.fetch(`${GATEWAY}/v1/chat/completions`, chat()));
  assert.equal(behind.status, 200);
  await withClock(600_000, () => rejects(client().fetch(`${GATEWAY}/v1/chat/completions`, chat()), 'date'));
});

test('live: through the reference relay that holds the API key', { skip }, async () => {
  const { createRelay } = (await import(new URL('../../examples/ohttp-relay.mjs', import.meta.url).href)) as {
    createRelay: (options: Record<string, unknown>) => Parameters<typeof createServer>[1];
  };
  const billed: Array<Record<string, unknown>> = [];
  const relay = createServer(
    createRelay({
      gateway: GATEWAY,
      apiKey: 'relay-key',
      users: new Map([['user-token', 'alice']]),
      models: new Set(['tee/model']),
      upstream: fetch,
      onUsage: (entry: Record<string, unknown>) => billed.push(entry),
    }),
  );
  await new Promise<void>((resolve) => relay.listen(0, '127.0.0.1', resolve));
  const origin = `http://127.0.0.1:${(relay.address() as AddressInfo).port}`;
  try {
    const ohttp = client({ relay: { origin, holdsApiKey: true } });
    const streamed = await ohttp.fetch(`${GATEWAY}/v1/chat/completions`, chat(true));
    assert.match(await streamed.text(), /"hel"[\s\S]*"lo"[\s\S]*data: \[DONE\]/);
    const buffered = await ohttp.fetch(`${GATEWAY}/v1/chat/completions`, chat());
    const body = (await buffered.json()) as { choices: Array<{ message: { content: string } }> };
    assert.equal(body.choices[0]!.message.content, 'hi');
    assert.deepEqual(
      billed.map((entry) => [entry.user, entry.model, entry.path, (entry.usage as { total_tokens: number }).total_tokens]),
      [
        ['alice', 'tee/model', '/v1/chat/completions', 5],
        ['alice', 'tee/model', '/v1/chat/completions', 5],
      ],
    );
    const stranger = client({ relay: { origin, holdsApiKey: true } });
    await rejects(stranger.fetch(`${GATEWAY}/v1/chat/completions`, { ...chat(), headers: { 'content-type': 'application/json' } }), 'relay');
  } finally {
    relay.close();
  }
});
