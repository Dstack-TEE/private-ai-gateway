import { execFileSync } from "node:child_process";
import { copyFile, cp, mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { parseArgs } from "node:util";
import {
  MAC_APP_STORE_DISTRIBUTION, MACOS_TARGETS, runtimeBuildVersion,
  takeDistributionArgument, UNIVERSAL_MACOS_TARGET,
} from "./distribution.mjs";
import { versionRelease } from "./release-channel.mjs";
import { releaseConfig } from "./release-config.mjs";
import { stageStoreProject } from "./package-app-store.mjs";
import { packageLinux } from "./nsh-linux.mjs";

const root = path.resolve(import.meta.dirname, "..");
const { productName, identifier, version } = JSON.parse(await readFile(path.join(root, "src-tauri/tauri.conf.json"), "utf8"));
const { args, distribution } = takeDistributionArgument(process.argv.slice(2));
const { values } = parseArgs({ args, options: {
  target: { type: "string", short: "t" },
  bundles: { type: "string", short: "b" },
} });
const store = distribution === MAC_APP_STORE_DISTRIBUTION;
const platform = { darwin: "macos", win32: "windows", linux: "linux" }[process.platform];
const requested = values.target ?? process.env.PAP_BUILD_TARGET?.trim();
const target = store ? UNIVERSAL_MACOS_TARGET : requested;
const formats = store ? "app" : { macos: "app,dmg", windows: "nsis", linux: "deb,rpm" }[platform];
const bundles = values.bundles ?? formats;
if (!platform || (store && platform !== "macos")) throw new Error(`Unsupported ${distribution} platform ${process.platform}`);
if (requested && (store ? requested !== target : platform !== "macos" || !MACOS_TARGETS.includes(requested))) {
  throw new Error(`Unsupported ${distribution} build target ${requested}`);
}
if (bundles !== formats && !(platform === "macos" && bundles === "app")) throw new Error(`Expected --bundles ${formats}`);
const { channel } = versionRelease(version);
const release = releaseConfig(distribution);
if (store && channel !== "stable") throw new Error("Mac App Store builds require a stable version");
if (process.env.RELEASE_CHANNEL && process.env.RELEASE_CHANNEL !== channel) throw new Error("Release channel differs from the package version");
if (!store && process.env.RELEASE_CHANNEL && !release.plugins?.updater) throw new Error("Direct releases require updater configuration");
const env = {
  ...process.env,
  PAP_DISTRIBUTION: distribution,
  PAP_BUILD_TARGET: target || "",
  PAP_BUILD_VERSION: runtimeBuildVersion() ?? version,
  ...(platform === "macos" ? { MACOSX_DEPLOYMENT_TARGET: "14.0" } : {}),
};
const manifest = JSON.parse(await readFile(path.join(root, "nsh.json"), "utf8"));
const host = manifest.dependencies?.["pap-host"];
if (!host?.path || (host.targets && !host.targets.includes(platform))) throw new Error("Missing native pap-host dependency for this platform");
if (manifest.updater) throw new Error("PAP distributes updates through its signed desktop feeds");
if (host.features?.includes("mac-app-store")) throw new Error("The packaging script selects the App Store feature");

const run = (command, args, environment = env) => execFileSync(command, args, { cwd: root, env: environment, stdio: "inherit" });
// The Direct sidecars also ship as the standalone CLI, which supports macOS 13.
const sidecarEnv = platform === "macos" && !store ? { ...env, MACOSX_DEPLOYMENT_TARGET: "13.0" } : env;
run(process.execPath, ["scripts/bundle-sidecars.mjs"], sidecarEnv);
if (platform === "macos") run(process.execPath, ["scripts/prepare-macos-icon.mjs"]);
const staging = path.join(root, "target/nsh", distribution);
await mkdir(staging, { recursive: true });
const scratch = await mkdtemp(path.join(staging, ".package-"));
try {
  const project = store ? await stageStoreProject(scratch, manifest) : root;
  const arch = { "aarch64-apple-darwin": "arm64", "x86_64-apple-darwin": "x86_64", [UNIVERSAL_MACOS_TARGET]: "universal" }[target];
  run(env.NSH_BIN || "nsh", [
    "package", project, "--target", platform, "--out", scratch,
    "--name", productName, "--id", identifier, "--app-version", version,
    "--icon", path.join(project, "src-tauri/icons/icon.png"),
    ...(arch ? ["--arch", arch] : []),
  ]);
  const mac = platform === "macos";
  const directory = mac ? path.join(scratch, `${productName}.app/Contents`) : path.join(scratch, productName);
  const resources = path.join(directory, mac ? "Resources/nsh" : "nsh");
  const info = JSON.parse(await readFile(path.join(resources, "app.json"), "utf8"));
  if (info.id !== identifier || info.version !== version || !(await stat(path.join(resources, "bundle.nshc"))).size) {
    throw new Error("Incomplete NSH package or mismatched release metadata");
  }
  // NSH 0.10 strips punctuation from Unix executable names and keeps spaces on Windows.
  const executable = productName.replace(/[^a-zA-Z0-9]/g, "");
  const runnerName = platform === "windows" ? productName + ".exe" : executable;
  const runner = path.join(directory, mac ? "MacOS" : "", runnerName);
  const binary = await stat(runner);
  if (!binary.isFile() || !binary.size) throw new Error("Missing Native Shell executable");
  if (platform === "linux") {
    await packageLinux({
      directory, executable, identifier, version, env, updater: release.plugins?.updater,
      sidecars: path.join(root, "src-tauri/binaries"), output: path.join(root, "release"),
    });
  } else {
    // Keep Cargo's own build products separate from the prebuilt NSH runner.
    const output = path.join(staging, target || "", "release");
    await mkdir(output, { recursive: true });
    await copyFile(runner, path.join(output, mac ? "private-ai-proxy-desktop" : "private-ai-proxy-desktop.exe"));
    const payload = path.join(output, "nsh");
    await rm(payload, { recursive: true, force: true });
    await cp(resources, payload, { recursive: true });
    const bundle = { ...release.bundle, resources: { [payload]: "nsh/" } };
    if (!mac) bundle.windows = { ...bundle.windows, webviewInstallMode: { type: "skip" } };
    const config = path.join(output, "nsh.bundle.json");
    await writeFile(config, JSON.stringify({ ...release, bundle }));
    run(process.execPath, [
      "node_modules/@tauri-apps/cli/tauri.js", "bundle", "--no-binary-patching", "--bundles", bundles,
      ...(store ? ["--config", "src-tauri/tauri.appstore.conf.json", "--no-sign"] : []),
      "--config", config, ...(target ? ["--target", target] : []),
    ], { ...env, CARGO_TARGET_DIR: staging });
  }
} finally {
  await rm(scratch, { recursive: true, force: true });
}
