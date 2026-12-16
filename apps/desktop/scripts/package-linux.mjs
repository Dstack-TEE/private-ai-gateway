#!/usr/bin/env node
// Builds every Linux package, DEB, RPM and Arch Linux, with nfpm
// (https://nfpm.goreleaser.com), the packager behind GoReleaser. With
// `version_schema: semver` it writes a SemVer prerelease such as 1.2.3-beta.4
// as 1.2.3~beta.4 in DEB and RPM, which dpkg and rpm order before 1.2.3
// (Debian Policy 5.6.12, Fedora versioning guidelines). Both distributions share product metadata.
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import semver from "semver";

import { aliases } from "./distribution.mjs";
import { artifactName } from "./release-artifacts.mjs";

const scriptPath = fileURLToPath(import.meta.url);
const appRoot = path.resolve(path.dirname(scriptPath), "..");

const packagers = { deb: ".deb", rpm: ".rpm", archlinux: ".pkg.tar.zst" };
// `pap` and the legacy `aci` are symlinks, so the executable sees the alias
// in argv[0].
export const aliasLinks = aliases.map((alias) => ({ src: "private-ai-proxy", dst: `/usr/bin/${alias}`, type: "symlink" }));
const installer = path.join(appRoot, "src-tauri/installer");
const linuxPreremove = path.join(installer, "linux-preremove.sh");
const userUnit = "private-ai-proxy.service";
const userUnitSource = path.join(appRoot, "src-tauri/installer", userUnit);

export function packagedUnit(src = userUnitSource) {
  // systemd.unit(5) places packaged user units in /usr/lib/systemd/user.
  return { src, dst: `/usr/lib/systemd/user/${userUnit}`, file_info: { mode: 0o644 } };
}

// Tauri names the desktop package after the product and describes it with the
// bundle metadata; the CLI and Arch packages use the same values.
const tauri = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.conf.json"), "utf8"));
const desktopName = tauri.productName.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "");
const cliName = `${desktopName}-cli`;
export const archiveKeyring = `/usr/share/keyrings/${desktopName}-archive-keyring`;
const repositoryUrl = (await readFile(path.join(appRoot, "packaging/linux-repository-url.txt"), "utf8")).trim();
const publicKey = path.join(appRoot, "packaging/linux-signing-key.asc");
// Debian Policy 5.6.2: the maintainer is a name and an email address. The
// support contact is package.json's `bugs.email`.
const { bugs } = JSON.parse(await readFile(path.join(appRoot, "package.json"), "utf8"));
export const maintainer = `${tauri.bundle.publisher} <${bugs.email}>`;

export const linuxPackages = {
  desktop: {
    name: desktopName,
    description: `${tauri.bundle.shortDescription}\n${tauri.bundle.longDescription}`,
    other: cliName,
    // The desktop package includes the CLI, so it stands in for it.
    provides: true,
    // Arch dependencies also serve the AUR.
    depends: {
      deb: ["libgtk-4-1 (>= 4.14)", "libwebkitgtk-6.0-4"],
      rpm: ["gtk4 >= 4.14", "webkitgtk6.0"],
      archlinux: ["gtk4>=4.14", "webkitgtk-6.0", "desktop-file-utils", "hicolor-icon-theme"],
    },
  },
  cli: {
    name: cliName,
    description: `${tauri.productName} command line client and user backend`,
    other: desktopName,
    provides: false,
    depends: { deb: [], rpm: [], archlinux: [] },
  },
};

export function releaseVersionParts(version) {
  const parsed = semver.parse(version);
  if (!parsed || semver.valid(version) !== version || parsed.build.length > 0) {
    throw new Error(`Package version must be SemVer, got ${JSON.stringify(version)}`);
  }
  const base = `${parsed.major}.${parsed.minor}.${parsed.patch}`;
  const prerelease = parsed.prerelease.length > 0 ? parsed.prerelease.join(".") : undefined;
  return {
    // pacman sorts a trailing letter segment before the release: 1.2.3beta.4 < 1.2.3.
    arch: prerelease ? `${base}${prerelease.replace(/[^0-9A-Za-z.]+/g, ".")}` : base,
    // nfpm's forms (deb/deb.go and rpm/rpm.go formatVersion); rpm adds release 1.
    deb: prerelease ? `${base}~${prerelease}` : base,
    rpm: `${prerelease ? `${base}~${prerelease.replaceAll("-", "_")}` : base}-1`,
  };
}

