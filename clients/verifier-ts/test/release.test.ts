/**
 * Release matching against a genuine report recorded from api.redpill.ai and
 * the measurements.json of the release it ran (gateway-stable-2026-12-24).
 */
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test, type TestContext } from 'node:test';
import { AciFormatError, reportTranscript, type GatewayMeasurements, type TranscriptOptions } from '../src/index.js';
import { connectAci } from '../src/node/index.js';
import { OHTTP_KEY_ALGO } from '../src/ohttp/algo.js';
import { createOhttpFetch } from '../src/ohttp.js';
import { matchRelease } from '../src/release.js';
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
  assert.match(id4?.detail ?? '', /TLS keys match gateway-stable-2026-12-24/);
  assert.equal(note, undefined);
  assert.equal(transcript.verdict.verified, true);
});

test('release: during a rollout the old and the new release are both accepted', async (t) => {
  const next = release('gateway-stable-2026-12-28', {}, '11'.repeat(32));
  assert.equal((await verify(t, { acceptedReleases: [next, published] })).id4?.status, 'pass');
});

const flip = (hex: string) => (hex.startsWith('0') ? '1' : '0') + hex.slice(1);
const ca = published.kms.ca_public_key!;
const host = 'tee.redpill.ai';
const v1: GatewayMeasurements = { ...published, schema: 'gateway-measurements/v1', kms: { root_key: ca } };
const wrong: [string, GatewayMeasurements, RegExp][] = [
  ['compose hash', release('r', {}, '11'.repeat(32)), /is not in an accepted release/],
  ...(['image_hash', 'mrtd', 'rtmr0', 'rtmr1', 'rtmr2'] as const).map(
    (field): [string, GatewayMeasurements, RegExp] => [
      field,
      release('r', { [field]: flip(published.os[field]) }),
      new RegExp(`differs from r \\(os\\.${field}\\)`),
    ],
  ),
  ['vCPU count', release('r', { vcpus: published.os.vcpus * 2 }), /os\.vcpus/],
  ['memory size', release('r', { memory_bytes: published.os.memory_bytes * 2 }), /os\.memory_bytes/],
  ['app ID', { ...published, app: { ...published.app, app_id: flip(published.app.app_id) } }, /\(app\.app_id\)/],
  ['KMS CA key', { ...published, kms: { ...published.kms, ca_public_key: flip(ca) } }, /\(kms\.ca_public_key\)/],
  ['v1 KMS CA key', { ...v1, kms: { root_key: flip(ca) } }, /\(kms\.root_key\)/],
  ['TLS key', { ...published, tls: { ...published.tls, [host]: flip(published.tls![host]!) } }, /\(tls\.tee\.redpill\.ai\)/],
  ['TLS hostname', { ...published, tls: { ...published.tls, 'other.example': '11'.repeat(32) } }, /\(tls\.other\.example\)/],
];
for (const [name, accepted, detail] of wrong) {
  test(`release: a different ${name} is rejected`, async (t) => {
    const { transcript, id4 } = await verify(t, { acceptedReleases: [accepted] });
    assert.equal(id4?.status, 'fail');
    assert.match(id4?.detail ?? '', detail);
    assert.equal(transcript.verdict.verified, false);
  });
}

test('release: a v1 file names the KMS CA key root_key', async (t) => {
  assert.equal((await verify(t, { acceptedReleases: [v1] })).id4?.status, 'pass');
});

test('release: editing the app or key provider event breaks the RTMR3 replay', async (t) => {
  for (const name of ['app-id', 'key-provider']) {
    const report = structuredClone(recorded.report);
    const evidence = report.attestation.evidence as { event_log: string };
    const events = JSON.parse(evidence.event_log) as { event: string; event_payload: string }[];
    const event = events.find((entry) => entry.event === name)!;
    event.event_payload = flip(event.event_payload);
    evidence.event_log = JSON.stringify(events);
    const { id4 } = await verify(t, { acceptedReleases: [published] }, report);
    assert.equal(id4?.status, 'fail');
    assert.match(id4?.detail ?? '', /digest does not match/);
    t.mock.restoreAll();
  }
});

test('release: a key provider other than a KMS, or none, is an error', () => {
  const hash = published.app.compose_hash;
  const edit = (payload: string | undefined) => {
    const report = structuredClone(recorded.report);
    const evidence = report.attestation.evidence as { event_log: string };
    const events = (JSON.parse(evidence.event_log) as { event: string; event_payload: string }[]).flatMap((entry) =>
      entry.event !== 'key-provider' ? [entry] : payload === undefined ? [] : [{ ...entry, event_payload: payload }],
    );
    evidence.event_log = JSON.stringify(events);
    return report;
  };
  const hex = (value: string) => Buffer.from(value).toString('hex');
  assert.deepEqual(matchRelease(edit(hex(JSON.stringify({ name: 'kms', id: ca }))), hash, [published]), {
    release: published.release,
  });
  for (const payload of [undefined, '', hex('{'), hex(JSON.stringify({ name: 'local-sgx', id: ca })), hex('{"name":"kms"}')]) {
    assert.throws(() => matchRelease(edit(payload), hash, [published]), AciFormatError);
  }
});

