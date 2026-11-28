import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { appendFileSync } from "node:fs";

import { artifactName } from "../scripts/release-artifacts.mjs";

const { GITHUB_OUTPUT, GITHUB_REPOSITORY, ROW, TAG } = process.env;
const rows = [
  ["macos-arm64", "macos-26", "dmg"],
  ["macos-x64", "macos-26-intel", "dmg"],
  ["windows-x64", "windows-2025", "nsis"],
  ["windows-arm64", "windows-11-arm", "nsis"],
  ["windows-x64", "windows-2025", "winget"],
  ["windows-arm64", "windows-11-arm", "winget"],
  ["macos-arm64", "macos-26", "homebrew"],
  ["macos-x64", "macos-26-intel", "homebrew"],
  ["windows-x64", "windows-2025", "script"],
  ["windows-arm64", "windows-11-arm", "script"],
].map(([platform, runner, method]) => ({ platform, runner, method, name: `${platform}-${method}` }));
const selected = rows.filter(({ name, method }) => name === ROW || (method !== "winget" && (!ROW || ROW === "native")));
assert.ok(selected.length, `Unknown macOS or Windows install row ${ROW}`);

const artifacts = selected.filter(({ method }) => ["dmg", "nsis", "winget"].includes(method));
const published = [];
const version = TAG?.match(/^desktop-v(\d+\.\d+\.\d+)$/)?.[1];
const candidates = selected.filter((row) => !artifacts.includes(row));
if (version && candidates.length) {
  const release = JSON.parse(execFileSync("gh", ["release", "view", TAG, "--repo", GITHUB_REPOSITORY,
    "--json", "assets"], { encoding: "utf8" }));
  const assets = new Set(release.assets.map(({ name }) => name));
  for (const row of candidates) {
    const [platform, arch] = row.platform.split("-");
    const name = artifactName({ version, platform, arch, cli: true, suffix: platform === "macos" ? ".tar.gz" : ".zip" });
    if (!assets.has(name)) {
      console.log(`::notice::Skipping ${row.name}: ${TAG} has no ${name}`);
      continue;
    }
    const url = row.method === "homebrew"
      ? "https://raw.githubusercontent.com/Dstack-TEE/homebrew-private-ai/main/Formula/private-ai-proxy.rb"
      : "https://redpill.ai/private-ai-proxy/install.ps1";
    const response = await fetch(url, { signal: AbortSignal.timeout(30_000) });
    if (response.status === 404 || response.status === 410) {
      console.log(`::notice::Skipping ${row.name}: ${url} is unavailable`);
      continue;
    }
    assert.ok(response.ok, `Could not check ${row.method} availability: HTTP ${response.status}`);
    const channel = row.method === "homebrew" ? await response.text() : null;
    if (channel !== null && !channel.includes(`/releases/download/${TAG}/${name}`)) {
      console.log(`::notice::Skipping ${row.name}: Homebrew tap does not carry ${TAG}`);
      continue;
    }
    if (row.method === "script" && !assets.has("SHA256SUMS")) {
      console.log(`::notice::Skipping ${row.name}: ${TAG} has no SHA256SUMS`);
      continue;
    }
    if (channel === null) await response.body?.cancel();
    published.push(row);
  }
} else {
  for (const { name } of candidates) console.log(`::notice::Skipping ${name}: no stable desktop release exists`);
}

const platforms = [...new Set(artifacts.map(({ platform }) => platform))];
for (const [name, value] of Object.entries({ artifacts, platforms, published })) {
  appendFileSync(GITHUB_OUTPUT, `${name}=${JSON.stringify(value)}\n`);
}
