import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { once } from "node:events";
import { lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";

import { assertLoginBackend, launchdLabel, launchdTarget, restartInstalledBackend, serviceStdio, waitFor } from "./install-lifecycle.mjs";
import { installWithWinGet } from "./winget-install.mjs";

const env = process.env;
const { PAP_E2E_INSTALL_METHOD: method, PAP_E2E_PLATFORM: platform, PAP_E2E_TAG: tag, RUNNER_TEMP } = env;
const live = env.PAP_E2E_LIVE === "true";
const apiKey = env.PAP_E2E_API_KEY;
delete env.PAP_E2E_API_KEY;
assert.equal(env.GITHUB_ACTIONS, "true", "Native install E2E requires a disposable GitHub Actions runner");
assert.ok(!live || apiKey, "The desktop-e2e environment did not supply PAP_E2E_API_KEY");

const windows = process.platform === "win32";
const osName = windows ? "windows" : "macos";
assert.equal(`${osName}-${process.arch}`, platform, "Runner OS or architecture differs from the native package target");
const home = os.homedir();
const scratch = mkdtempSync(path.join(RUNNER_TEMP, "pap-install-e2e-"));
const commandName = windows ? "private-ai-proxy.exe" : "private-ai-proxy";
const desktopName = windows ? "private-ai-proxy-desktop.exe" : "private-ai-proxy-desktop";
const userBin = path.join(home, ".local/bin");
const launchdPlist = path.join(home, `Library/LaunchAgents/${launchdLabel}.plist`);
const formula = "dstack-tee/private-ai/private-ai-proxy";
const runKey = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const product = "Private AI Proxy";
const originalPath = env.PATH;
const opencodeConfig = path.join(home, ".config/opencode/opencode.json");
const originalConfig = {
  $schema: "https://opencode.ai/config.json",
  autoupdate: false,
  provider: { user: { name: "Original user provider" } },
};

function run(executable, args, options = {}) {
  const result = spawnSync(executable, args, { encoding: "utf8", timeout: 120_000, ...options });
  if (result.error) throw new Error(`${executable} did not finish: ${result.error.message}`, { cause: result.error });
  assert.equal(result.status, 0, `${executable} ${args.join(" ")} failed: ${result.stderr?.trim() || result.stdout?.trim() || result.signal}`);
  return result.stdout?.trim();
}

function exists(file) {
  return Boolean(lstatSync(file, { throwIfNoEntry: false }));
}

function prependPath(dir) {
  env.PATH = [dir, env.PATH].join(path.delimiter);
}

function userPath() {
  return run("pwsh.exe", ["-NoProfile", "-Command", "[Environment]::GetEnvironmentVariable('Path','User')"])
    .split(";").map((entry) => entry.trim()).filter(Boolean);
}

function registryValue(key, name) {
  const result = spawnSync("reg.exe", ["query", key, "/v", name], { encoding: "utf8", timeout: 15_000 });
  if (result.error) throw result.error;
  if (result.status === 1 && /unable to find/i.test(result.stderr)) return undefined;
  assert.equal(result.status, 0, `Could not read the Windows ${name} registration: ${result.stderr}`);
  const value = result.stdout.match(/\s+REG_(?:EXPAND_)?SZ\s+(.+)/)?.[1].trim();
  assert.ok(value, `Could not parse the Windows ${name} registration`);
  return value;
}

function assertPath(actual, expected, description) {
  assert.equal(realpathSync(actual), realpathSync(expected), description);
}

function nsis(executable, argumentsText) {
  // NSIS /D and _?= take the remaining raw command line, including spaces.
  run("pwsh.exe", ["-NoProfile", "-Command", [
    "$ErrorActionPreference = 'Stop'",
    "$p = Start-Process -FilePath $env:PAP_NSIS_EXE -ArgumentList $env:PAP_NSIS_ARGS -PassThru",
    "if (!$p.WaitForExit(90000)) { throw 'NSIS did not finish within 90 seconds' }",
    "exit $p.ExitCode",
  ].join("; ")], { env: { ...env, PAP_NSIS_EXE: executable, PAP_NSIS_ARGS: argumentsText } });
}

function artifact(suffix) {
  const packages = path.join(RUNNER_TEMP, "pap-packages");
  const pattern = new RegExp(`^private-ai-proxy-(\\d+\\.\\d+\\.\\d+(?:-beta\\.\\d+)?)-${platform}\\.${suffix}$`);
  const files = readdirSync(packages).filter((file) => pattern.test(file));
  assert.equal(files.length, 1, `Expected exactly one same-run ${platform} ${suffix} installer`);
  return { file: path.join(packages, files[0]), version: files[0].match(pattern)[1] };
}

let version = tag?.replace(/^desktop-v/, "");
let directory;
let binary;
let commands;
let desktop;
let app;
let windowsPathBefore;
let winget;
let localManifestsEnabled = false;
let installed = false;

async function install() {
  if (windows) windowsPathBefore = userPath();
  switch (method) {
    case "homebrew": {
      commands = path.join(run("brew", ["--prefix"]), "bin");
      binary = path.join(commands, commandName);
      assert.ok(!exists(binary), "The Homebrew command already exists on this runner");
      run("brew", ["install", "--formula", formula]);
      break;
    }
    case "dmg": {
      const dmg = artifact("dmg");
      version = dmg.version;
      directory = "/Applications/Private AI Proxy.app";
      commands = userBin;
      binary = path.join(directory, "Contents/MacOS", commandName);
      desktop = path.join(path.dirname(binary), desktopName);
      assert.ok(!exists(directory), "The application already exists in /Applications");
      const mount = path.join(scratch, "dmg");
      mkdirSync(mount);
      run("hdiutil", ["attach", dmg.file, "-readonly", "-nobrowse", "-mountpoint", mount]);
      try {
        assert.ok(exists(path.join(mount, product + ".app")), "The DMG does not contain the Private AI Proxy app");
        run("ditto", [path.join(mount, product + ".app"), directory]);
      } finally {
        run("hdiutil", ["detach", mount]);
      }
      break;
    }
    case "script": {
      directory = path.join(env.LOCALAPPDATA, "Programs/Private AI Proxy CLI");
      commands = directory;
      binary = path.join(directory, commandName);
      assert.ok(!exists(directory), "The standalone CLI installation directory already exists");
      const response = await fetch("https://redpill.ai/private-ai-proxy/install.ps1", { signal: AbortSignal.timeout(30_000) });
      assert.ok(response.ok, `Could not download the official Windows installer: HTTP ${response.status}`);
      const script = path.join(scratch, "install.ps1");
      writeFileSync(script, Buffer.from(await response.arrayBuffer()));
      run("pwsh.exe", ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script, "-Version", version]);
      break;
    }
    case "winget":
    case "nsis": {
      const installer = artifact("exe");
      version = installer.version;
      directory = path.join(scratch, product);
      commands = directory;
      binary = path.join(directory, commandName);
      desktop = path.join(directory, desktopName);
      if (method === "winget") {
        winget = run("pwsh.exe", ["-NoProfile", "-Command", [
          "$command = Get-Command winget.exe -ErrorAction SilentlyContinue",
          "if ($command) { $command.Source } else {",
          "  $package = Get-AppxPackage Microsoft.DesktopAppInstaller",
          "  if (!$package) { throw 'Microsoft Desktop App Installer is unavailable on this runner' }",
          "  Join-Path $package.InstallLocation 'winget.exe'",
          "}",
        ].join("\n")]);
        run(winget, ["settings", "--enable", "LocalManifestFiles"]);
        localManifestsEnabled = true;
        await installWithWinGet(winget, installer, directory, scratch);
      } else {
        nsis(installer.file, `/S /D=${directory}`);
      }
      break;
    }
    default:
      assert.fail(`Unknown native installation method ${method}`);
  }
  installed = true;
  prependPath(commands);
}