// nfpm otherwise stamps entries with the time it writes each one, so an Arch
// package's .MTREE and tar headers disagree and `pacman -Qkk` reports altered
// files. Like GoReleaser's `mtime: "{{ .CommitDate }}"`, every entry gets
// SOURCE_DATE_EPOCH (reproducible-builds.org) or the commit time.
function packageTime() {
  const epoch = process.env.SOURCE_DATE_EPOCH?.trim()
    || execFileSync("git", ["log", "-1", "--format=%ct"], { cwd: appRoot, encoding: "utf8" }).trim();
  const seconds = Number(epoch);
  if (!Number.isSafeInteger(seconds) || seconds < 0) throw new Error(`Invalid package time ${JSON.stringify(epoch)}`);
  return new Date(seconds * 1000).toISOString();
}

function nfpmConfig(kind, packager, { version, arch, contents, mtime, signing, scripts, repoKey }) {
  const definition = linuxPackages[kind];
  if (!definition) throw new Error(`Unsupported Linux package kind ${JSON.stringify(kind)}`);
  if (!packagers[packager]) throw new Error(`Unsupported Linux packager ${JSON.stringify(packager)}`);
  if (!["x64", "arm64"].includes(arch)) throw new Error(`Unsupported Linux package architecture ${JSON.stringify(arch)}`);
  const versions = releaseVersionParts(version);
  // nfpm's archlinux packager drops a SemVer prerelease from pkgver
  // (arch/arch.go), so it gets the native pacman version instead.
  const pacman = packager === "archlinux";
  // Debian Policy 7.6.2: Conflicts and Replaces with the other package, plus
  // Provides from the desktop. RPM and pacman get no Obsoletes/replaces, which
  // would swap packages on every system upgrade.
  const provides = {
    deb: `${definition.other} (= ${versions.deb})`,
    rpm: `${definition.other} = ${versions.rpm}`,
    archlinux: `${definition.other}=${versions.arch}`,
  }[packager];
  return {
    name: definition.name,
    arch: arch === "x64" ? "amd64" : "arm64",
    platform: "linux",
    version: pacman ? versions.arch : version,
    version_schema: pacman ? "none" : "semver",
    mtime,
    section: "utils",
    priority: "optional",
    maintainer,
    homepage: tauri.bundle.homepage,
    license: "Apache-2.0",
    description: definition.description,
    depends: [
      ...definition.depends[packager],
      ...(packager === "deb" ? ["debconf (>= 0.5) | debconf-2.0"] : []),
    ],
    provides: definition.provides ? [provides] : [],
    conflicts: [definition.other],
    replaces: packager === "deb" ? [definition.other] : [],
    contents: [
      ...contents,
      {
        src: path.join(installer, "linux-restart-user-service.sh"),
        dst: "/usr/libexec/private-ai-proxy/restart-user-service",
        file_info: { mode: 0o755 },
      },
      ...(pacman ? [{ src: path.join(installer, "40-private-ai-proxy-restart.hook"), dst: "/usr/share/libalpm/hooks/40-private-ai-proxy-restart.hook" }] : []),
      ...(repoKey ? [{
        src: repoKey,
        dst: `${archiveKeyring}.${packager === "rpm" ? "asc" : "gpg"}`,
        file_info: { mode: 0o644 },
      }] : []),
    ],
    overrides: {
      [packager]: { scripts: { preremove: linuxPreremove, ...scripts } },
    },
    deb: {
      compression: "xz",
      scripts: {
        config: path.join(installer, "linux-deb-config.sh"),
        templates: path.join(installer, "linux-deb-templates"),
      },
    },
    ...(packager === "rpm" ? {
      rpm: {
        scripts: { posttrans: path.join(installer, "linux-rpm-posttrans.sh") },
        ...(signing ? { signature: { key_file: signing.keyFile, key_id: signing.keyId } } : {}),
      },
    } : {}),
    archlinux: { packager: maintainer },
  };
}

