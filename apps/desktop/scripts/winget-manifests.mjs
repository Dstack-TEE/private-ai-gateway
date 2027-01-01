import { mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { dump } from "js-yaml";

import { aliases, binaries } from "./distribution.mjs";
import { artifactName, desktopPackages } from "./release-artifacts.mjs";

export function wingetAssets(version) {
  return desktopPackages.filter(({ platform }) => platform === "windows").flatMap((entry) => [
    { ...entry, cli: false }, { ...entry, suffix: ".zip", cli: true },
  ].map((variant) => ({ ...variant, name: artifactName({ version, ...variant }) })));
}

export async function writeWingetManifests(output, { version, repository, revision, releaseDate, releaseNotesUrl }, assets) {
  const { productName, bundle } = JSON.parse(await readFile(new URL("../src-tauri/tauri.conf.json", import.meta.url)));
  const { license } = JSON.parse(await readFile(new URL("../package.json", import.meta.url)));
  const { publisher, homepage, shortDescription, longDescription } = bundle;
  const compact = (value) => value.replace(/[^a-zA-Z0-9]/g, "");
  const identifier = `${compact(publisher)}.${compact(productName)}`;
  const web = `https://github.com/${repository}`;
  const manifestVersion = "1.28.0";
  const locale = "en-US";
  const manifests = [];

  for (const cli of [false, true]) {
    const id = cli ? `${identifier}.CLI` : identifier;
    const directory = path.join(output, "manifests", id[0].toLowerCase(), ...id.split("."), version);
    await mkdir(directory, { recursive: true });
    const write = (kind, suffix, contents) => writeFile(path.join(directory, `${id}${suffix}.yaml`),
      `# yaml-language-server: $schema=https://aka.ms/winget-manifest.${kind}.${manifestVersion}.schema.json\n`
        + dump({ PackageIdentifier: id, PackageVersion: version, ...contents, ManifestType: kind, ManifestVersion: manifestVersion }, { lineWidth: -1 }));
    await write("version", "", { DefaultLocale: locale });
    await write("defaultLocale", `.locale.${locale}`, {
      PackageLocale: locale, Publisher: publisher, PublisherUrl: homepage,
      PublisherSupportUrl: `${web}/issues`, PrivacyUrl: "https://phala.com/privacy",
      PackageName: cli ? `${productName} CLI` : productName,
      PackageUrl: web, License: license, LicenseUrl: `${web}/blob/${revision}/LICENSE`,
      ShortDescription: cli ? `${productName} command-line client` : shortDescription,
      Description: longDescription, ReleaseNotesUrl: releaseNotesUrl,
    });
    await write("installer", ".installer", {
      InstallerType: cli ? "zip" : "nullsoft",
      ...(cli ? { NestedInstallerType: "portable", Commands: [aliases[0]], ArchiveBinariesDependOnPath: true } : {
        Scope: bundle.windows.nsis.installMode === "currentUser" ? "user" : "machine",
        ProductCode: productName,
        AppsAndFeaturesEntries: [{ DisplayName: productName, Publisher: publisher, ProductCode: productName }],
      }),
      ReleaseDate: releaseDate,
      Installers: assets.filter((asset) => asset.cli === cli).map(({ arch, name, url, sha256 }) => ({
        Architecture: arch, InstallerUrl: url, InstallerSha256: sha256.toUpperCase(),
        ...(cli && { NestedInstallerFiles: [{
          RelativeFilePath: `${path.basename(name, ".zip")}/${binaries[0]}.exe`,
          PortableCommandAlias: aliases[0],
        }] }),
      })),
    });
    manifests.push({ id, directory, cli, productName });
  }
  return manifests;
}
