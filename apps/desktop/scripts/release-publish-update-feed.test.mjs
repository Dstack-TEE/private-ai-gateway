import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { desktopTargets } from "./release-artifacts.mjs";

test("publishing an already promoted stable release seeds its missing installer version once", { skip: process.platform === "win32" }, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-update-feed-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const version = "1.2.3";
  const tag = `desktop-v${version}`;
  const download = "https://github.com/fixture/repo/releases/download";
  const prefix = `${download}/${tag}/`;
  const manifest = {
    version, channel: "stable",
    platforms: Object.fromEntries(desktopTargets.map((target) => [target, { signature: "fixture", url: `${prefix}${target}` }])),
  };
  const upload = path.join(root, "upload.json");
  await writeFile(path.join(root, "gh"), `#!/bin/sh
case "$1 $2" in
  'release view') printf '%s\\n' '${JSON.stringify({ tagName: tag, isDraft: false, isPrerelease: false })}' ;;
  'api repos/fixture/repo/releases/tags/desktop-updates-stable')
    printf '%s\\n' '{"tag_name":"desktop-updates-stable","draft":false,"immutable":false,"assets":[{"name":"latest.json"}]}' ;;
  *) exit 1 ;;
esac
`, { mode: 0o755 });
  await writeFile(path.join(root, "aws"), `#!/usr/bin/env node
const { readFileSync, writeFileSync } = require("node:fs");
writeFileSync(${JSON.stringify(upload)}, JSON.stringify({ args: process.argv.slice(2), body: readFileSync(0, "utf8") }), { flag: "wx" });
`, { mode: 0o755 });
  const fixture = `
import { existsSync } from "node:fs";
const manifest = ${JSON.stringify(manifest)};
globalThis.fetch = async (url, { method } = {}) => {
  const pkg = "https://pkg.redpill.ai/desktop";
  if (url === "${prefix}latest.json" || url === "${download}/desktop-updates-stable/latest.json" ||
      url === pkg + "/stable/latest.json" || url === pkg + "/beta/latest.json") return Response.json(manifest);
  if (method === "HEAD" && Object.values(manifest.platforms).some((entry) => entry.url === url)) return new Response();
  if (url === pkg + "/stable/latest-version" && !existsSync(${JSON.stringify(upload)})) return new Response(null, { status: 404 });
  if (url === pkg + "/stable/latest-version" || url === pkg + "/beta/latest-version") return new Response(manifest.version + "\\n");
  throw new Error("Unexpected request: " + url);
};
`;
  const endpoint = "https://r2.example.invalid";
  const publisher = fileURLToPath(new URL("./publish-update-feed.mjs", import.meta.url));
  const run = () => execFileSync(process.execPath, ["--import", `data:text/javascript,${encodeURIComponent(fixture)}`, publisher], {
    env: { ...process.env, PATH: `${root}${path.delimiter}${process.env.PATH}`, GH_REPO: "fixture/repo", TAG: tag,
      PKG_REPO_R2_ENDPOINT: endpoint, PKG_REPO_R2_BUCKET: "fixture" },
  });
  run();
  assert.deepEqual(JSON.parse(await readFile(upload, "utf8")), {
    args: ["--endpoint-url", endpoint, "s3", "cp", "--only-show-errors", "--cache-control", "no-cache",
      "--content-type", "text/plain", "-", "s3://fixture/desktop/stable/latest-version"],
    body: `${version}\n`,
  });
  run();
});
