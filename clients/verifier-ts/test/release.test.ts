/**
 * Release matching against a genuine report recorded from api.redpill.ai and
 * the measurements.json of the release it ran (gateway-stable-2026-12-24).
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test, type TestContext } from 'node:test';
import { AciFormatError, reportTranscript, type GatewayMeasurements, type TranscriptOptions } from '../src/index.js';
import { connectAci } from '../src/node/index.js';
import { createOhttpFetch } from '../src/ohttp.js';
import { replayCollateral, type RecordedAttestation } from './recorded-attestation.js';

const load = (name: string): unknown =>
  JSON.parse(readFileSync(new URL(`../../test/fixtures/${name}`, import.meta.url), 'utf8'));
const recorded = load('gateway_attestation.json') as RecordedAttestation;
const published = load('gateway_measurements.json') as GatewayMeasurements;

/** The published release with some values replaced. */
function release(name: string, os: Partial<GatewayMeasurements['os']>, composeHash = published.app.compose_hash) {
  return {
    ...published,
    release: name,
    app: { ...published.app, compose_hash: composeHash },
    os: { ...published.os, ...os },
  };
}

async function verify(t: TestContext, options: TranscriptOptions, report = recorded.report) {
  const transcript = await reportTranscript(report, recorded.nonce, {
    ...(await replayCollateral(t, recorded)),
    ...options,
  });
  const line = (id: string) => transcript.lines.find((entry) => entry.id === id);
  // Every case runs on a genuine quote, so only the release decides.
  assert.equal(line('id-1')?.status, 'pass', line('id-1')?.detail);
  assert.equal(line('id-2')?.status, 'pass', line('id-2')?.detail);
  return { transcript, id4: line('id-4'), note: line('id-4-note') };
}

test('release: a genuine report matches its published release as a whole', async (t) => {
  const { transcript, id4, note } = await verify(t, { acceptedReleases: [published] });
  assert.equal(id4?.status, 'pass', id4?.detail);
  assert.match(id4?.detail ?? '', /boot measurements match gateway-stable-2026-12-24/);
  assert.equal(note, undefined);
  assert.equal(transcript.verdict.verified, true);
});

test('release: during a rollout the old and the new release are both accepted', async (t) => {
  const next = release('gateway-stable-2026-12-28', {}, '11'.repeat(32));
  assert.equal((await verify(t, { acceptedReleases: [next, published] })).id4?.status, 'pass');
});

const flip = (hex: string) => (hex.startsWith('0') ? '1' : '0') + hex.slice(1);
const wrong: [string, GatewayMeasurements, RegExp][] = [
  ['compose hash', release('r', {}, '11'.repeat(32)), /is not in an accepted release/],
  ...(['image_hash', 'mrtd', 'rtmr0', 'rtmr1', 'rtmr2'] as const).map(
    (field): [string, GatewayMeasurements, RegExp] => [
      field,
      release('r', { [field]: flip(published.os[field]) }),
      new RegExp(`differ from r \\(os\\.${field}\\)`),
    ],
  ),
  ['vCPU count', release('r', { vcpus: published.os.vcpus * 2 }), /os\.vcpus/],
  ['memory size', release('r', { memory_bytes: published.os.memory_bytes * 2 }), /os\.memory_bytes/],
];
for (const [name, accepted, detail] of wrong) {
  test(`release: a different ${name} is rejected`, async (t) => {
    const { transcript, id4 } = await verify(t, { acceptedReleases: [accepted] });
    assert.equal(id4?.status, 'fail');
    assert.match(id4?.detail ?? '', detail);
    assert.equal(transcript.verdict.verified, false);
  });
}

test('release: values from two releases do not combine', async (t) => {
  const { id4 } = await verify(t, {
    acceptedReleases: [release('a', { rtmr1: flip(published.os.rtmr1) }), release('b', {}, '11'.repeat(32))],
  });
  assert.equal(id4?.status, 'fail');
});

test('release: a stated VM shape does not replace RTMR0', async (t) => {
  const report = structuredClone(recorded.report);
  const evidence = report.attestation.evidence as { vm_config: string };
  evidence.vm_config = JSON.stringify({ ...JSON.parse(evidence.vm_config), cpu_count: 32 });
  const other = release('r', { vcpus: 32, rtmr0: flip(published.os.rtmr0) });
  const { id4 } = await verify(t, { acceptedReleases: [other] }, report);
  assert.equal(id4?.status, 'fail');
  assert.match(id4?.detail ?? '', /\(os\.rtmr0\)/);
});

test('release: missing or inconsistent vm_config fails closed', async (t) => {
  for (const vmConfig of [undefined, '{', JSON.stringify({ os_image_hash: '11'.repeat(32) })]) {
    const report = structuredClone(recorded.report);
    (report.attestation.evidence as Record<string, unknown>).vm_config = vmConfig;
    assert.equal((await verify(t, { acceptedReleases: [published] }, report)).id4?.status, 'fail');
    t.mock.restoreAll();
  }
});

test('release: a compose-only pin still passes and says what it did not check', async (t) => {
  const warn = t.mock.method(console, 'warn', () => {});
  const options = { acceptedComposeHashes: [published.app.compose_hash] };
  const { transcript, id4, note } = await verify(t, options);
  await reportTranscript(recorded.report, recorded.nonce, { ...options, pccsUrl: 'http://127.0.0.1:1' });
  assert.equal(id4?.status, 'pass');
  assert.equal(note?.status, 'skip');
  assert.equal(transcript.verdict.verified, true);
  assert.match(transcript.verdict.line, /boot measurements not checked/);
  assert.equal(warn.mock.callCount(), 1);
});

test('release: a compose pin and a release must both accept the report', async (t) => {
  const { id4 } = await verify(t, { acceptedReleases: [published], acceptedComposeHashes: ['11'.repeat(32)] });
  assert.equal(id4?.status, 'fail');
});

test('release: an empty or malformed list is refused by every entry point', async () => {
  const noRtmr0 = structuredClone(published) as { os: Partial<GatewayMeasurements['os']> };
  delete noRtmr0.os.rtmr0;
  for (const acceptedReleases of [[], [noRtmr0], [release('r', { mrtd: 'ab' })], [{ ...published, schema: 'x' }]] as GatewayMeasurements[][]) {
    await assert.rejects(reportTranscript(recorded.report, recorded.nonce, { acceptedReleases }), AciFormatError);
    await assert.rejects(connectAci({ baseURL: 'https://gateway.example/v1', policy: { acceptedReleases } }), {
      code: 'invalid_policy',
    });
    assert.throws(() => createOhttpFetch({ gateway: 'https://gateway.example', acceptedReleases }), AciFormatError);
  }
});