const pap = (args) => run(binary, args, { stdio: serviceStdio(args) });
const status = () => JSON.parse(pap(["--json", "status"]));

function launchApp(executable, args = []) {
  app = spawn(executable, args, { stdio: "ignore", windowsHide: true });
  return once(app, "spawn");
}

async function stopApp() {
  if (!app || app.exitCode !== null || app.signalCode !== null) return;
  const exited = once(app, "exit");
  app.kill();
  await exited;
}

async function checkDesktopLogin() {
  const expected = `"${desktop}" --autostart`;
  await launchApp(desktop, ["--autostart"]);
  const entry = await waitFor("the app's Windows Open at Login registry entry", () => registryValue(runKey, product));
  assert.equal(entry.toLowerCase(), expected.toLowerCase(), "Windows Open at Login did not register the quoted installed app command");
  await waitFor("the installed Windows app to start its backend", () => status().backend);
  await stopApp();
  pap(["--yes", "service", "stop"]);
  assert.equal(status().status, "not_running", "The backend must be stopped before replaying the Windows login command");
  const [, executable, argument] = entry.match(/^"([^"]+)" (\S+)$/);
  await launchApp(executable, [argument]);
  await waitFor("the backend started by the Windows login entry", () => status().backend);
  assert.equal(registryValue(runKey, product), entry, "Replaying the login command changed the Windows Open at Login entry");
}

