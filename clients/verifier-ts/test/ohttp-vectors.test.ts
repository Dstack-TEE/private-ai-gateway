/**
 * spec/ohttp-e2ee-test-vectors.md, written by the Rust OHTTP stack the
 * gateway uses, checked against this client and ohttp-ts.
 */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { AEAD_AES_256_GCM, KDF_HKDF_SHA256 } from 'hpke';
import { BHttpResponseStreamEncoder } from 'bhttp-ts';
import { ChunkedOHTTPServer, KeyConfig, frameChunk, parseFramedChunk } from 'ohttp-ts';
import { fromHex, toHex } from '../src/index.js';
import { OhttpError } from '../src/ohttp.js';
import { encodeRequest, gatewayKey, openResponse, parseKeyList, relayChunks } from '../src/ohttp/wire.js';
import { concat, deriveKey, SUITE } from './ohttp-gateway.js';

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

const request = hex('request_sealed');
const requestEnc = request.subarray(7, 7 + 1120);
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

/** The response nonce and each framed chunk. */
function pieces(response: Uint8Array): Uint8Array[] {
  const out = [response.subarray(0, 32)];
  for (let rest = response.subarray(32); rest.length > 0; ) {
    const chunk = parseFramedChunk(rest, { endOfStream: true })!;
    out.push(rest.subarray(0, chunk.bytesConsumed));
    rest = rest.subarray(chunk.bytesConsumed);
  }
  return out;
}

const open = (bytes: Uint8Array | ReadableStream<Uint8Array>) =>
  openResponse(secret, requestEnc, bytes instanceof Uint8Array ? stream(bytes) : bytes, () => false);

test('ohttp vectors: the seed derives the key configuration', async () => {
  const derived = await deriveKey(5, 0x2a);
  assert.equal(toHex(KeyConfig.serialize(derived)), toHex(hex('key_config')));
  const listed = parseKeyList(concat([fromHex('04c9'), hex('key_config')]));
  assert.deepEqual(listed.map((key) => key.hex), [gatewayKey(hex('key_config')).hex]);
});

test('ohttp vectors: the client encodes the request fields to the same Binary HTTP', () => {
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

test('ohttp vectors: the sealed request opens with the derived key, and exports the response secret', async () => {
  assert.equal(toHex(request.subarray(0, 7)), '2a647a00010002');
  const key = await deriveKey(5, 0x2a);
  const opened = await new ChunkedOHTTPServer([key]).decapsulate(request);
  assert.equal(toHex(opened.request), toHex(hex('request_bhttp')));
  const info = concat([enc.encode('message/bhttp chunked request'), new Uint8Array([0]), request.subarray(0, 7)]);
  const context = await SUITE.SetupRecipient(key.keyPair, requestEnc, { info });
  const exported = await context.Export(enc.encode('message/bhttp chunked response'), 32);
  assert.equal(toHex(exported), toHex(secret));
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

test('ohttp vectors: a cut or reordered stream fails', async () => {
  const parts = pieces(hex('response_stream'));
  const cut = await open(concat(parts.slice(0, -1)));
  await assert.rejects(cut.text(), (error: unknown) => error instanceof OhttpError && error.code === 'incomplete');
  const swapped = [...parts];
  [swapped[2], swapped[3]] = [swapped[3]!, swapped[2]!];
  const reordered = await open(concat(swapped));
  await assert.rejects(reordered.text(), (error: unknown) => error instanceof OhttpError && error.code === 'invalid-response');
});

test('ohttp vectors: an empty non-final chunk fails as a decryption error', async () => {
  // Sealed here from the response secret, by RFC 9458 §4.4 and chunked OHTTP §6.2.
  const kdf = KDF_HKDF_SHA256();
  const aead = AEAD_AES_256_GCM();
  const nonce = new Uint8Array(32).fill(1);
  const prk = await kdf.Extract(concat([requestEnc, nonce]), secret);
  const key = await kdf.Expand(prk, enc.encode('key'), 32);
  const base = await kdf.Expand(prk, enc.encode('nonce'), 12);
  const chunk = async (counter: number, plaintext: Uint8Array, final: boolean) => {
    const chunkNonce = base.slice();
    chunkNonce[11]! ^= counter;
    return frameChunk(await aead.Seal(key, chunkNonce, final ? enc.encode('final') : new Uint8Array(0), plaintext), final);
  };
  const bhttp = new BHttpResponseStreamEncoder();
  const response = concat([bhttp.encodePreamble(204, new Headers()), bhttp.encodeEnd()]);
  assert.equal((await open(concat([nonce, await chunk(0, response, true)]))).status, 204);
  const withEmpty = concat([nonce, await chunk(0, new Uint8Array(0), false), await chunk(1, response, true)]);
  await assert.rejects(open(withEmpty), (error: unknown) => error instanceof OhttpError && error.code === 'invalid-response');
});

test('ohttp vectors: the relay event stream carries the chunked response', async () => {
  // The block drops the blank line that ends the last event.
  const wire = enc.encode(`${text('relay_events')}\n\n`);
  const events = stream(wire, 13).pipeThrough(relayChunks());
  const joined: Uint8Array[] = [];
  for await (const chunk of events) joined.push(chunk);
  assert.equal(toHex(concat(joined)), toHex(hex('response_stream')));
  const opened = await open(stream(wire, 13).pipeThrough(relayChunks()));
  assert.match(await opened.text(), /data: \[DONE\]/);
});
