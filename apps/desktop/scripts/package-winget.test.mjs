import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { load } from "js-yaml";

import { binaries } from "./distribution.mjs";
import { artifactName, desktopPackages, releaseChecksumAssets } from "./release-artifacts.mjs";

const hasTools = ["zip", "unzip"].every((command) => spawnSync(command, ["-v"]).status === 0)
  && spawnSync("gpg", ["--version"]).status === 0;

test("writes WinGet manifests for Windows artifacts from a signed release", {
  skip: process.platform === "win32" || !hasTools,
}, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-winget-test-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const version = "1.2.3";
  const tag = `desktop-v${version}`;
  const repository = "fixture/repo";
  const releaseUrl = `https://github.com/${repository}/releases`;
  const assets = releaseChecksumAssets.map((name) => ({ name }));
  const sums = new Map();
  for (const entry of desktopPackages.filter(({ platform }) => platform === "windows")) {
    const installer = artifactName({ version, ...entry });
    const archive = artifactName({ version, ...entry, cli: true, suffix: ".zip" });
    await writeFile(path.join(root, installer), installer);
    const directory = path.basename(archive, ".zip");
    await mkdir(path.join(root, directory));
    for (const binary of binaries) {
      await writeFile(path.join(root, directory, `${binary}.exe`), binary);
    }
    execFileSync("zip", ["-qr", archive, directory], { cwd: root });
    for (const name of [installer, archive]) {
      const digest = createHash("sha256").update(await readFile(path.join(root, name))).digest("hex");
      sums.set(name, digest);
      assets.push({ name, browser_download_url: `${releaseUrl}/download/${tag}/${name}` });
    }
  }
  await writeFile(path.join(root, releaseChecksumAssets[0]), [...sums].map(([name, digest]) => `${digest}  ${name}\n`).join(""));
  await writeFile(path.join(root, releaseChecksumAssets[1]), "fixture signature");
  const release = {
    tag_name: tag, draft: false, prerelease: false, published_at: "2026-01-01T00:00:00Z",
    html_url: `${releaseUrl}/tag/${tag}`, assets,
  };
  const metadata = path.join(root, "release.json");
  await writeFile(metadata, JSON.stringify(release));
  await writeFile(path.join(root, "gh"), `#!/usr/bin/env node
const { copyFileSync, readFileSync } = require("node:fs");
const path = require("node:path");
const [command, ...args] = process.argv.slice(2);
if (command === "api") {
  process.stdout.write(readFileSync(path.join(__dirname, "release.json")));
} else if (command === "release" && args[0] === "download") {
  const target = args[args.indexOf("--dir") + 1];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--pattern") {
      const name = args[++i];
      copyFileSync(path.join(__dirname, name), path.join(target, name));
    }
  }
} else {
  throw new Error("Unexpected gh command");
}
`, { mode: 0o755 });
  await writeFile(path.join(root, "gpgv"), `#!/usr/bin/env node
const assert = require("node:assert/strict");
const { readFileSync, statSync } = require("node:fs");
const [option, keyring, signature, checksums] = process.argv.slice(2);
assert.equal(option, "--keyring");
assert(statSync(keyring).size > 0);
assert.equal(signature, "SHA256SUMS.asc");
assert.equal(checksums, "SHA256SUMS");
assert.equal(readFileSync(signature, "utf8"), "fixture signature");
`, { mode: 0o755 });

  const output = path.join(root, "output");
  const packageRelease = () => execFileSync(process.execPath, [
    fileURLToPath(new URL("./package-winget.mjs", import.meta.url)), output, repository, tag,
  ], { env: { ...process.env, PATH: `${root}${path.delimiter}${process.env.PATH}` } });
  packageRelease();
  for (const id of ["DstackTEE.PrivateAIProxy", "DstackTEE.PrivateAIProxy.CLI"]) {
    const directory = path.join(output, "manifests", "d", ...id.split("."), version);
    assert.deepEqual((await readdir(directory)).sort(), [
      `${id}.installer.yaml`, `${id}.locale.en-US.yaml`, `${id}.yaml`,
    ]);
    const localeManifest = load(await readFile(path.join(directory, `${id}.locale.en-US.yaml`), "utf8"));
    assert.equal(localeManifest.PrivacyUrl, "https://phala.com/privacy");
    const manifest = load(await readFile(path.join(directory, `${id}.installer.yaml`), "utf8"));
    assert.equal(manifest.Scope, id.endsWith(".CLI") ? undefined : "user");
    assert.equal(manifest.ArchiveBinariesDependOnPath, id.endsWith(".CLI") ? true : undefined);
    for (const installer of manifest.Installers) {
      assert.equal(installer.Dependencies, undefined);
      assert.equal(installer.InstallerSha256, sums.get(path.basename(installer.InstallerUrl)).toUpperCase());
    }
  }
  await writeFile(metadata, JSON.stringify({
    ...release, assets: assets.filter(({ name }) => name !== releaseChecksumAssets[1]),
  }));
  assert.throws(packageRelease, /Missing signed release checksums/);
});