function checkDoctor() {
  const doctor = JSON.parse(pap(["--json", "doctor"]));
  assert.equal(doctor.backendRunning, true, "PAP doctor did not find the installed backend running");
  assertPath(doctor.cli.executable, binary, "PAP doctor identified a CLI from a different installation");
  if (method !== "homebrew") {
    assert.equal(doctor.cli.installed, true, "PAP doctor did not find the package's CLI registration");
    assertPath(doctor.cli.commandPath, path.join(commands, commandName), "PAP doctor identified an unexpected registered command");
  }
  assert.deepEqual(doctor.warnings?.agentPaths ?? [], [], "PAP doctor reported different agent paths in the shell and backend");
  assertPath(status().backend.executable, doctor.backendExecutable, "The running backend differs from PAP doctor's installed backend");
}

function checkAliases() {
  for (const alias of ["private-ai-proxy", "pap", "aci"]) {
    const expected = `private-ai-proxy ${version}`;
    if (windows) {
      const extension = alias === "private-ai-proxy" ? "exe" : "cmd";
      const found = run("where.exe", [alias]).split(/\r?\n/)[0];
      assertPath(found, path.join(commands, `${alias}.${extension}`), `${alias} did not resolve to the installed Windows command`);
      assert.equal(run("cmd.exe", ["/d", "/c", alias, "--version"]), expected, `${alias} reports an unexpected version`);
    } else {
      assertPath(run("/bin/sh", ["-c", "command -v \"$1\"", "pap-e2e", alias]), path.join(commands, alias),
        `${alias} did not resolve to the installed macOS command`);
      assert.equal(run(alias, ["--version"]), expected, `${alias} reports an unexpected version`);
    }
  }
}

function checkKnownEnvironment() {
  if (windows) {
    assert.equal(registryValue(runKey, product), undefined, "A Windows Open at Login entry already exists on this runner");
  } else {
    run("launchctl", ["print", `gui/${process.getuid()}`]);
    assert.ok(!exists(launchdPlist), "A Private AI Proxy launch agent already exists on this runner");
    // Hosted runner proxy defaults would opt the client out of supervision.
    for (const name of ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "REQUEST_METHOD"]) {
      delete env[name];
      delete env[name.toLowerCase()];
    }
  }
}

function runLiveHarness() {
  const npm = windows ? "cmd.exe" : "npm";
  const npmArgs = windows ? ["/d", "/c", "npm"] : [];
  const opencodeVersion = run(npm, [...npmArgs, "view", "opencode-ai@latest", "version"]);
  assert.match(opencodeVersion, /^\d+\.\d+\.\d+$/, "OpenCode npm latest is not an exact stable version");
  const agentPlatform = windows ? "windows" : "darwin";
  const pkg = `opencode-${agentPlatform}-${process.arch}`;
  const agentDir = path.join(scratch, "agent");
  run(npm, [...npmArgs, "install", "--prefix", agentDir, "--ignore-scripts", "--no-audit", "--no-fund", `${pkg}@${opencodeVersion}`]);
  const executable = path.join(agentDir, "node_modules", pkg, "bin", windows ? "opencode.exe" : "opencode");
  assert.equal(run(executable, ["--version"]), opencodeVersion, "The installed OpenCode executable did not match the resolved version");
  console.log(`Testing OpenCode ${opencodeVersion}`);
  prependPath(path.dirname(executable));
  run(process.execPath, ["--test-reporter=spec", "agents.test.mjs"], {
    input: apiKey,
    stdio: ["pipe", "inherit", "inherit"],
    timeout: 1_200_000,
    env: { ...env, PAP_E2E_NATIVE_INSTALL: "1", PAP_E2E_PAP: binary, PAP_E2E_AGENTS: "opencode",
      PAP_E2E_OPENCODE: executable, PAP_E2E_LAUNCHD_PLIST: launchdPlist, OPENCODE_DISABLE_AUTOUPDATE: "true" },
  });
}

