import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

import { packageLinux } from "./nsh-linux.mjs";
import { linuxContents } from "./package-cli.mjs";
import { binaries } from "./distribution.mjs";
import { buildLinuxPackages, maintainer, releaseVersionParts } from "./package-linux.mjs";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
// A fixed package time (2026-01-01) instead of the commit time.
process.env.SOURCE_DATE_EPOCH = "1767225600";
const available = (tool) => {
  try {
    execFileSync("sh", ["-c", `command -v ${tool}`], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
};
const output = (command, args) => execFileSync(command, args, { encoding: "utf8" }).trim();
const rpmCompare = (left, right) => Number(output("rpm", ["--eval", `%{lua: print(rpm.vercmp("${left}", "${right}"))}`]));

test("maps SemVer to the native versions nfpm writes", () => {
  assert.deepEqual(releaseVersionParts("1.2.3-beta.4"), { arch: "1.2.3beta.4", deb: "1.2.3~beta.4", rpm: "1.2.3~beta.4-1" });
  assert.deepEqual(releaseVersionParts("1.2.3"), { arch: "1.2.3", deb: "1.2.3", rpm: "1.2.3-1" });
  assert.throws(() => releaseVersionParts("1.2"), /must be SemVer/);
});

// Installed releases up to 0.1.7-beta.n used these versions; each must upgrade.
const upgrades = [
  { deb: "0.1.7~beta.4", rpm: "0.1.7-0.beta.4.1" },
  { deb: "0.1.7-beta.1", rpm: "0.1.7-beta.1-1" },
  { deb: "0.1.6", rpm: "0.1.6-1" },
];

test("dpkg orders prereleases before their release and after earlier packages", { skip: !available("dpkg") }, () => {
  const beta = releaseVersionParts("0.2.0-beta.1").deb;
  const stable = releaseVersionParts("0.2.0").deb;
  for (const { deb } of upgrades) execFileSync("dpkg", ["--compare-versions", deb, "lt", beta]);
  execFileSync("dpkg", ["--compare-versions", beta, "lt", releaseVersionParts("0.2.0-beta.2").deb]);
  execFileSync("dpkg", ["--compare-versions", beta, "lt", stable]);
});

test("rpm orders prereleases before their release and after earlier packages", { skip: !available("rpm") }, () => {
  const beta = releaseVersionParts("0.2.0-beta.1").rpm;
  const stable = releaseVersionParts("0.2.0").rpm;
  for (const { rpm } of upgrades) assert.equal(rpmCompare(rpm, beta), -1, `${rpm} < ${beta}`);
  assert.equal(rpmCompare(beta, releaseVersionParts("0.2.0-beta.2").rpm), -1);
  assert.equal(rpmCompare(beta, stable), -1);
});

const nfpmAvailable = available("nfpm") && available("dpkg-deb") && available("bsdtar") && available("gpg");
// libarchive reads RPM and Arch packages alike.
const member = (file, name) => execFileSync("bsdtar", ["-xOf", file, name], { encoding: "utf8" });
const pkginfo = (file) => member(file, ".PKGINFO");
const debListing = (file) => output("dpkg-deb", ["-c", file]);

test("the Native Shell payload and dependencies ship with signed updater packages", { skip: !nfpmAvailable || !available("rpm") }, async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-package-linux-"));
  try {
    const payload = path.join(root, "payload");
    const identifier = "org.dstack.private-ai-proxy";
    const sidecars = path.join(root, "sidecars");
    const triple = process.arch === "arm64" ? "aarch64-unknown-linux-gnu" : "x86_64-unknown-linux-gnu";
    await mkdir(sidecars);
    for (const name of binaries) await writeFile(path.join(sidecars, name + "-" + triple), "binary", { mode: 0o755 });
    await mkdir(path.join(payload, "nsh/assets"), { recursive: true });
    await writeFile(path.join(payload, "PrivateAIProxy"), "runner", { mode: 0o755 });
    await writeFile(path.join(payload, "nsh/bundle.nshc"), "bytecode");
    await writeFile(path.join(payload, "nsh/assets/tray.png"), "asset");
    await writeFile(path.join(payload, identifier + ".desktop"), "[Desktop Entry]\nExec=PrivateAIProxy %u\n");
    await writeFile(path.join(payload, identifier + ".png"), "icon");
    execFileSync(process.execPath, [path.join(appRoot, "node_modules/@tauri-apps/cli/tauri.js"), "signer", "generate", "--ci", "-p", "", "-w", path.join(root, "key")], { stdio: "ignore" });

    const release = path.join(root, "release");
    const packages = await packageLinux({
      directory: payload, executable: "PrivateAIProxy", identifier, sidecars, version: "1.2.3-beta.4",
      output: release, updater: true, env: {
        ...process.env,
        TAURI_SIGNING_PRIVATE_KEY: await readFile(path.join(root, "key"), "utf8"),
        TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "",
      },
    });

    const [deb, rpm, arch] = [".deb", ".rpm", ".pkg.tar.zst"].map((suffix) => path.join(release, `private-ai-proxy-1.2.3-beta.4-linux-${process.arch}${suffix}`));
    assert.deepEqual(packages, [deb, rpm, arch]);
    assert.deepEqual((await readdir(release)).sort(), [deb, `${deb}.sig`, arch, rpm, `${rpm}.sig`].map((file) => path.basename(file)).sort());
    assert.equal(output("dpkg-deb", ["-f", deb, "Version"]), "1.2.3~beta.4");
    assert.equal(output("dpkg-deb", ["-f", deb, "Depends"]), `libgtk-4-1 (>= 4.14), libwebkitgtk-6.0-4, debconf (>= 0.5) | debconf-2.0`);
    assert.equal(output("dpkg-deb", ["-f", deb, "Provides"]), "private-ai-proxy-cli (= 1.2.3~beta.4)");
    assert.equal(output("dpkg-deb", ["-f", deb, "Conflicts"]), "private-ai-proxy-cli");
    const unit = "usr/lib/systemd/user/private-ai-proxy.service";
    assert.match(debListing(deb), /-rw-r--r-- root\/root .* \.\/usr\/lib\/systemd\/user\/private-ai-proxy\.service$/m);
    assert.match(debListing(deb), /-rwxr-xr-x root\/root .* \.\/usr\/libexec\/private-ai-proxy\/restart-user-service$/m);
    const expectedStart = /^ExecStart=\/usr\/bin\/private-ai-proxy-service --supervised$/m;
    const payloadTar = execFileSync("dpkg-deb", ["--fsys-tarfile", deb]);
    const prefix = "usr/lib/" + identifier;
    for (const [name, value] of [["private-ai-proxy-desktop", "runner"], ["nsh/bundle.nshc", "bytecode"], ["nsh/assets/tray.png", "asset"]]) {
      const file = path.join(prefix, name);
      assert.equal(execFileSync("bsdtar", ["-xOf", "-", "./" + file], { input: payloadTar, encoding: "utf8" }), value);
      assert.equal(member(rpm, "./" + file), value);
      assert.equal(member(arch, file), value);
    }
    assert.match(execFileSync("bsdtar", ["-xOf", "-", `./${unit}`], { input: payloadTar, encoding: "utf8" }), expectedStart);
    assert.match(member(rpm, `./${unit}`), expectedStart);
    assert.match(member(arch, unit), expectedStart);
    assert.equal(output("dpkg-deb", ["-f", deb, "Replaces"]), "private-ai-proxy-cli");
    assert.match(debListing(deb), /\.\/usr\/bin\/private-ai-proxy -> \.\.\/lib\/org\.dstack\.private-ai-proxy\/private-ai-proxy$/m);
    assert.match(debListing(deb), /\.\/usr\/bin\/pap -> private-ai-proxy$/m);
    assert.match(debListing(deb), /\.\/usr\/bin\/aci -> private-ai-proxy$/m);
    assert.match(debListing(deb), /\.\/usr\/share\/applications\/org\.dstack\.private-ai-proxy\.desktop$/m);
    const tauri = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.conf.json"), "utf8"));
    // Debian Policy 5.6.2: a name and an email address, in every format.
    assert.equal(output("dpkg-deb", ["-f", deb, "Maintainer"]), maintainer);
    assert.equal(output("dpkg-deb", ["-f", deb, "Homepage"]), tauri.bundle.homepage);
    assert.equal(output("dpkg-deb", ["-f", deb, "Description"]), `${tauri.bundle.shortDescription}\n ${tauri.bundle.longDescription}`);
    // Every entry carries SOURCE_DATE_EPOCH (2026-01-01), so builds are reproducible.
    assert.doesNotMatch(debListing(deb), /^(?!.* 2026-01-01 00:00 ).+$/m);
    // The pre-removal hook preserves upgrades and cleans up user services on removal.
    assert.match(output("dpkg-deb", ["-I", deb]), /^ +\d+ bytes, +\d+ lines +\* +prerm +#!\/bin\/sh$/m);
    assert.doesNotMatch(output("dpkg-deb", ["-I", deb]), /preinst/);
    assert.match(output("dpkg-deb", ["-I", deb, "postinst"]), /^Suites: stable beta$/m);
    const uninstall = /run_for_user service disable --for-uninstall/;
    assert.match(output("dpkg-deb", ["-I", deb, "prerm"]), uninstall);
    execFileSync("sh", ["-c", 'dpkg-deb -I "$1" prerm | sh -s failed-upgrade 0.1.7~beta.4', "sh", deb]);
    if (available("rpm")) {
      const query = (format) => output("rpm", ["-qp", "--qf", format, rpm]);
      assert.equal(query("%{NAME} %{EPOCH}:%{VERSION}-%{RELEASE}"), "private-ai-proxy (none):1.2.3~beta.4-1");
      assert.equal(query("%{PACKAGER}"), maintainer);
      assert.match(query("[%{FILENAMES}|%{FILELINKTOS}\\n]"), /^\/usr\/bin\/private-ai-proxy-desktop\|\.\.\/lib\/org\.dstack\.private-ai-proxy\/private-ai-proxy-desktop$/m);
      assert.match(output("rpm", ["-qp", "--requires", rpm]), /^gtk4 >= 4\.14$/m);
      assert.match(output("rpm", ["-qp", "--requires", rpm]), /^webkitgtk6\.0$/m);
      assert.match(output("rpm", ["-qp", "--provides", rpm]), /^private-ai-proxy-cli = 1\.2\.3~beta\.4-1$/m);
      assert.equal(output("rpm", ["-qp", "--conflicts", rpm]), "private-ai-proxy-cli");
      assert.equal(output("rpm", ["-qp", "--obsoletes", rpm]), "");
      const scripts = output("rpm", ["-qp", "--scripts", rpm]);
      assert.match(scripts, /preuninstall scriptlet/);
      assert.match(scripts, uninstall);
    }
    const info = pkginfo(arch);
    assert.match(info, new RegExp(`^packager = ${maintainer}$`, "m"));
    assert.match(info, /^pkgver = 1\.2\.3beta\.4-1$/m);
    assert.match(info, /^provides = private-ai-proxy-cli=1\.2\.3beta\.4$/m);
    assert.match(info, /^conflict = private-ai-proxy-cli$/m);
    assert.match(info, /^depend = gtk4>=4\.14$/m);
    assert.match(info, /^depend = webkitgtk-6\.0$/m);
    assert.doesNotMatch(info, /^replaces/m);
    const archHooks = member(arch, ".INSTALL");
    assert.match(archHooks, /function pre_remove\(\)/);
    assert.match(archHooks, uninstall);
    assert.match(member(arch, "usr/share/libalpm/hooks/40-private-ai-proxy-restart.hook"), /^Exec = \/usr\/libexec\/private-ai-proxy\/restart-user-service pacman$/m);
    for (const file of [deb, rpm]) {
      const signature = Buffer.from(await readFile(`${file}.sig`, "utf8"), "base64").toString("utf8");
      assert.match(signature, new RegExp(`trusted comment: timestamp:\\d+\\tfile:${path.basename(file).replaceAll(".", "\\.")}\\tversion:1\\.2\\.3-beta\\.4`));
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("CLI packages keep executables in libexec, alias symlinks", { skip: !nfpmAvailable }, async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-package-cli-linux-"));
  try {
    const portable = path.join(root, "portable");
    await mkdir(portable);
    for (const name of binaries) await writeFile(path.join(portable, name), name, { mode: 0o755 });
    const release = path.join(root, "release");
    const [deb, rpm, arch] = await buildLinuxPackages({ kind: "cli", version: "1.2.3", arch: "arm64", contents: linuxContents(portable), output: release });
    assert.equal(path.basename(deb), "private-ai-proxy-cli-1.2.3-linux-arm64.deb");
    assert.equal(output("dpkg-deb", ["-f", deb, "Version"]), "1.2.3");
    assert.equal(output("dpkg-deb", ["-f", deb, "Conflicts"]), "private-ai-proxy");
    assert.equal(output("dpkg-deb", ["-f", deb, "Replaces"]), "private-ai-proxy");
    assert.equal(output("dpkg-deb", ["-f", deb, "Provides"]), "");
    const listing = debListing(deb);
    assert.match(listing, /-rwxr-xr-x root\/root .* \.\/usr\/libexec\/private-ai-proxy\/restart-user-service$/m);
    assert.match(listing, /-rw-r--r-- root\/root .* \.\/usr\/share\/keyrings\/private-ai-proxy-archive-keyring\.gpg$/m);
    assert.match(listing, /\.\/usr\/bin\/private-ai-proxy -> \.\.\/libexec\/private-ai-proxy\/private-ai-proxy$/m);
    assert.match(listing, /\.\/usr\/bin\/pap -> private-ai-proxy$/m);
    assert.match(listing, /\.\/usr\/bin\/aci -> private-ai-proxy$/m);
    for (const name of binaries) assert.match(listing, new RegExp(`-rwxr-xr-x root/root .* \\./usr/libexec/private-ai-proxy/${name}$`, "m"));
    // An optional user unit that nothing enables.
    assert.match(listing, /-rw-r--r-- root\/root .* \.\/usr\/lib\/systemd\/user\/private-ai-proxy\.service$/m);
    if (available("rpm")) {
      assert.equal(output("rpm", ["-qp", "--qf", "%{VERSION}-%{RELEASE} %{ARCH}", rpm]), "1.2.3-1 aarch64");
      const files = output("rpm", ["-qp", "--qf", "[%{FILENAMES}|%{FILEMODES:perms}\n]", rpm]);
      assert.match(files, /^\/usr\/libexec\/private-ai-proxy\|drwxr-xr-x$/m);
    }
    if (available("rpmkeys")) assert.doesNotMatch(output("rpmkeys", ["-Kv", rpm]), /Signature, key ID/);
    assert.doesNotMatch(pkginfo(arch), /^depend = glibc$/m);
    assert.match(pkginfo(arch), /^arch = aarch64$/m);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("Linux release packaging requires signing material before writing packages", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "pap-package-cli-linux-"));
  const environment = { ...process.env };
  try {
    process.env.RELEASE_CHANNEL = "beta";
    delete process.env.PAP_LINUX_SIGNING_KEY_FILE;
    await assert.rejects(
      buildLinuxPackages({ kind: "cli", version: "1.2.3-beta.1", arch: "x64", contents: [], output: root }),
      /Missing prepared Linux release signing key/,
    );
    assert.deepEqual(await readdir(root), []);
  } finally {
    process.env = environment;
    await rm(root, { recursive: true, force: true });
  }
});