test("WinGet submission waits for open pull requests per package", {
  skip: process.platform === "win32" || spawnSync("jq", ["--version"]).status !== 0,
}, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-winget-submit-test-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const desktop = "DstackTEE.PrivateAIProxy";
  const cli = `${desktop}.CLI`;
  const version = "1.2.3";
  for (const id of [desktop, cli]) {
    const directory = path.join(root, "manifests", "d", ...id.split("."), version);
    await mkdir(directory, { recursive: true });
    await writeFile(path.join(directory, `${id}.installer.yaml`), "");
  }

  await writeFile(path.join(root, "gh"), `#!/usr/bin/env bash
query='^q=repo:microsoft/winget-pkgs is:pr is:open in:title "DstackTEE\\.PrivateAIProxy(\\.CLI)?"$'
if [[ "$*" != "api --method GET search/issues "* || ! "\${!#}" =~ $query ]]; then
  echo "Unexpected GitHub command: $*" >&2
  exit 1
fi
if [[ "$SEARCH_RESPONSE" == error ]]; then
  echo 'GitHub API unavailable' >&2
  exit 1
fi
printf '%s\\n' "$SEARCH_RESPONSE"
`, { mode: 0o755 });
  await writeFile(path.join(root, "komac"), `#!/usr/bin/env bash
if [[ "$*" != "submit --dry-run --yes $VALIDATE_DIRECTORY" ]]; then
  echo "Unexpected Komac validation: $*" >&2
  exit 1
fi
`, { mode: 0o755 });

  const openPr = (id, number) => ({
    title: `Update: ${id} to 1.0.0`,
    html_url: `https://github.com/microsoft/winget-pkgs/pull/${number}`,
  });
  const response = (items, incomplete = false) => JSON.stringify({
    total_count: items.length, incomplete_results: incomplete, items,
  });
  const run = (mode, searchResponse, validateDirectory = "") => spawnSync("bash", [
    fileURLToPath(new URL("./submit-winget.sh", import.meta.url)), root, "fixture-org", mode,
  ], {
    encoding: "utf8",
    env: {
      ...process.env, PATH: `${root}${path.delimiter}${process.env.PATH}`,
      SEARCH_RESPONSE: searchResponse, VALIDATE_DIRECTORY: validateDirectory,
    },
  });
  const desktopDirectory = path.join(root, "manifests", "d", ...desktop.split("."), version);

  await t.test("dry run skips an older CLI PR and still validates the desktop", () => {
    const result = run("--dry-run", response([openPr(cli, 2)]), desktopDirectory);
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /Skipping WinGet package DstackTEE\.PrivateAIProxy\.CLI 1\.2\.3 .*\/pull\/2/);
    assert.match(result.stdout, /Validated .*PrivateAIProxy\/1\.2\.3 in Komac\. Would push/);
  });

  await t.test("submit skips both packages before validation and fork setup", () => {
    const result = run("--submit", response([openPr(desktop, 1), openPr(cli, 2)]));
    assert.equal(result.status, 0, result.stderr);
    assert.match(result.stdout, /Skipping WinGet package DstackTEE\.PrivateAIProxy 1\.2\.3 .*\/pull\/1/);
    assert.match(result.stdout, /Skipping WinGet package DstackTEE\.PrivateAIProxy\.CLI 1\.2\.3 .*\/pull\/2/);
  });

  await t.test("submit fails when the lookup fails or returns incomplete results", () => {
    for (const searchResponse of ["error", response([], true)]) {
      const result = run("--submit", searchResponse);
      assert.equal(result.status, 1, result.stderr);
      assert.match(result.stderr, /Could not check open WinGet pull requests for DstackTEE\.PrivateAIProxy/);
      assert.equal(result.stdout, "");
    }
  });
});
