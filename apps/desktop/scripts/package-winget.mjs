#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { dump } from "js-yaml";

import { aliases, binaries } from "./distribution.mjs";
import { artifactName, desktopPackages, releaseChecksumAssets } from "./release-artifacts.mjs";
import { downloadReleaseFiles, downloadSignedRelease, verifyReleaseFiles } from "./release-download.mjs";
import { publishedRelease } from "./release-channel.mjs";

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

const app = JSON.parse(await readFile(new URL("../src-tauri/tauri.conf.json", import.meta.url)));
const { license } = JSON.parse(await readFile(new URL("../package.json", import.meta.url)));
const { publisher, homepage, shortDescription, longDescription } = app.bundle;
const compact = (value) => value.replace(/[^a-zA-Z0-9]/g, "");
const identifier = `${compact(publisher)}.${compact(app.productName)}`;
const web = `https://github.com/${repository}`;
const manifestVersion = "1.28.0";
const locale = "en-US";
const installers = desktopPackages.filter(({ platform }) => platform === "windows");
const pairs = installers.flatMap((entry) => [
  { ...entry, cli: false }, { ...entry, suffix: ".zip", cli: true },
].map((variant) => ({ ...variant, name: artifactName({ version, ...variant }) })));
// This release predates OpenPGP checksums and links the Windows CRT dynamically.
const legacyRelease = tag === "desktop-v0.11.1";
const [checksumFile, signatureFile] = releaseChecksumAssets;
const assetNames = new Set(release.assets.map(({ name }) => name));
const useProvenance = legacyRelease && !assetNames.has(signatureFile);
if (!assetNames.has(checksumFile) || (!useProvenance && !assetNames.has(signatureFile))) {
  throw new Error("Missing signed release checksums");
}
const scratch = await mkdtemp(path.join(os.tmpdir(), "pap-winget-"));
try {
  const names = pairs.map(({ name }) => name);
  let sums;
  if (useProvenance) {
    downloadReleaseFiles(repository, tag, scratch, [checksumFile, ...names]);
    sums = await verifyReleaseFiles(scratch, names);
    for (const name of names) {
      execFileSync("gh", ["attestation", "verify", path.join(scratch, name), "--repo", repository,
        "--signer-workflow", `${repository}/.github/workflows/desktop-native.yml`,
        "--source-ref", `refs/tags/${tag}`], { stdio: "inherit" });
    }
  } else {
    const key = fileURLToPath(new URL("../packaging/linux-signing-key.asc", import.meta.url));
    const keyring = path.join(scratch, "release-keyring.gpg");
    execFileSync("gpg", ["--batch", "--dearmor", "--output", keyring, key], { stdio: "inherit" });
    sums = await downloadSignedRelease(repository, tag, scratch, names, keyring);
  }
  const entries = [];
  for (const { arch, cli, name } of pairs) {
    const asset = release.assets.find((asset) => asset.name === name);
    if (asset?.browser_download_url !== `${web}/releases/download/${tag}/${name}`) {
      throw new Error(`Missing or unexpected release asset URL for ${name}`);
    }
    const installer = {
      Architecture: arch, InstallerUrl: asset.browser_download_url, InstallerSha256: sums[name].toUpperCase(),
      ...(legacyRelease ? { Dependencies: { PackageDependencies: [{ PackageIdentifier: `Microsoft.VCRedist.2015+.${arch}` }] } } : {}),
    };
    if (cli) {
      const directory = path.basename(name, ".zip");
      const contents = new Set(execFileSync("unzip", ["-Z1", path.join(scratch, name)], { encoding: "utf8" }).trimEnd().split("\n"));
      for (const binary of binaries) {
        if (!contents.has(`${directory}/${binary}.exe`)) throw new Error(`Missing ${binary}.exe in ${name}`);
      }
      installer.NestedInstallerFiles = [{
        RelativeFilePath: `${directory}/${binaries[0]}.exe`,
        PortableCommandAlias: aliases[0],
      }];
    }
    entries.push({ cli, installer });
  }

  for (const cli of [false, true]) {
    const id = cli ? `${identifier}.CLI` : identifier;
    const manifestDir = path.join(output, "manifests", id[0].toLowerCase(), ...id.split("."), version);
    await mkdir(manifestDir, { recursive: true });
    const write = (kind, suffix, contents) => writeFile(path.join(manifestDir, `${id}${suffix}.yaml`),
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${kind}.${manifestVersion}.schema.json\n`
        + dump({ PackageIdentifier: id, PackageVersion: version, ...contents, ManifestType: kind, ManifestVersion: manifestVersion }, { lineWidth: -1 }));
    await write("version", "", { DefaultLocale: locale });
    await write("defaultLocale", `.locale.${locale}`, {
      PackageLocale: locale, Publisher: publisher, PublisherUrl: homepage,
      PublisherSupportUrl: `${web}/issues`, PackageName: cli ? `${app.productName} CLI` : app.productName,
      PackageUrl: web, License: license, LicenseUrl: `${web}/blob/${tag}/LICENSE`,
      ShortDescription: cli ? `${app.productName} command-line client` : shortDescription,
      Description: longDescription, ReleaseNotesUrl: release.html_url,
    });
    await write("installer", ".installer", {
      InstallerType: cli ? "zip" : "nullsoft",
      ...(cli ? { NestedInstallerType: "portable", Commands: [aliases[0]] } : {
        Scope: app.bundle.windows.nsis.installMode === "currentUser" ? "user" : "machine",
        ProductCode: app.productName,
        AppsAndFeaturesEntries: [{ DisplayName: app.productName, Publisher: publisher, ProductCode: app.productName }],
      }),
      ReleaseDate: release.published_at.slice(0, 10),
      Installers: entries.filter((entry) => entry.cli === cli).map(({ installer }) => installer),
    });
  }
} finally {
  await rm(scratch, { recursive: true, force: true });
}
