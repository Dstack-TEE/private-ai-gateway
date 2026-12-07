import assert from "node:assert/strict";
import { createServer } from "node:http";
import test from "node:test";
import { waitForNpmTarballs } from "../e2e/wait-for-npm-tarballs.mjs";

const version = "0.14.0-beta.1";
const wrapper = `/private-ai-proxy/-/private-ai-proxy-${version}.tgz`;
const payload = `/private-ai-proxy/-/private-ai-proxy-${version}-linux-x64.tgz`;

async function registryFixture(t, statusFor) {
  const requests = [];
  const server = createServer((request, response) => {
    requests.push({ method: request.method, url: request.url });
    response.writeHead(statusFor(request.url, requests.length)).end("fixture");
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  t.after(() => {
    server.close();
    server.closeAllConnections();
  });
  return { registry: `http://127.0.0.1:${server.address().port}`, requests };
}

test("waits for the exact wrapper and Linux payload GETs to return 200", async (t) => {
  const { registry, requests } = await registryFixture(t, (url, attempt) => {
    if (url === wrapper && attempt >= 3) return 200;
    if (url === payload && attempt >= 5) return 200;
    return 404;
  });
  await waitForNpmTarballs(version, { registry, timeoutMs: 2_000, intervalMs: 5 });
  assert.deepEqual(requests, [wrapper, payload, wrapper, payload, payload]
    .map((url) => ({ method: "GET", url })));
});

test("a missing tarball fails at the deadline even after the other responds", async (t) => {
  const { registry } = await registryFixture(t, (url) => url === wrapper ? 200 : 404);
  await assert.rejects(waitForNpmTarballs(version, { registry, timeoutMs: 400, intervalMs: 10 }),
    { message: `Timed out waiting for HTTP 200 from ${registry}${payload}` });
});

test("an unrelated HTTP error fails immediately", async (t) => {
  const { registry, requests } = await registryFixture(t, () => 403);
  await assert.rejects(waitForNpmTarballs(version, { registry }), { message: `${registry}${wrapper}: HTTP 403` });
  assert.equal(requests.length, 1);
});
