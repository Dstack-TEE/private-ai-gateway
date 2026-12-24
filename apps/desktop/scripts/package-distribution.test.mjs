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

test("installer metadata matches NSH and cannot build a substitute desktop executable", async () => {
  const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--locked", "--no-deps", "--format-version", "1"], {
    cwd: new URL("..", import.meta.url), encoding: "utf8",
  }));
  const installer = metadata.packages.find((pkg) => pkg.name === "private-ai-proxy-desktop");
  assert.ok(installer);
  assert.deepEqual(installer.targets.map((target) => target.kind), [["lib"]]);
  assert.deepEqual(installer.dependencies, []);
  const app = JSON.parse(await read("../nsh.json"));
  const config = JSON.parse(await read("../src-tauri/tauri.conf.json"));
  assert.equal(app.version, installer.version);
  assert.equal(app.version, config.version);
  assert.equal(app.name, config.productName);
  assert.equal(app.id, config.identifier);
  assert.deepEqual(app.schemes, config.plugins["deep-link"].desktop.schemes);
});

const unixPlatform = { darwin: "macos", linux: "linux" }[process.platform];
const supportedUnix = unixPlatform && ["arm64", "x64"].includes(process.arch);

test("Unix installer resolves stable from the desktop channel when GitHub Latest is a gateway release", { skip: !supportedUnix }, async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-installer-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  await writeFile(path.join(root, "curl"), `#!/bin/sh
for url do :; done
case "$url" in
  https://github.com/Dstack-TEE/private-ai-gateway/releases/latest)
    printf '%s' 'https://github.com/Dstack-TEE/private-ai-gateway/releases/tag/gateway-v9.0.0' ;;
  https://pkg.redpill.ai/desktop/stable/latest-version)
    printf '%s\\n' "$FEED_VERSION" ;;
  *) printf '%s\\n' "$url" >&2; exit 1 ;;
esac
`, { mode: 0o755 });

  const installer = fileURLToPath(new URL("../../../scripts/install-private-ai-proxy.sh", import.meta.url));
  const env = { ...process.env, HOME: root, TMPDIR: root, PATH: `${root}${path.delimiter}${process.env.PATH}` };
  const run = (version) => spawnSync("sh", [installer], {
    encoding: "utf8", env: { ...env, FEED_VERSION: version }, timeout: 10_000,
  });
  const stable = run("0.13.0");
  assert.ifError(stable.error);
  assert.equal(stable.status, 1, stable.stderr);
  const archive = `private-ai-proxy-cli-0.13.0-${unixPlatform}-${process.arch}.tar.gz`;
  assert.equal(stable.stderr.split("\n")[0], `https://github.com/Dstack-TEE/private-ai-gateway/releases/download/desktop-v0.13.0/${archive}`);

  const invalid = run("0.13.0\n0.13.1");
  assert.ifError(invalid.error);
  assert.equal(invalid.status, 1, invalid.stderr);
  assert.equal(invalid.stderr.trimEnd(), "private-ai-proxy installer: invalid version for the stable channel");
});

test("Unix installer uses arm64 under Rosetta and stops on Intel Macs", async (t) => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-installer-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const command = (name, body) => writeFile(path.join(root, name), `#!/bin/sh\n${body}\n`, { mode: 0o755 });
  await command("uname", 'case "$1" in -s) echo Darwin ;; -m) echo x86_64 ;; esac');
  await command("sysctl", 'echo "$APPLE_SILICON"');
  await command("curl", 'for url do :; done\ncase "$url" in */latest-version) echo 9.9.9 ;; *) echo "$url" >&2; exit 1 ;; esac');
  const installer = fileURLToPath(new URL("../../../scripts/install-private-ai-proxy.sh", import.meta.url));
  const run = (appleSilicon, ...args) => spawnSync("sh", [installer, ...args], {
    encoding: "utf8", timeout: 10_000,
    env: { ...process.env, HOME: root, TMPDIR: root, PATH: `${root}${path.delimiter}${process.env.PATH}`, APPLE_SILICON: appleSilicon },
  }).stderr;
  assert.match(run("1"), /private-ai-proxy-cli-9\.9\.9-macos-arm64\.tar\.gz/);
  assert.match(run("0"), /0\.16\.0 is the last release for Intel Macs/);
  assert.match(run("0", "--version", "0.16.0"), /private-ai-proxy-cli-0\.16\.0-macos-x64\.tar\.gz/);
});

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
