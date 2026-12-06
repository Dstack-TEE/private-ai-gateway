import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { checkFeeds } from "./release-check-feeds.mjs";

const stable = "0.13.0";
const beta = "0.14.0-beta.2";

async function fixture(t, { betaVersion = beta, overrides = {} } = {}) {
  const files = {
    "/desktop/stable/latest.json": JSON.stringify({ version: stable }),
    "/desktop/stable/latest-version": `${stable}\n`,
    "/desktop/beta/latest.json": JSON.stringify({ version: betaVersion }),
    "/desktop/beta/latest-version": `${betaVersion}\n`,
    ...overrides,
  };
  const server = createServer((request, response) => {
    const body = files[request.url];
    if (body === null) return request.socket.destroy();
    if (body === undefined) response.statusCode = 404;
    response.end(body);
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  t.after(() => new Promise((resolve) => server.close(resolve)));
  return `http://127.0.0.1:${server.address().port}`;
}

test("accepts matching feeds with the newer beta prerelease", async (t) => {
  await checkFeeds(`desktop-v${stable}`, `desktop-v${beta}`, await fixture(t));
});

test("accepts a stable release in beta when it supersedes the latest prerelease", async (t) => {
  const root = await fixture(t, { betaVersion: stable });
  await checkFeeds(`desktop-v${stable}`, "desktop-v0.13.0-beta.2", root);
});

test("rejects an older stable manifest or beta installer version", async (t) => {
  for (const [path, body, message] of [
    ["/desktop/stable/latest.json", '{"version":"0.12.2"}', "serves 0.12.2, expected latest stable 0.13.0"],
    ["/desktop/beta/latest-version", "0.14.0-beta.1\n", "serves 0.14.0-beta.1, expected at least 0.14.0-beta.2"],
  ]) {
    await t.test(path, async (t) => {
      const root = await fixture(t, { overrides: { [path]: body } });
      await assert.rejects(checkFeeds(`desktop-v${stable}`, `desktop-v${beta}`, root), {
        message: `${root}${path} ${message}`,
      });
    });
  }
});

test("identifies malformed, missing, and unreachable feed files", async (t) => {
  for (const [path, body, message] of [
    ["/desktop/stable/latest.json", "{", /Invalid feed at .*\/stable\/latest\.json: invalid JSON/],
    ["/desktop/beta/latest-version", "\n", /Invalid feed at .*\/beta\/latest-version: Release version must be/],
    ["/desktop/beta/latest.json", undefined, /\/beta\/latest\.json returned HTTP 404/],
    ["/desktop/beta/latest.json", null, /Cannot reach .*\/beta\/latest\.json: fetch failed/],
  ]) {
    await t.test(String(message), async (t) => {
      const root = await fixture(t, { overrides: { [path]: body } });
      await assert.rejects(checkFeeds(`desktop-v${stable}`, `desktop-v${beta}`, root), message);
    });
  }
});
