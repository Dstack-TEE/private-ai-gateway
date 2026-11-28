import { readFileSync } from "node:fs";
import { appVersion } from "./release-channel.mjs";

const manifest = JSON.parse(readFileSync(new URL("../packaging/distribution.json", import.meta.url), "utf8"));
export const binaryPackages = manifest.binaries;
export const binaries = Object.keys(binaryPackages);
export const aliases = manifest.aliases;
export const cliTargets = manifest.targets;

export const DIRECT_DISTRIBUTION = "direct";
export const MAC_APP_STORE_DISTRIBUTION = "mac-app-store";
export const MAC_APP_STORE_SIDECARS = Object.freeze([
  "private-ai-proxy-service",
]);
// Mac App Store builds, and the CLI packaged from them, are Universal.
export const UNIVERSAL_MACOS_TARGET = "universal-apple-darwin";
export const MACOS_TARGETS = cliTargets.filter(({ platform }) => platform === "macos").map(({ rustTarget }) => rustTarget);

export function distribution(value = process.env.PAP_DISTRIBUTION) {
  const channel = value?.trim() || DIRECT_DISTRIBUTION;
  if (channel !== DIRECT_DISTRIBUTION && channel !== MAC_APP_STORE_DISTRIBUTION) {
    throw new Error(`Unsupported desktop distribution: ${JSON.stringify(channel)}`);
  }
  return channel;
}

export function takeDistributionArgument(args) {
  let selected;
  const remaining = [];
  for (let index = 0; index < args.length; index += 1) {
    const argument = args[index];
    if (argument === "--distribution") {
      selected = args[index + 1];
      if (!selected) throw new Error("--distribution requires a value");
      index += 1;
    } else if (argument.startsWith("--distribution=")) {
      selected = argument.slice("--distribution=".length);
    } else {
      remaining.push(argument);
    }
  }
  return { distribution: distribution(selected), args: remaining };
}

// CFBundleVersion: up to three period-separated integers, at most 18
// characters (Apple TN2420, "Numbering Conventions").
export function validateAppStoreBuildNumber(value) {
  if (typeof value !== "string" || value.length > 18 || !/^\d+(?:\.\d+){0,2}$/.test(value)) {
    throw new Error("App Store build number must be one to three period-separated integers of at most 18 characters");
  }
  return value;
}

// App Store builds of one marketing version differ only in CFBundleVersion.
// The backend handshake compares build versions, so it carries that number.
export function runtimeBuildVersion(env = process.env) {
  const build = env.APPLE_APP_STORE_BUILD_NUMBER?.trim();
  return build ? `${appVersion()}+${build}` : undefined;
}
