import { chmod, copyFile, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import path from "node:path";
import { execFileSync, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import {
  binaryPackages,
  distribution,
  MAC_APP_STORE_DISTRIBUTION,
  MAC_APP_STORE_SIDECARS,
  MACOS_TARGETS,
  runtimeBuildVersion,
  UNIVERSAL_MACOS_TARGET,
} from "./distribution.mjs";
import { assertWebBundle } from "./package-cli.mjs";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const debug = process.argv.includes("--debug");
const profile = debug ? "debug" : "release";
const cargo = process.env.CARGO ?? "cargo";
const rustc = process.env.RUSTC ?? "rustc";
const buildVersion = runtimeBuildVersion();
const buildEnv = {
  ...process.env,
  ...(path.isAbsolute(cargo) ? { PATH: `${path.dirname(cargo)}${path.delimiter}${process.env.PATH ?? ""}` } : {}),
  ...(buildVersion ? { PAP_BUILD_VERSION: buildVersion } : {}),
};
const rustcOutput = execFileSync(rustc, ["-vV"], { cwd: appRoot, encoding: "utf8", env: buildEnv });
const explicitTarget = process.env.PAP_BUILD_TARGET?.trim();
const targetTriple = explicitTarget || rustcOutput.match(/^host: (.+)$/m)?.[1];
if (!targetTriple) {
  throw new Error("Cannot determine the Rust host target triple");
}
const universal = targetTriple === UNIVERSAL_MACOS_TARGET;
if (universal && process.platform !== "darwin") throw new Error("Universal macOS builds require macOS and Xcode");
const targets = universal ? MACOS_TARGETS : [targetTriple];

const { target_directory: targetDirectory } = JSON.parse(execFileSync(cargo, [
  "metadata", "--no-deps", "--format-version", "1",
], { cwd: appRoot, env: buildEnv, encoding: "utf8" }));
const destinationDir = path.join(appRoot, "src-tauri/binaries");
await rm(destinationDir, { recursive: true, force: true });
await mkdir(destinationDir, { recursive: true });

// Executables embedded by the Tauri shell. The helper remains a console
// process so credential commands work on Windows.
const appStore = distribution() === MAC_APP_STORE_DISTRIBUTION;
const sidecars = Object.entries(binaryPackages)
  .filter(([name]) => !appStore || MAC_APP_STORE_SIDECARS.includes(name));
// The service embeds the browser UI; the App Store build omits it.
if (!appStore) {
  // Node refuses to spawn Windows .cmd shims without a shell (CVE-2024-27980).
  // The arguments are constant, so running npm through the shell is safe.
  execFileSync("npm", ["run", "build:web"], {
    cwd: appRoot,
    env: buildEnv,
    stdio: "inherit",
    shell: process.platform === "win32",
  });
  await assertWebBundle();
}

for (const [name, packageName] of sidecars) {
  for (const target of targets) {
    const buildArgs = ["build", "--locked", "--package", packageName, "--bin", name];
    if (appStore) {
      // Replacing the default features drops the CLI package's web UI.
      buildArgs.push("--no-default-features", "--features", "mac-app-store");
    }
    if (explicitTarget) buildArgs.push("--target", target);
    if (!debug) buildArgs.push("--release");
    const build = spawnSync(cargo, buildArgs, { cwd: appRoot, env: buildEnv, stdio: "inherit" });
    if (build.error) throw build.error;
    if (build.status !== 0) throw new Error(`cargo build ${name} (${target}) failed: ${build.status ?? "unknown"}`);
  }
  const executable = process.platform === "win32" ? `${name}.exe` : name;
  const sources = targets.map((target) => path.join(targetDirectory, ...(explicitTarget ? [target] : []), profile, executable));
  const destination = path.join(destinationDir, `${name}-${targetTriple}${process.platform === "win32" ? ".exe" : ""}`);
  const scratch = await mkdtemp(path.join(destinationDir, ".stage-"));
  try {
    const staged = path.join(scratch, executable);
    if (universal) {
      execFileSync("xcrun", ["lipo", "-create", ...sources, "-output", staged], { stdio: "inherit" });
      // Xcode 27's lipo accepts one architecture per -verify_arch, so compare -archs.
      const archs = execFileSync("xcrun", ["lipo", "-archs", staged], { encoding: "utf8" }).trim().split(/\s+/).sort().join(" ");
      if (archs !== "arm64 x86_64") throw new Error(`${name} is not a Universal macOS executable: ${archs}`);
      // tauri-build also needs each thin binary during its two Cargo builds.
      for (const [index, target] of targets.entries()) {
        const filename = `${name}-${target}`;
        const thin = path.join(scratch, filename);
        await copyFile(sources[index], thin);
        await chmod(thin, 0o755);
        await rename(thin, path.join(destinationDir, filename));
      }
    } else {
      await copyFile(sources[0], staged);
    }
    if (process.platform !== "win32") await chmod(staged, 0o755);
    await rename(staged, destination);
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
  console.log(`Bundled ${destination}`);
}
