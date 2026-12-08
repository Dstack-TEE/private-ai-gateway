import assert from "node:assert/strict";
import { createServer } from "node:http";
import { existsSync } from "node:fs";
import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawn } from "node:child_process";
import { test } from "node:test";
import { assertPublishedVersion } from "./update-feeds.mjs";

const script = new URL("./publish-update-feed.mjs", import.meta.url);
const bridgeKey = "desktop-updates-stable/latest.json";
const bridgePath = `/releases/download/${bridgeKey}`;
const targets = [
  "darwin-aarch64", "darwin-x86_64", "windows-x86_64", "windows-aarch64",
  "linux-x86_64-deb", "linux-x86_64-rpm", "linux-aarch64-deb", "linux-aarch64-rpm",
];

function runScript(env, args = []) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [script.pathname, ...args], { env, timeout: 15_000 });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (chunk) => { stdout += chunk; });
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    child.on("close", (status, signal) => resolve({ status, signal, stdout, stderr }));
  });
}

async function fixture(t, { immutable = false, mismatchKey, bridgeResponses = [] } = {}) {
  const root = await mkdtemp(path.join(tmpdir(), "desktop-update-feed-test-"));
  const stateFile = path.join(root, "state.json");
  const bridgeState = path.join(root, "bridge-uploaded");
  const bridgeReadbacks = [];
  await writeFile(stateFile, JSON.stringify({ r2: {} }));
  t.after(() => rm(root, { recursive: true, force: true }));

  const manifest = {
    version: "0.13.0",
    channel: "stable",
    platforms: Object.fromEntries(targets.map((target) => [target, {
      signature: "signature",
      url: `/releases/download/desktop-v0.13.0/artifacts/${target}`,
    }])),
  };
  const server = createServer(async (request, response) => {
    const url = new URL(request.url, "http://127.0.0.1");
    if (request.method === "HEAD" && url.pathname.startsWith("/releases/download/desktop-v0.13.0/artifacts/")) {
      response.writeHead(200).end();
      return;
    }
    if (url.pathname === "/releases/download/desktop-v0.13.0/latest.json") {
      response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify(manifest));
      return;
    }
    if (url.pathname === bridgePath) {
      if (!existsSync(bridgeState)) {
        response.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ version: "0.12.0" }));
        return;
      }
      const { status = 200, version = manifest.version, disconnect } = bridgeResponses[bridgeReadbacks.length] ?? {};
      bridgeReadbacks.push(request.url);
      if (disconnect) {
        response.writeHead(200, { "content-length": 100 }).flushHeaders();
        response.socket.end("{");
        return;
      }
      response.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify({ version }));
      return;
    }
    const state = JSON.parse(await readFile(stateFile, "utf8"));
    const body = state.r2[url.pathname.slice(1)];
    if (body === undefined) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200).end(body);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => server.close());
  const { port } = server.address();
  for (const target of targets) manifest.platforms[target].url = `http://127.0.0.1:${port}/releases/download/desktop-v0.13.0/artifacts/${target}`;

  const gh = path.join(root, "gh");
  await writeFile(gh, `#!/usr/bin/env node
const fs = require("node:fs");
const [command, subcommand] = process.argv.slice(2);
if (command === "release" && subcommand === "view") {
  process.stdout.write(JSON.stringify({ tagName: "desktop-v0.13.0", isDraft: false, isPrerelease: false }));
} else if (command === "api") {
  process.stdout.write(JSON.stringify({ tag_name: "desktop-updates-stable", draft: false, immutable: ${immutable}, assets: [{ name: "latest.json" }] }));
} else if (command === "release" && subcommand === "upload") {
  fs.writeFileSync(process.env.BRIDGE_STATE, "uploaded");
  process.exit(0);
} else {
  process.exit(1);
}
`);
  await chmod(gh, 0o700);
  const aws = path.join(root, "aws");
  await writeFile(aws, `#!/usr/bin/env node
const fs = require("node:fs");
const stateFile = process.env.FEED_STATE;
const key = process.argv.at(-1).replace(/^s3:\\/\\//, "").replace(/^[^/]+\\//, "");
let body = fs.readFileSync(0, "utf8");
if (key === process.env.MISMATCH_KEY) body = key.endsWith("latest-version") ? "0.12.0\\n" : JSON.stringify({ version: "0.12.0" });
const state = JSON.parse(fs.readFileSync(stateFile, "utf8"));
state.r2[key] = body;
fs.writeFileSync(stateFile, JSON.stringify(state));
`);
  await chmod(aws, 0o700);
  return {
    bridgeReadbacks,
    stateFile,
    env: {
      GH_REPO: "Dstack-TEE/private-ai-gateway",
      TAG: "desktop-v0.13.0",
      PKG_REPO_R2_ENDPOINT: "http://r2.test",
      PKG_REPO_R2_BUCKET: "bucket",
      PKG_REPO_R2_PUBLIC_ROOT: `http://127.0.0.1:${port}`,
      GITHUB_RELEASES_ROOT: `http://127.0.0.1:${port}/releases/download`,
      FEED_STATE: stateFile,
      BRIDGE_STATE: bridgeState,
      ...(mismatchKey ? { MISMATCH_KEY: mismatchKey } : {}),
      PATH: `${root}${path.delimiter}${process.env.PATH}`,
    },
  };
}

