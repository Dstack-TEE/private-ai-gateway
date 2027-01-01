import { cliTargets } from "./distribution.mjs";

// Public artifact names and the updater key each signed desktop package serves.
export const desktopPackages = cliTargets.flatMap(({ platform, arch }) => {
  const cpu = arch === "arm64" ? "aarch64" : "x86_64";
  const artifacts = {
    macos: [[".app.tar.gz", `darwin-${cpu}`]],
    windows: [[".exe", `windows-${cpu}`]],
    linux: [[".deb", `linux-${cpu}-deb`], [".rpm", `linux-${cpu}-rpm`]],
  };
  return artifacts[platform].map(([suffix, target]) => ({ platform, arch, suffix, target }));
});

export const desktopTargets = desktopPackages.map((entry) => entry.target);

// Releases up to 0.16.0 carry this target, and their feeds can be published again.
const retiredTargets = ["darwin-x86_64"];

export function manifestTargets(manifest) {
  const targets = Object.keys(manifest?.platforms ?? {});
  if (targets.length === 0) {
    throw new Error("Update manifest contains no desktop targets");
  }
  const unsupported = targets.filter((target) => ![...desktopTargets, ...retiredTargets].includes(target));
  if (unsupported.length > 0) {
    throw new Error(`Update manifest contains unsupported desktop targets: ${unsupported.join(", ")}`);
  }
  return targets;
}

export function artifactName({ version, platform, arch, suffix = "", cli = false }) {
  return `private-ai-proxy${cli ? "-cli" : ""}-${version}-${platform}-${arch}${suffix}`;
}

export const releaseChecksumAssets = ["SHA256SUMS", "SHA256SUMS.asc"];

// Every published file, including the checksum list and its signature.
export function releaseAssetNames(version) {
  const names = [
    ...desktopPackages.map((entry) => artifactName({ version, ...entry })),
    "install-private-ai-proxy.sh",
    "install-private-ai-proxy.ps1",
    "latest.json",
    ...releaseChecksumAssets,
  ];
  for (const { platform, arch } of cliTargets) {
    const installers = { macos: [".dmg"], windows: [], linux: [".pkg.tar.zst", ".pkg.tar.zst.sig"] };
    const archives = { macos: [".tar.gz"], windows: [".zip"], linux: [".tar.gz", ".deb", ".rpm", ".pkg.tar.zst", ".pkg.tar.zst.sig"] };
    names.push(...installers[platform].map((suffix) => artifactName({ version, platform, arch, suffix })));
    names.push(...archives[platform].map((suffix) => artifactName({ version, platform, arch, suffix, cli: true })));
  }
  return names.sort();
}
