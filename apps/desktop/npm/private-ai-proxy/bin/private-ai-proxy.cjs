#!/usr/bin/env node
"use strict";

const { spawnSync } = require("node:child_process");
const { accessSync, constants } = require("node:fs");
const path = require("node:path");

// Each target's native binaries are a version of this package, such as
// private-ai-proxy@1.2.3-linux-x64, installed through an optional dependency
// alias such as private-ai-proxy-linux-x64. The package manager installs only
// the one whose os/cpu match, as for @openai/codex's bin/codex.js.
function platformPackage(platform, arch, dependencies) {
  const target = `${platform}-${arch}`;
  const alias = `private-ai-proxy-${target}`;
  if (!Object.hasOwn(dependencies, alias)) return undefined;
  return {
    alias,
    target,
    executable: `vendor/private-ai-proxy${platform === "win32" ? ".exe" : ""}`,
  };
}

function reinstallInstructions(version) {
  const spec = `private-ai-proxy@${version}`;
  const userAgent = process.env.npm_config_user_agent ?? "";
  if (userAgent.startsWith("npm/")) {
    return `Reinstall with: npm install --global ${spec} --include=optional`;
  }
  return `Reinstall ${spec} with optional dependencies enabled using your package manager.`;
}

function fail(message) {
  console.error(`private-ai-proxy: ${message}`);
  process.exitCode = 1;
}

// `command` becomes the binary's argv[0], as a symlink named after it would.
function main(command) {
  const target = `${process.platform}-${process.arch}`;
  const { name, version, optionalDependencies } = require("../package.json");
  const platform = platformPackage(process.platform, process.arch, optionalDependencies);
  if (target === "darwin-x64") {
    fail(`0.16.0 is the last release for Intel Macs. On an Intel Mac, install ${name}@0.16.0. `
      + "On Apple silicon, reinstall with an arm64 Node.js.");
    return;
  }
  if (!platform) {
    const supportedTargets = Object.keys(optionalDependencies).map((alias) => alias.slice(name.length + 1));
    fail(`unsupported platform ${target}; supported platforms are ${supportedTargets.join(", ")}`);
    return;
  }

  const expectedVersion = `${version}-${platform.target}`;
  let manifestPath;
  try {
    manifestPath = require.resolve(`${platform.alias}/package.json`);
  } catch (error) {
    if (error?.code !== "MODULE_NOT_FOUND") throw error;
    fail(`the native binaries for ${target} (private-ai-proxy@${expectedVersion}) are not installed. `
      + "Optional dependencies were omitted (--omit=optional or --no-optional) or their download failed. "
      + reinstallInstructions(version));
    return;
  }

  // An update that could not replace the native package, for example because
  // a running process locked its files on Windows, leaves an older version.
  const installedVersion = require(manifestPath).version;
  if (installedVersion !== expectedVersion) {
    fail(`the installed native binaries are private-ai-proxy@${installedVersion}, expected ${expectedVersion}. `
      + `Stop any running private-ai-proxy processes. ${reinstallInstructions(version)}`);
    return;
  }

  const executable = path.join(path.dirname(manifestPath), platform.executable);
  try {
    accessSync(executable, process.platform === "win32" ? constants.F_OK : constants.X_OK);
  } catch {
    fail(`the native executable is missing or not executable in ${path.dirname(manifestPath)}. `
      + reinstallInstructions(version));
    return;
  }

  const result = spawnSync(executable, process.argv.slice(2), {
    argv0: command,
    env: { ...process.env, PAP_NODE_PACKAGE_ROOT: path.dirname(require.resolve("../package.json")) },
    stdio: "inherit",
    windowsHide: false,
  });
  if (result.error) throw result.error;
  if (result.signal) {
    process.kill(process.pid, result.signal);
    return;
  }
  process.exitCode = result.status ?? 1;
}

function run(command) {
  try {
    main(command);
  } catch (error) {
    fail(error instanceof Error ? error.message : String(error));
  }
}

if (require.main === module) run("private-ai-proxy");

module.exports = { platformPackage, run };
