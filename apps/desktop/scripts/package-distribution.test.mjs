import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import test from "node:test";

const read = (path) => readFile(new URL(path, import.meta.url), "utf8");
const manifest = JSON.parse(await read("../packaging/distribution.json"));
const binaries = Object.keys(manifest.binaries);
const { aliases } = manifest;

test("standalone installers and the Tauri CLI bundle match the distribution manifest", async () => {
  const [shell, powershell, tauri] = await Promise.all([
    read("../../../scripts/install-private-ai-proxy.sh"),
    read("../../../scripts/install-private-ai-proxy.ps1"),
    read("../src-tauri/tauri.conf.json").then(JSON.parse),
  ]);
  assert.equal(shell.match(/^BINARIES="([^"]+)"$/m)?.[1], binaries.join(" "));
  assert.equal(shell.match(/^ALIASES="([^"]+)"$/m)?.[1], aliases.join(" "));
  const entries = powershell.match(/\$ExpectedEntries = @\(([\s\S]*?)\)/)?.[1];
  assert.ok(entries, "Missing Windows archive entry list");
  assert.deepEqual(
    [...entries.matchAll(/"\$Base\/([^"]*)"/g)].map(([, name]) => name).sort(),
    ["", ...binaries.map((name) => `${name}.exe`), ...aliases.map((name) => `${name}.cmd`)].sort(),
  );
  assert.deepEqual(tauri.bundle.externalBin, binaries.map((name) => `binaries/${name}`));
});
