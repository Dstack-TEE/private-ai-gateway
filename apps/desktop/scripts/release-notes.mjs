import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { artifactName, desktopPackages } from "./release-artifacts.mjs";
import { releaseChannel } from "./release-channel.mjs";

// release-please writes the changelog as the draft release's notes; the
// release job puts the download links above it and the integrity details
// below it. The markers let a rerun replace both instead of adding more.
const downloadsBlock = "desktop-downloads";
const integrityBlock = "desktop-integrity";
const macAppStore = "https://apps.apple.com/app/private-ai-proxy/id6814051406";
const intelMacNotice = "**Intel Macs:** support is deprecated and ends with the last release of July 2027. Apple silicon Macs are not affected.";
const linuxPrimaryFingerprint = "1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140";

const platformTitles = {
  "macos-arm64": "macOS Apple Silicon",
  "macos-x64": "macOS Intel",
  "windows-x64": "Windows x64",
  "windows-arm64": "Windows ARM64",
  "linux-x64": "Linux x64",
  "linux-arm64": "Linux ARM64",
};
// One row per platform, in build-matrix order.
const platforms = [...new Map(desktopPackages.map(({ platform, arch }) => [`${platform}-${arch}`, { platform, arch }])).entries()]
  .map(([id, build]) => {
    const title = platformTitles[id];
    if (!title) throw new Error(`Missing release-note title for ${id}`);
    return { ...build, title };
  });
const linuxPackages = [".deb", ".rpm", ".pkg.tar.zst"];
const installerSuffixes = { macos: [".dmg"], windows: [".exe"], linux: linuxPackages };
const archiveSuffixes = { macos: [".tar.gz"], windows: [".zip"], linux: [".tar.gz", ...linuxPackages] };

/**
 * The download and integrity sections for the release in `directory`, whose
 * latest.json names the version. Only files present in `directory` are linked.
 */
export async function releaseSections(directory, repository, commit) {
  if (!directory || !/^[\w.-]+\/[\w.-]+$/.test(repository ?? "")) {
    throw new Error("Supply artifact directory and repository");
  }
  if (!/^[0-9a-f]{40}$/.test(commit ?? "")) throw new Error("Supply the 40-character build commit");

  const manifest = JSON.parse(await readFile(path.join(directory, "latest.json"), "utf8"));
  const release = releaseChannel(manifest.version, manifest.channel);
  const files = new Set(
    (await readdir(directory, { withFileTypes: true }))
      .filter((entry) => entry.isFile())
      .map((entry) => entry.name),
  );
  const link = (name) => `https://github.com/${repository}/releases/download/${release.tag}/${name}`;
  const row = (title, names) => `| ${title} | ${names.map((name) => assetLink(name, link)).join(" · ")} |`;
  const present = (names) => names.filter((name) => files.has(name));
  const dmg = [...files].some((name) => name.endsWith(".dmg"));

  const downloads = ["## Downloads", "", "| Platform | Installer |", "| --- | --- |"];
  for (const { platform, arch, title } of platforms) {
    const installers = present(installerSuffixes[platform].map((suffix) => artifactName({ version: release.version, platform, arch, suffix })));
    if (installers.length > 0) downloads.push(row(title, installers));
  }
  if (dmg) downloads.push("", "Download the DMG for a manual macOS installation. The `.app.tar.gz` files and `latest.json` are updater assets.");
  if (files.has(artifactName({ version: release.version, platform: "macos", arch: "x64", suffix: ".dmg" }))) downloads.push("", intelMacNotice);
  // Only stable versions are uploaded to the App Store.
  if (!release.prerelease) downloads.push("", `Also on the [Mac App Store](${macAppStore}).`);
  downloads.push("", "<details>", "<summary>Standalone CLI downloads</summary>", "", "| Platform | Archive |", "| --- | --- |");
  for (const { platform, arch, title } of platforms) {
    const archives = present(archiveSuffixes[platform].map((suffix) => artifactName({ version: release.version, platform, arch, suffix, cli: true })));
    if (archives.length > 0) downloads.push(row(title, archives));
  }
  downloads.push("", "</details>");

  const integrity = [
    "## Integrity and updates",
    "",
  ];
  const checksums = `[SHA-256 checksums](${link("SHA256SUMS")})`;
  if (files.has("SHA256SUMS.asc")) {
    const key = `https://github.com/${repository}/blob/${commit}/apps/desktop/packaging/linux-signing-key.asc`;
    integrity.push(
      `- Verify the [OpenPGP signature](${link("SHA256SUMS.asc")}) on ${checksums} with the [Linux release public key](${key}) (primary fingerprint \`${linuxPrimaryFingerprint}\`), then run \`sha256sum --ignore-missing -c SHA256SUMS\` in the download directory.`,
      "- RPMs have embedded signatures. Arch packages have matching `.pkg.tar.zst.sig` assets. Both use the Linux release key.",
    );
  } else {
    integrity.push(`- Run \`sha256sum --ignore-missing -c SHA256SUMS\` in the download directory to verify files against the ${checksums}.`);
  }
  integrity.push(
    `- Build provenance and SBOMs: \`gh attestation verify <file> --repo ${repository}\`.`,
    "- Automatic updates verify Tauri signatures before installation.",
  );
  if (dmg) integrity.push("- macOS desktop packages are Developer ID signed and notarized.");
  integrity.push(`- Build commit: [\`${commit.slice(0, 7)}\`](https://github.com/${repository}/commit/${commit})`);

  return { downloads: block(downloadsBlock, downloads), integrity: block(integrityBlock, integrity) };
}

/** The download links, then `notes` without any sections an earlier run added, then the integrity details. */
export function withReleaseSections(notes, { downloads, integrity }) {
  const changelog = withoutBlock(withoutBlock(notes, downloadsBlock), integrityBlock).trim();
  return `${[downloads, changelog, integrity].filter(Boolean).join("\n\n")}\n`;
}

function block(name, lines) {
  return [`<!-- ${name} -->`, "", ...lines, "", `<!-- /${name} -->`].join("\n");
}

function withoutBlock(notes, name) {
  const start = notes.indexOf(`<!-- ${name} -->`);
  const endMarker = `<!-- /${name} -->`;
  const end = start === -1 ? -1 : notes.indexOf(endMarker, start);
  return end === -1 ? notes : notes.slice(0, start) + notes.slice(end + endMarker.length);
}

function assetLink(name, link) {
  const format = name.endsWith(".pkg.tar.zst") ? "ARCH"
    : name.endsWith(".tar.gz") ? "TAR.GZ"
    : path.extname(name).slice(1).toUpperCase();
  return `[${format}](${link(name)})`;
}

async function readStdin() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return Buffer.concat(chunks).toString("utf8");
}

// Reads the current notes on stdin and prints them with the release sections:
// node release-notes.mjs <artifact-directory> <owner/repository> <commit> < notes.md
const scriptPath = fileURLToPath(import.meta.url);
if (process.argv[1] && path.resolve(process.argv[1]) === scriptPath) {
  const [directory, repository, commit] = process.argv.slice(2);
  const sections = await releaseSections(directory, repository, commit);
  process.stdout.write(withReleaseSections(await readStdin(), sections));
}
