import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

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

const unixPlatform = { darwin: "macos", linux: "linux" }[process.platform];
const supportedUnix = unixPlatform && ["arm64", "x64"].includes(process.arch);

test("Unix installer preserves the previous version and reports recovery after a restart failure", { skip: !supportedUnix }, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-installer-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const installDir = path.join(root, "install");
  const binDir = path.join(root, "bin");
  const versions = path.join(installDir, "versions");
  const oldDir = path.join(versions, "0.0.1");
  await mkdir(oldDir, { recursive: true });
  await mkdir(binDir);
  const oldCli = path.join(oldDir, "private-ai-proxy");
  await writeFile(oldCli, "#!/bin/sh\nexit 99\n", { mode: 0o755 });
  await symlink(oldCli, path.join(binDir, "pap"));

  const version = "0.0.2";
  const base = `private-ai-proxy-cli-${version}-${unixPlatform}-${process.arch}`;
  const source = path.join(root, base);
  const archive = `${base}.tar.gz`;
  const checksums = path.join(root, "SHA256SUMS");
  await mkdir(source);
  const cli = `#!/bin/sh
case "$*" in
  --version) echo 'private-ai-proxy ${version}' ;;
  'service installer-restart --help') exit 0 ;;
  'service installer-restart') echo 'fixture restart error' >&2; exit 2 ;;
  *) exit 99 ;;
esac
`;
  for (const name of binaries) {
    await writeFile(path.join(source, name), name === "private-ai-proxy" ? cli : "", { mode: 0o755 });
  }
  for (const alias of aliases) await symlink("private-ai-proxy", path.join(source, alias));
  execFileSync("tar", ["-czf", archive, base], { cwd: root });
  const digest = createHash("sha256").update(await readFile(path.join(root, archive))).digest("hex");
  await writeFile(checksums, `${digest}  ${archive}\n`);

  const installer = fileURLToPath(new URL("../../../scripts/install-private-ai-proxy.sh", import.meta.url));
  const result = spawnSync("sh", [installer, "--version", version, "--install-dir", installDir,
    "--bin-dir", binDir, "--verified-checksums", checksums], {
    encoding: "utf8", env: { ...process.env, HOME: root, TMPDIR: root }, timeout: 10_000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, 1, result.stderr);
  assert.deepEqual((await readdir(versions)).sort(), ["0.0.1", version]);
  assert.match(result.stderr, /fixture restart error/);
  assert.match(result.stderr, /Run 'pap start' if protection is down/);
  assert.match(result.stderr, /If the old background service is still running, rerun this installer with the same options/);
  for (const name of ["private-ai-proxy", ...aliases]) {
    assert.equal(execFileSync(path.join(binDir, name), ["--version"], { encoding: "utf8" }).trim(), `private-ai-proxy ${version}`);
  }
});