test('release: a TLS key without a domain applies to every hostname', () => {
  const report = structuredClone(recorded.report);
  const keyset = report.attestation.workload_keyset as { tls_public_keys: object[] };
  keyset.tls_public_keys.push({ spki_sha256: '11'.repeat(32) });
  assert.ok('mismatch' in matchRelease(report, published.app.compose_hash, [published]));
});

test('release: a sealed service and a gateway never match each other', () => {
  const { tls: _tls, ...noTls } = published;
  const sealed: GatewayMeasurements = { ...noTls, schema: 'sealed-service-measurements/v1' };
  const hash = published.app.compose_hash;
  const { workload_keyset: recordedKeyset } = recorded.report.attestation;
  const withKeyset = (keys: object) => {
    const report = structuredClone(recorded.report);
    report.attestation.workload_keyset = { ...(recordedKeyset as object), ...keys } as typeof recordedKeyset;
    return report;
  };
  const ohttp = [{ algo: OHTTP_KEY_ALGO, public_key: 'ab' }];
  const other = [{ algo: 'x25519-aes-256-gcm-hkdf-sha256', public_key: 'ab' }];
  const service = withKeyset({ tls_public_keys: [], e2ee_public_keys: ohttp });

  for (const report of [service, withKeyset({ tls_public_keys: undefined, e2ee_public_keys: ohttp })]) {
    assert.deepEqual(matchRelease(report, hash, [sealed]), { release: published.release });
  }
  const otherBoot = { ...sealed, os: { ...sealed.os, rtmr1: flip(sealed.os.rtmr1) } };
  assert.match(JSON.stringify(matchRelease(service, hash, [otherBoot])), /\(os\.rtmr1\)/);
  assert.match(JSON.stringify(matchRelease(service, hash, [published])), /tls\.tee\.redpill\.ai/);

  assert.match(JSON.stringify(matchRelease(recorded.report, hash, [noTls as GatewayMeasurements])), /\(tls\)/);
  for (const report of [
    recorded.report,
    withKeyset({ e2ee_public_keys: ohttp }),
    withKeyset({ tls_public_keys: [], e2ee_public_keys: other }),
    withKeyset({ tls_public_keys: [], e2ee_public_keys: [] }),
  ]) {
    assert.match(JSON.stringify(matchRelease(report, hash, [sealed])), /\(tls\)/);
  }
});

test('release: only a sealed service may leave out its TLS keys', () => {
  const { tls, ...noTls } = published;
  const sealed = { ...noTls, schema: 'sealed-service-measurements/v1' };
  const accept = (entry: object) =>
    createOhttpFetch({ gateway: 'https://service.example', acceptedReleases: [entry as GatewayMeasurements] });
  accept(sealed);
  for (const entry of [noTls, { ...v1, tls: undefined }, { ...sealed, tls }, { ...sealed, tls: {} }]) {
    assert.throws(() => accept(entry), /invalid tls/);
  }
});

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

test('release: a policy without the evidence it needs fails offline too', async (t) => {
  const report = structuredClone(recorded.report);
  delete (report.attestation.evidence as Record<string, unknown>).app_compose;
  for (const policy of [
    { acceptedReleases: [published] },
    { acceptedComposeHashes: [published.app.compose_hash] },
  ]) {
    const { transcript, id4 } = await verify(t, policy, report);
    assert.equal(id4?.status, 'fail');
    assert.equal(transcript.verdict.verified, false);
    t.mock.restoreAll();
  }
  // Without a policy, an offline audit keeps the skip.
  assert.equal((await verify(t, {}, report)).id4?.status, 'skip');
});

test('release: a compose pin and a release must both accept the report', async (t) => {
  const { id4 } = await verify(t, { acceptedReleases: [published], acceptedComposeHashes: ['11'.repeat(32)] });
  assert.equal(id4?.status, 'fail');
});

test('release: an empty or malformed list is refused by every entry point', async () => {
  const noRtmr0 = structuredClone(published) as { os: Partial<GatewayMeasurements['os']> };
  delete noRtmr0.os.rtmr0;
  const { kms: _kms, ...noKms } = published;
  for (const acceptedReleases of [[], [noRtmr0], [noKms], [{ ...published, tls: {} }], [{ ...published, app: { compose_hash: published.app.compose_hash } }], [release('r', { mrtd: 'ab' })], [{ ...published, schema: 'x' }]] as GatewayMeasurements[][]) {
    await assert.rejects(reportTranscript(recorded.report, recorded.nonce, { acceptedReleases }), AciFormatError);
    await assert.rejects(connectAci({ baseURL: 'https://gateway.example/v1', policy: { acceptedReleases } }), {
      code: 'invalid_policy',
    });
    assert.throws(() => createOhttpFetch({ gateway: 'https://gateway.example', acceptedReleases }), AciFormatError);
  }
});
