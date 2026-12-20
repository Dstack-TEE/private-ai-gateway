/**
 * spec/ohttp-e2ee-test-vectors.md, written by the Rust OHTTP stack the
 * gateway uses, checked against this client.
 */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { AEAD_AES_256_GCM, KDF_HKDF_SHA256 } from 'hpke';
import { parseFramedChunk } from 'ohttp-ts';
import { fromHex, toHex } from '../src/index.js';
import { OhttpError } from '../src/ohttp.js';
import { concat, encodeRequest, openResponse, parseKeyList, relayChunks } from '../src/ohttp/wire.js';

const doc = readFileSync(new URL('../../../../spec/ohttp-e2ee-test-vectors.md', import.meta.url), 'utf8');
const blocks = new Map(
  [...doc.matchAll(/\*\*`([a-z_]+)`\*\*\n\n```text\n([\s\S]*?)\n```/g)].map((m) => [m[1]!, m[2]!]),
);
const text = (name: string) => {
  const value = blocks.get(name);
  assert.ok(value !== undefined, `vector ${name}`);
  return value;
};
const hex = (name: string) => fromHex(text(name).replace(/\n/g, ''));
const enc = new TextEncoder();

const requestEnc = hex('request_sealed').subarray(7, 7 + 1120);
const secret = hex('response_secret');

/** Bytes in small pieces, so every boundary falls mid-chunk somewhere. */
function stream(bytes: Uint8Array, size = 7): ReadableStream<Uint8Array> {
  let offset = 0;
  return new ReadableStream({
    pull(controller) {
      if (offset >= bytes.length) return controller.close();
      controller.enqueue(bytes.slice(offset, (offset += size)));
    },
  });
}

/**
 * The response keys from the exported secret, written out from RFC 9458 §4.4
 * and chunked OHTTP §6.2 rather than taken from the client's HPKE context.
 */
const fromSecret = {
  async createResponseContext(responseNonce: Uint8Array) {
    const kdf = KDF_HKDF_SHA256();
    const aead = AEAD_AES_256_GCM();
    const prk = await kdf.Extract(concat([requestEnc, responseNonce]), secret);
    const key = await kdf.Expand(prk, enc.encode('key'), aead.Nk);
    const baseNonce = await kdf.Expand(prk, enc.encode('nonce'), aead.Nn);
    let counter = 0;
    const openChunk = (ciphertext: Uint8Array, aad: Uint8Array) => {
      const nonce = baseNonce.slice();
      for (let i = nonce.length - 1, c = counter++; c > 0; i--, c = Math.floor(c / 256)) nonce[i]! ^= c & 0xff;
      return aead.Open(key, nonce, aad, ciphertext) as Promise<Uint8Array<ArrayBuffer>>;
    };
    return {
      openChunk: (ciphertext: Uint8Array) => openChunk(ciphertext, new Uint8Array()),
      openFinalChunk: (ciphertext: Uint8Array) => openChunk(ciphertext, enc.encode('final')),
    };
  },
};

const open = (bytes: Uint8Array) => openResponse(fromSecret, stream(bytes));

test('ohttp vectors: the client reads the key configuration and encodes the request to the same Binary HTTP', () => {
  const listed = parseKeyList(concat([fromHex('04c9'), hex('key_config')]));
  assert.deepEqual(listed.map((key) => key.hex), [toHex(hex('key_config'))]);
  const encoded = encodeRequest({
    method: 'POST',
    authority: 'api.example.com',
    path: '/v1/chat/completions',
    headers: new Headers({
      authorization: 'Bearer sk-test',
      'content-type': 'application/json',
      date: 'Fri, 18 Dec 2026 00:00:00 GMT',
    }),
    body: enc.encode('{"model":"tee/model","messages":[{"role":"user","content":"hi"}]}'),
  });
  assert.equal(toHex(encoded), toHex(hex('request_bhttp')));
});

test('ohttp vectors: the buffered, streamed, and date-problem responses open', async () => {
  const json = await open(hex('response_json'));
  assert.equal(json.status, 200);
  assert.equal(json.headers.get('x-receipt-id'), 'rcpt-0001');
  assert.equal((await json.json() as { id: string }).id, 'chatcmpl-1');

  const streamed = await open(hex('response_stream'));
  assert.equal(streamed.headers.get('content-type'), 'text/event-stream');
  assert.match(await streamed.text(), /"hel"[\s\S]*"lo"[\s\S]*data: \[DONE\]\n\n$/);

  const date = await open(hex('response_date'));
  assert.equal(date.status, 400);
  assert.equal(date.headers.get('date'), 'Fri, 18 Dec 2026 00:10:00 GMT');
  assert.equal((await date.json() as { type: string }).type, 'https://iana.org/assignments/http-problem-types#date');
});

test('ohttp vectors: response_stream fails without its final chunk, or with its second and third chunks swapped', async () => {
  const bytes = hex('response_stream');
  const chunks: Uint8Array[] = [];
  for (let rest = bytes.subarray(32); rest.length > 0; ) {
    const chunk = parseFramedChunk(rest, { endOfStream: true })!;
    chunks.push(rest.subarray(0, chunk.bytesConsumed));
    rest = rest.subarray(chunk.bytesConsumed);
  }
  const nonce = bytes.subarray(0, 32);
  const cut = await open(concat([nonce, ...chunks.slice(0, -1)]));
  await assert.rejects(cut.text(), (error: unknown) => error instanceof OhttpError && error.code === 'incomplete');
  const swapped = concat([nonce, chunks[0]!, chunks[2]!, chunks[1]!, ...chunks.slice(3)]);
  await assert.rejects((await open(swapped)).text(), (error: unknown) => error instanceof OhttpError && error.code === 'invalid-response');
});

test('ohttp vectors: the relay event stream carries the chunked response', async () => {
  // The block drops the blank line that ends the last event.
  const wire = enc.encode(`${text('relay_events')}\n\n`);
  const joined: Uint8Array[] = [];
  for await (const chunk of stream(wire, 13).pipeThrough(relayChunks())) joined.push(chunk);
  assert.equal(toHex(concat(joined)), toHex(hex('response_stream')));
});