async function repositoryScripts(packager, version, scratch) {
  if (packager === "archlinux") return {};
  const scripts = {};
  const channel = semver.prerelease(version) ? "beta" : "stable";
  const substitutions = {
    REPO_URL: repositoryUrl,
    KEYRING: archiveKeyring,
    APT_SUITES: channel === "beta" ? "stable beta" : "stable",
    RPM_BETA_REPO: channel === "beta" ? "yes" : "no",
  };
  for (const script of ["postinstall", "postremove"]) {
    const name = `linux-${packager}-${script}.sh`;
    const template = await readFile(path.join(installer, name), "utf8");
    const file = path.join(scratch, name);
    await writeFile(file, template.replace(/@([A-Z_]+)@/g, (_, key) => substitutions[key]));
    scripts[script] = file;
  }
  return scripts;
}

async function releaseSigning() {
  if (!process.env.RELEASE_CHANNEL) return undefined;
  const {
    PAP_LINUX_SIGNING_KEY_FILE: keyFile,
    PAP_LINUX_SIGNING_PUBLIC_KEY: publicKey,
    PAP_LINUX_SIGNING_KEYRING: keyring,
    PAP_LINUX_SIGNING_FINGERPRINT: fingerprint,
  } = process.env;
  if (!keyFile || !(await stat(keyFile).catch(() => undefined))?.isFile() || !/^[0-9A-F]{40}$/.test(fingerprint ?? "")) {
    throw new Error("Missing prepared Linux release signing key. Set LINUX_SIGNING_KEY in desktop-release.");
  }
  if (!keyring || !publicKey || !(await stat(keyring).catch(() => undefined))?.isFile()
    || !(await stat(publicKey).catch(() => undefined))?.isFile()) {
    throw new Error("Missing Linux release keyring. Prepare it from packaging/linux-signing-key.asc.");
  }
  // nfpm accepts a 64-bit OpenPGP key ID, the last 16 digits of a v4 fingerprint.
  return { keyFile, publicKey, keyring, keyId: fingerprint.slice(-16) };
}

// Writes `<output>/<artifact name>` in every Linux format and returns the paths.
export async function buildLinuxPackages({ kind, version, arch, contents, output }) {
  const signing = await releaseSigning();
  const mtime = packageTime();
  await mkdir(output, { recursive: true });
  const scratch = await mkdtemp(path.join(output, ".pap-nfpm-"));
  const packages = [];
  try {
    // Keep local packages installable against the signed repository without access
    // to the release signing secret. Arch keeps its existing keyring behavior.
    const keyring = signing?.keyring ?? path.join(scratch, "archive-keyring.gpg");
    if (!signing) {
      execFileSync("gpg", ["--batch", "--no-options", "--homedir", scratch, "--output", keyring, "--dearmor", publicKey], { stdio: "inherit" });
    }
    for (const [packager, suffix] of Object.entries(packagers)) {
      const config = path.join(scratch, `${packager}.json`);
      const scripts = await repositoryScripts(packager, version, scratch);
      const repoKey = { deb: keyring, rpm: signing?.publicKey ?? publicKey, archlinux: signing?.keyring }[packager];
      await writeFile(config, JSON.stringify(nfpmConfig(kind, packager, {
        version, arch, contents, mtime, signing, scripts, repoKey,
      })));
      const target = path.join(output, artifactName({ version, platform: "linux", arch, suffix, cli: kind === "cli" }));
      execFileSync(process.env.NFPM ?? "nfpm", ["package", "--config", config, "--packager", packager, "--target", target], { stdio: "inherit" });
      packages.push(target);
    }
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
  return packages;
}
