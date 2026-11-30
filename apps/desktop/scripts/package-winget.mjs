#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { binaries } from "./distribution.mjs";
import { releaseChecksumAssets } from "./release-artifacts.mjs";
import { downloadSignedRelease } from "./release-download.mjs";
import { publishedRelease } from "./release-channel.mjs";
import { wingetAssets, writeWingetManifests } from "./winget-manifests.mjs";

const [output, repository, tag] = process.argv.slice(2);
if (process.argv.length !== 5 || !output || !/^[\w.-]+\/[\w.-]+$/.test(repository ?? "")) {
  throw new Error("Usage: package-winget.mjs OUTPUT OWNER/REPOSITORY RELEASE_TAG");
}
const { version } = publishedRelease(tag, false);
const release = JSON.parse(execFileSync("gh", [
  "api", `repos/${repository}/releases/tags/${tag}`,
], { encoding: "utf8" }));
if (release.draft || release.prerelease || release.tag_name !== tag) {
  throw new Error("WinGet requires a public stable release");
}

const pairs = wingetAssets(version);
const web = `https://github.com/${repository}`;
if (!releaseChecksumAssets.every((name) => release.assets.some((asset) => asset.name === name))) {
  throw new Error("Missing signed release checksums");
}
const scratch = await mkdtemp(path.join(os.tmpdir(), "pap-winget-"));
try {
  const key = fileURLToPath(new URL("../packaging/linux-signing-key.asc", import.meta.url));
  const keyring = path.join(scratch, "release-keyring.gpg");
  execFileSync("gpg", ["--batch", "--dearmor", "--output", keyring, key], { stdio: "inherit" });
  const sums = await downloadSignedRelease(repository, tag, scratch, pairs.map(({ name }) => name), keyring);
  const entries = [];
  for (const { arch, cli, name } of pairs) {
    const asset = release.assets.find((asset) => asset.name === name);
    if (asset?.browser_download_url !== `${web}/releases/download/${tag}/${name}`) {
      throw new Error(`Missing or unexpected release asset URL for ${name}`);
    }
    if (cli) {
      const directory = path.basename(name, ".zip");
      const contents = new Set(execFileSync("unzip", ["-Z1", path.join(scratch, name)], { encoding: "utf8" }).trimEnd().split("\n"));
      for (const binary of binaries) {
        if (!contents.has(`${directory}/${binary}.exe`)) throw new Error(`Missing ${binary}.exe in ${name}`);
      }
    }
    entries.push({ arch, cli, name, url: asset.browser_download_url, sha256: sums[name] });
  }
  await writeWingetManifests(output, {
    version, repository, revision: tag, releaseDate: release.published_at.slice(0, 10), releaseNotesUrl: release.html_url,
  }, entries);
} finally {
  await rm(scratch, { recursive: true, force: true });
}