test("an immutable legacy bridge does not block R2 feeds", async (t) => {
  const { env, stateFile } = await fixture(t, { immutable: true });
  const r2 = await runScript(env);
  assert.equal(r2.status, 0, r2.stderr);
  const state = JSON.parse(await readFile(stateFile, "utf8"));
  assert.equal(JSON.parse(state.r2["desktop/stable/latest.json"]).version, "0.13.0");
  assert.equal(JSON.parse(state.r2["desktop/beta/latest.json"]).version, "0.13.0");
  assert.equal(state.r2["desktop/beta/latest-version"].trim(), "0.13.0");
  const bridge = await runScript(env, ["--bridge"]);
  assert.notEqual(bridge.status, 0);
  assert.match(bridge.stderr, /Legacy bridge publish failed/);
});

test("bridge-only mode polls the public feed until it serves the uploaded version", async (t) => {
  for (const [name, firstResponse] of [
    ["stale version", { version: "0.12.0" }],
    ["HTTP 503", { status: 503 }],
    ["connection dropped during response", { disconnect: true }],
  ]) {
    await t.test(name, async (t) => {
      const { env, stateFile, bridgeReadbacks } = await fixture(t, { bridgeResponses: [firstResponse] });
      const result = await runScript(env, ["--bridge"]);
      assert.equal(result.status, 0, result.stderr);
      assert.match(result.stdout, /Advanced legacy stable feed to 0\.13\.0/);
      assert.deepEqual(bridgeReadbacks, [bridgePath, bridgePath]);
      assert.deepEqual(JSON.parse(await readFile(stateFile, "utf8")), { r2: {} });
    });
  }
});

test("a persistently stale bridge fails with the last observed version at the deadline", { timeout: 2_000 }, async () => {
  let reads = 0;
  await assert.rejects(assertPublishedVersion(bridgeKey, "0.13.0", async () => {
    reads++;
    return "0.12.0";
  }, { timeoutMs: 400, intervalMs: 10 }), {
    message: `Read-back mismatch for ${bridgeKey}: expected 0.13.0, served 0.12.0`,
  });
  assert.ok(reads > 1);
});

test("the deadline reports the last transient error and last served version", { timeout: 2_000 }, async () => {
  const failure = new Error("HTTP 503");
  let reads = 0;
  await assert.rejects(assertPublishedVersion(bridgeKey, "0.13.0", async () => {
    if (++reads === 1) return "0.12.0";
    throw failure;
  }, { timeoutMs: 400, intervalMs: 10, shouldRetry: (error) => error === failure }), {
    message: `Read-back mismatch for ${bridgeKey}: expected 0.13.0, last read failed: HTTP 503 (last served 0.12.0)`,
    cause: failure,
  });
});

test("a served R2 version mismatch fails after upload", async (t) => {
  const { env } = await fixture(t, { mismatchKey: "desktop/stable/latest.json" });
  const result = await runScript(env);
  assert.notEqual(result.status, 0);
  assert.match(result.stderr, /Read-back mismatch for desktop\/stable\/latest\.json/);
});
