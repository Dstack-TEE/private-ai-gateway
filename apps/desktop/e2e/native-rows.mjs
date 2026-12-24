import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";

import { artifactName } from "../scripts/release-artifacts.mjs";
import { versionRelease } from "../scripts/release-channel.mjs";

const { GITHUB_EVENT_NAME, GITHUB_OUTPUT, GITHUB_REPOSITORY, ROW, TAG, EXPLICIT_TAG, PACKAGE_SOURCE } = process.env;
assert.ok(PACKAGE_SOURCE === "artifacts" || PACKAGE_SOURCE === "published", "Expected a native package source");
const rows = [
  ["macos-arm64", "macos-26", "dmg"],
  ["macos-x64", "macos-26-intel", "dmg"],
  ["windows-x64", "windows-2025", "nsis"],
  ["windows-arm64", "windows-11-arm", "nsis"],
  ["macos-arm64", "macos-26", "homebrew"],
  ["macos-x64", "macos-26-intel", "homebrew"],
  ["windows-x64", "windows-2025", "script"],
  ["windows-arm64", "windows-11-arm", "script"],
  ["windows-x64", "windows-2025", "winget", "windows-winget"],
].map(([platform, runner, method, name = `${platform}-${method}`]) => ({ platform, runner, method, name }))
  // Intel Macs are deprecated: test them before a release, not every night.
  .filter(({ platform }) => GITHUB_EVENT_NAME !== "schedule" || platform !== "macos-x64");
const selected = rows.filter(({ name, method }) => name === ROW || (method !== "winget" && (!ROW || ROW === "native")));
assert.ok(selected.length, `Unknown macOS or Windows install row ${ROW}`);

const explicitTag = EXPLICIT_TAG === "true";
const publishedSource = PACKAGE_SOURCE === "published";
const desktop = selected.filter(({ method }) => method === "dmg" || method === "nsis");
const artifacts = publishedSource ? [] : selected.filter((row) =>
  desktop.includes(row) || row.method === "winget" || row.method === "script");
const published = publishedSource && explicitTag ? [...desktop] : [];
const candidates = publishedSource ? selected.filter((row) => !desktop.includes(row) && row.method !== "winget") : [];
if (candidates.length) {
  const { version, prerelease } = versionRelease(TAG.slice("desktop-v".length));
  const release = JSON.parse(execFileSync("gh", ["release", "view", TAG, "--repo", GITHUB_REPOSITORY,
    "--json", "assets"], { encoding: "utf8" }));
  const assets = new Set(release.assets.map(({ name }) => name));
  for (const row of candidates) {
    if (row.method === "homebrew" && prerelease) {
      console.log(`::notice::Skipping ${row.name}: Homebrew only carries stable releases; requested ${TAG}`);
      continue;
    }
    const [platform, arch] = row.platform.split("-");
    const name = artifactName({ version, platform, arch, cli: true, suffix: platform === "macos" ? ".tar.gz" : ".zip" });
    const missingAsset = [name, ...(row.method === "script" ? ["SHA256SUMS"] : [])]
      .find((asset) => !assets.has(asset));
    if (missingAsset) {
      const reason = `${TAG} has no ${missingAsset}`;
      assert.ok(!explicitTag || row.method === "homebrew", `${row.name}: ${reason}`);
      console.log(`::notice::Skipping ${row.name}: ${reason}`);
      continue;
    }
    const url = row.method === "homebrew"
      ? "https://raw.githubusercontent.com/Dstack-TEE/homebrew-private-ai/main/Formula/private-ai-proxy.rb"
      : "https://redpill.ai/private-ai-proxy/install.ps1";
    const response = await fetch(url, { signal: AbortSignal.timeout(30_000) });
    if (response.status === 404 || response.status === 410) {
      assert.ok(!explicitTag || row.method === "homebrew", `${row.name}: ${url} is unavailable`);
      console.log(`::notice::Skipping ${row.name}: ${url} is unavailable`);
      continue;
    }
    assert.ok(response.ok, `Could not check ${row.method} availability: HTTP ${response.status}`);
    const channel = row.method === "homebrew" ? await response.text() : null;
    if (channel !== null && !channel.includes(`/releases/download/${TAG}/${name}`)) {
      console.log(`::notice::Skipping ${row.name}: Homebrew tap does not carry ${TAG}`);
      continue;
    }
    if (channel === null) await response.body?.cancel();
    published.push(row);
  }
}

const platforms = [...new Set(artifacts.map(({ platform }) => platform))];
for (const [name, value] of Object.entries({ artifacts, platforms, published })) {
  appendFileSync(GITHUB_OUTPUT, `${name}=${JSON.stringify(value)}\n`);
}