async function uninstall() {
  await stopApp();
  const backendPid = status().backend?.processId;
  if (method === "winget") {
    run(winget, ["uninstall", "--product-code", product, "--silent", "--disable-interactivity"]);
  } else if (method === "nsis") {
    const uninstaller = path.join(directory, "uninstall.exe");
    nsis(uninstaller, `/S _?=${directory}`);
  } else {
    const uninstallFlag = !tag || pap(["service", "disable", "--help"]).includes("--for-uninstall") ? ["--for-uninstall"] : [];
    if (uninstallFlag.length || !windows) pap(["--yes", "service", "disable", ...uninstallFlag]);
    pap(["--yes", "service", "stop"]);
    pap(["--yes", "stop", "--offline", ...uninstallFlag]);
    if (method === "homebrew") {
      run("brew", ["uninstall", "--formula", formula]);
    } else {
      pap(["--yes", "cli", "uninstall"]);
      rmSync(directory, { recursive: true });
    }
  }
  if (backendPid) {
    assert.throws(() => process.kill(backendPid, 0), { code: "ESRCH" }, "The installed backend process survived uninstall");
  }
  for (const name of windows ? [commandName, "pap.cmd", "aci.cmd", "private-ai-proxy-service.exe", "private-ai-proxy-helper.exe", desktopName]
    : [commandName, "pap", "aci"]) {
    assert.ok(!exists(path.join(commands, name)), `Uninstall left the ${name} command or executable`);
  }
  if (windows) {
    assert.deepEqual(userPath(), windowsPathBefore, "Uninstall did not restore the user's PATH");
    assert.equal(registryValue(runKey, product), undefined, "Uninstall left the Windows Open at Login entry");
  } else {
    assert.ok(!exists(launchdPlist), "Uninstall left the launchd property list");
    const result = spawnSync("launchctl", ["print", launchdTarget()], { encoding: "utf8", timeout: 15_000 });
    if (result.error) throw result.error;
    assert.match(result.stderr, /Could not find service/, "Uninstall left a launchd job or its absence could not be established");
    if (directory) assert.ok(!exists(directory), "Uninstall left the application bundle in /Applications");
  }
  assert.deepEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), originalConfig,
    "Uninstall did not restore the original OpenCode configuration");
}

let fixtureWritten = false;
const errors = [];
try {
  checkKnownEnvironment();
  assert.ok(!exists(opencodeConfig), "The runner already has an OpenCode config where the test needs to write its fixture");
  mkdirSync(path.dirname(opencodeConfig), { recursive: true });
  writeFileSync(opencodeConfig, JSON.stringify(originalConfig), { flag: "wx" });
  fixtureWritten = true;
  console.log(`Installing ${platform} ${method}${tag ? ` from ${tag}` : " from this run's artifacts"}`);
  await install();
  if (method === "dmg") {
    await launchApp(desktop);
    await waitFor("the installed app to register its PAP aliases", () => exists(path.join(commands, "pap")));
    await stopApp();
  }
  checkAliases();
  if (windows) {
    if (desktop) await checkDesktopLogin();
    else assert.equal(registryValue(runKey, product), undefined, "The standalone CLI unexpectedly registered a Windows login entry");
  }
  if (live) {
    runLiveHarness();
  } else {
    console.log("NO REQUEST: profile verification, model requests and protected-session resume are skipped");
    pap(windows ? ["service", "start"] : ["service", "enable"]);
    await waitFor("the installed backend to start", () => status().backend);
    await restartInstalledBackend(pap, status, launchdPlist);
  }
  assertLoginBackend(status());
  checkDoctor();
} catch (error) {
  errors.push(error);
} finally {
  try {
    if (installed) await uninstall();
  } catch (error) {
    errors.push(error);
  } finally {
    if (localManifestsEnabled) run(winget, ["settings", "--disable", "LocalManifestFiles"]);
    if (fixtureWritten) rmSync(opencodeConfig, { force: true });
    env.PATH = originalPath;
    rmSync(scratch, { recursive: true, force: true });
  }
}
if (errors.length === 1) throw errors[0];
if (errors.length) throw new AggregateError(errors, "The install lifecycle and cleanup both failed");
console.log(`PASS ${platform}-${method} (${live ? "live request" : "no request"})`);
