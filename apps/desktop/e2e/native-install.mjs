import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { request } from "node:http";
import { once } from "node:events";
import { lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { finished } from "node:stream/promises";
import { isDeepStrictEqual } from "node:util";

import { assertLoginBackend, launchdJob, launchdLabel, processExists, restartInstalledBackend, serviceStdio, waitFor } from "./install-lifecycle.mjs";

const env = process.env;
const { PAP_E2E_INSTALL_METHOD: method, PAP_E2E_PLATFORM: platform, PAP_E2E_TAG: tag, PAP_E2E_FROM_TAG: fromTag, RUNNER_TEMP } = env;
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

function run(executable, args, { expectedExitCode = 0, ...options } = {}) {
  const result = spawnSync(executable, args, { encoding: "utf8", timeout: 120_000, ...options });
  if (result.error) throw new Error(`${executable} did not finish: ${result.error.message}`, { cause: result.error });
  assert.equal(result.status, expectedExitCode, `${executable} ${args.join(" ")} exited unexpectedly: ${result.stderr?.trim() || result.stdout?.trim() || result.signal}`);
  return result.stdout?.trim();
}

function exists(file) {
  return Boolean(lstatSync(file, { throwIfNoEntry: false }));
}

function prependPath(dir) {
  env.PATH = [dir, env.PATH].join(path.delimiter);
}

function userPath() {
  return (registryValue("HKCU\\Environment", "Path") ?? "")
    .split(";").map((entry) => entry.trim()).filter(Boolean);
}

function registryValue(key, name) {
  const result = spawnSync("reg.exe", ["query", key, "/v", name], { encoding: "utf8", timeout: 15_000 });
  if (result.error) throw result.error;
  if (result.status === 1 && /unable to find/i.test(result.stderr)) return undefined;
  assert.equal(result.status, 0, `Could not read the Windows ${name} registration: ${result.stderr}`);
  const match = result.stdout.match(/^[ \t]+.+?[ \t]+REG_(?:EXPAND_)?SZ[ \t]*(.*)$/m);
  assert.ok(match, `Could not parse the Windows ${name} registration`);
  return match[1].trim();
}

function assertPath(actual, expected, description) {
  const canonical = (file) => windows ? path.toNamespacedPath(realpathSync(file)).toLowerCase() : realpathSync(file);
  assert.equal(canonical(actual), canonical(expected), description);
}

function nsis(executable, argumentsText, expectedExitCode = 0, extraEnv = {}) {
  // NSIS /D and _?= take the remaining raw command line, including spaces.
  run("pwsh.exe", ["-NoProfile", "-Command", [
    "$ErrorActionPreference = 'Stop'",
    "$p = Start-Process -FilePath $env:PAP_NSIS_EXE -ArgumentList $env:PAP_NSIS_ARGS -PassThru",
    "if (!$p.WaitForExit(90000)) { throw 'NSIS did not finish within 90 seconds' }",
    "exit $p.ExitCode",
  ].join("; ")], { expectedExitCode, env: { ...env, ...extraEnv, PAP_NSIS_EXE: executable, PAP_NSIS_ARGS: argumentsText } });
}

function artifact(suffix, expectedTag = tag, packageDir = "pap-packages") {
  const packages = path.join(RUNNER_TEMP, packageDir);
  const prefix = suffix === "zip" ? "private-ai-proxy-cli" : "private-ai-proxy";
  const pattern = new RegExp(`^${prefix}-(\\d+\\.\\d+\\.\\d+(?:-beta\\.\\d+)?)-${platform}\\.${suffix}$`);
  const files = readdirSync(packages).filter((file) => pattern.test(file));
  assert.equal(files.length, 1, `Expected exactly one ${platform} ${suffix} installer`);
  if (expectedTag) assert.equal(files[0], `${prefix}-${expectedTag.slice("desktop-v".length)}-${platform}.${suffix}`);
  return { file: path.join(packages, files[0]), version: files[0].match(pattern)[1] };
}

function installWindowsScript(script, version, packageFile) {
  const channel = version.includes("-beta.") ? "beta" : "stable";
  const args = ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File", script,
    "-Channel", channel, "-Version", version, "-InstallDir", directory];
  if (packageFile) args.push("-VerifiedChecksums", path.join(path.dirname(packageFile), "SHA256SUMS"));
  run("pwsh.exe", args);
}

const candidateScript = path.resolve(import.meta.dirname, "../../../scripts/install-private-ai-proxy.ps1");

let version = tag?.replace(/^desktop-v/, "");
let directory;
let binary;
let commands;
let desktop;
let app;
let windowsPathBefore;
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
      if (tag) {
        const response = await fetch("https://redpill.ai/private-ai-proxy/install.ps1", { signal: AbortSignal.timeout(30_000) });
        assert.ok(response.ok, `Could not download the official Windows installer: HTTP ${response.status}`);
        const script = path.join(scratch, "install.ps1");
        writeFileSync(script, Buffer.from(await response.arrayBuffer()));
        installWindowsScript(script, version);
      } else {
        const archive = fromTag ? artifact("zip", fromTag, "pap-from") : artifact("zip");
        version = archive.version;
        installWindowsScript(candidateScript, version, archive.file);
      }
      break;
    }
    case "nsis": {
      const installer = fromTag ? artifact("exe", fromTag, "pap-from") : artifact("exe");
      version = installer.version;
      directory = path.join(scratch, product);
      commands = directory;
      binary = path.join(directory, commandName);
      desktop = path.join(directory, desktopName);
      nsis(installer.file, `/S /D=${directory}`);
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
  await replayDesktopLogin(entry);
}

async function replayDesktopLogin(entry) {
  const [, executable, argument] = entry.match(/^"([^"]+)" (\S+)$/);
  await launchApp(executable, [argument]);
  await waitFor("the backend started by the Windows login entry", () => status().backend);
  assert.equal(registryValue(runKey, product), entry, "Replaying the login command changed the Windows Open at Login entry");
}

function checkUserSetting() {
  const settings = JSON.parse(pap(["--json", "settings", "show"]));
  assert.equal(settings.settings.notifications.enabled, false, "The user preference notifications.enabled=false was lost");
}

async function stopBackendForUpdate({ instanceId, processId }) {
  // Use the installed app's update shutdown mode over its Windows management pipe.
  const { endpoint } = JSON.parse(pap(["--json", "doctor"]));
  assert.ok(typeof endpoint === "string" && endpoint.startsWith("\\\\.\\pipe\\"), "Doctor did not report a Windows management pipe");
  const body = JSON.stringify({ instanceId, mode: "updateRestart" });
  const response = await new Promise((resolve, reject) => {
    const rpc = request({
      socketPath: endpoint,
      path: "/api/rpc/shutdown",
      method: "POST",
      headers: { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(body) },
      signal: AbortSignal.timeout(45_000),
    }, resolve);
    rpc.once("error", reject);
    rpc.end(body);
  });
  await finished(response.resume(), { cleanup: true });
  assert.equal(response.statusCode, 200, "The installed backend refused to shut down for the update");
  await waitFor("the previous Windows backend to exit", () => !processExists(processId) && !status().backend);
}

async function upgradeNsis() {
  const installer = artifact("exe");
  const entry = registryValue(runKey, product);
  const expectedAgentConfig = JSON.parse(readFileSync(opencodeConfig, "utf8"));
  pap(["--yes", "settings", "set", "notifications.enabled", "false"]);
  checkUserSetting();
  const previous = status().backend;
  assert.ok(previous?.instanceId && previous.processId > 0, "Expected an installed backend before the upgrade");
  assertPath(previous.executable, path.join(directory, "private-ai-proxy-service.exe"), "Upgrade targeted a different backend");
  if (!tag) {
    // The new installer must refuse to replace files while the backend owns them.
    nsis(installer.file, "/S /UPDATE", 1);
    checkAliases();
    assert.equal(status().backend?.instanceId, previous.instanceId, "The installer stopped the running backend");
  }
  await stopBackendForUpdate(previous);
  await stopApp();
  if (!tag) await failUpdateBeforeInstall(installer, previous, expectedAgentConfig);
  console.log(`Upgrading ${fromTag} -> desktop-v${installer.version} with NSIS /UPDATE`);
  // /UPDATE selects Tauri's in-place installer path. Replay the captured
  // login registration to start the new app without rewriting the entry.
  nsis(installer.file, "/S /UPDATE");
  version = installer.version;
  checkAliases();
  assert.equal(registryValue(runKey, product), entry, "Upgrade changed the Windows Open at Login entry");
  assert.ok(isDeepStrictEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), expectedAgentConfig),
    "The installer changed the OpenCode configuration before relaunch");
  await replayDesktopLogin(entry);
  const current = status();
  assert.equal(current.backend.version, version, "The login entry did not start the upgraded backend");
  checkUserSetting();
  const agentConfig = JSON.parse(readFileSync(opencodeConfig, "utf8"));
  if (live) {
    const agents = JSON.parse(pap(["--json", "agents", "list"]));
    assert.ok(agents.some(({ id, connected }) => id === "opencode" && connected), "Upgrade lost the OpenCode connection");
    assert.ok(isDeepStrictEqual(agentConfig.provider?.user, expectedAgentConfig.provider?.user),
      "Upgrade changed the user's OpenCode provider");
    await waitFor("verified protection to resume after the upgrade", () => {
      const gateway = status().gateway;
      return gateway?.protection.phase === "protected" && gateway.status === "verified" && gateway.sessionActive === true;
    }, 90_000);
  } else {
    assert.ok(isDeepStrictEqual(agentConfig, expectedAgentConfig), "Upgrade changed the user's OpenCode config");
  }
}

// The in-app updater has stopped the backend and exited when its installer
// runs with /UPDATE /R. A PREINSTALL check that fails then must relaunch the
// installed app, which restarts the backend for the agents still pointed at
// the Local API. A pap.exe on PATH is one such check.
async function failUpdateBeforeInstall(installer, previous, expectedAgentConfig) {
  const shadow = path.join(scratch, "shadow-pap");
  mkdirSync(shadow, { recursive: true });
  writeFileSync(path.join(shadow, "pap.exe"), "");
  console.log("Failing NSIS /UPDATE /R in PREINSTALL with a pap.exe on PATH");
  nsis(installer.file, "/S /UPDATE /R", 1, { PATH: [shadow, env.PATH].join(path.delimiter) });
  const relaunched = await waitFor("the relaunched app to restart the backend after the failed update", () => status().backend, 90_000);
  assert.equal(relaunched.version, previous.version, "The failed update changed the installed backend");
  assert.notEqual(relaunched.instanceId, previous.instanceId, "The backend stopped for the update did not restart");
  assert.ok(isDeepStrictEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), expectedAgentConfig),
    "The failed update changed the OpenCode configuration");
  // The installer started this app instance, not the test.
  run("taskkill.exe", ["/IM", desktopName, "/F"]);
  await stopBackendForUpdate(relaunched);
}

async function checkNsisInstallerResume() {
  const installer = artifact("exe");
  const installArgs = `/S /D=${directory}`;
  const marker = path.join(scratch, "pap-resume");
  const handoff = { PAP_INSTALLER_RESUME_MARKER: marker };
  const entry = registryValue(runKey, product);
  const agentConfig = JSON.parse(readFileSync(opencodeConfig, "utf8"));
  await stopApp();

  // Both sides of the maintenance-page handoff need the candidate hooks.
  for (const uninstallFirst of [false, true]) {
    console.log(`Checking NSIS resume ${uninstallFirst ? "after the maintenance-page uninstall" : "after an in-place silent install"}`);
    const previous = status();
    assert.ok(previous.backend?.instanceId, "Expected a running backend before the NSIS upgrade");
    if (uninstallFirst) {
      const uninstaller = path.join(directory, "uninstall.exe");
      nsis(uninstaller, `/S _?=${directory}`, 0, handoff);
      assert.ok(exists(marker), "The upgrade uninstaller did not record the running backend");
    }
    nsis(installer.file, installArgs, 0, uninstallFirst ? handoff : {});
    assert.ok(!exists(marker), "The installer left the maintenance-page resume marker");
    const current = status().backend;
    assert.equal(current?.version, installer.version, "The installer did not start the candidate backend");
    assert.notEqual(current.instanceId, previous.backend.instanceId, "The old backend survived installation");
    assertPath(current.executable, path.join(directory, "private-ai-proxy-service.exe"), "The installer started a different backend");
    checkAliases();
    assert.equal(registryValue(runKey, product), entry, "The upgrade changed the Open at Login entry");
    if (live) {
      await waitFor("the installer to resume the same verified protection session", () => {
        const gateway = status().gateway;
        return gateway?.protection.phase === "protected" && gateway.status === "verified"
          && gateway.sessionActive === true && gateway.sessionId === previous.gateway.sessionId;
      }, 90_000);
    }
    assert.deepEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), agentConfig, "The upgrade changed the OpenCode config");
  }

  console.log("Checking that an idle NSIS install stays idle");
  await stopBackendForUpdate(status().backend);
  nsis(installer.file, installArgs);
  assert.equal(status().status, "not_running", "The installer started a previously stopped backend");
  assert.deepEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), agentConfig, "The idle upgrade changed the OpenCode config");
  pap(["service", "start"]);
}

async function upgradeScript() {
  const archive = artifact("zip");
  const previous = status();
  assert.ok(previous.backend?.processId > 0, "Expected the old Windows script backend to be running");
  assertPath(previous.backend.executable, path.join(directory, "private-ai-proxy-service.exe"), "The old script backend belongs to another installation");
  const agentConfig = JSON.parse(readFileSync(opencodeConfig, "utf8"));
  pap(["--yes", "settings", "set", "notifications.enabled", "false"]);
  console.log(`Upgrading ${fromTag} -> desktop-v${archive.version} with the candidate Windows script`);
  installWindowsScript(candidateScript, archive.version, archive.file);
  version = archive.version;
  checkAliases();
  const current = status();
  assert.equal(current.backend?.version, version, "The script did not restart the backend with the candidate binaries");
  assert.notEqual(current.backend.instanceId, previous.backend.instanceId, "The old backend survived the upgrade");
  checkUserSetting();
  if (live) {
    await waitFor("verified protection to resume after the script upgrade", () => {
      const gateway = status().gateway;
      return gateway?.protection.phase === "protected" && gateway.status === "verified" && gateway.sessionActive === true;
    }, 90_000);
  }
  assert.deepEqual(JSON.parse(readFileSync(opencodeConfig, "utf8")), agentConfig, "The installer changed the OpenCode configuration");
  console.log(`Installer restarted the backend from PID ${previous.backend.processId} to ${current.backend.processId}`);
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
  if (method === "nsis") {
    const uninstaller = path.join(directory, "uninstall.exe");
    nsis(uninstaller, `/S _?=${directory}`);
  } else {
    pap(["--yes", "service", "disable", "--for-uninstall"]);
    pap(["--yes", "service", "stop"]);
    pap(["--yes", "stop", "--offline", "--for-uninstall"]);
    if (method === "homebrew") {
      run("brew", ["uninstall", "--formula", formula]);
    } else {
      pap(["--yes", "cli", "uninstall"]);
      // Windows may briefly retain a handle after the stopped process exits.
      rmSync(directory, { recursive: true, maxRetries: 10, retryDelay: 250 });
    }
  }
  assert.ok(!backendPid || !processExists(backendPid), "The installed backend process survived uninstall");
  for (const name of windows ? [commandName, "pap.cmd", "aci.cmd", "private-ai-proxy-service.exe", "private-ai-proxy-helper.exe", desktopName]
    : [commandName, "pap", "aci"]) {
    assert.ok(!exists(path.join(commands, name)), `Uninstall left the ${name} command or executable`);
  }
  if (windows) {
    assert.deepEqual(userPath(), windowsPathBefore, "Uninstall did not restore the user's PATH");
    assert.equal(registryValue(runKey, product), undefined, "Uninstall left the Windows Open at Login entry");
  } else {
    assert.ok(!exists(launchdPlist), "Uninstall left the launchd property list");
    assert.equal(launchdJob(), null, "Uninstall left the launchd job loaded");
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
  const initialTag = fromTag || tag;
  console.log(`Installing ${platform} ${method}${initialTag ? ` from ${initialTag}` : " from this run's artifacts"}`);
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
  if (fromTag) {
    if (method === "script") await upgradeScript();
    else await upgradeNsis();
  }
  if (method === "nsis" && !tag) await checkNsisInstallerResume();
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
    env.PATH = originalPath;
    try {
      if (fixtureWritten) rmSync(opencodeConfig, { force: true });
    } catch (error) {
      errors.push(error);
    }
    try {
      // Windows can briefly hold the just-exited NSIS uninstaller open.
      rmSync(scratch, { recursive: true, force: true, maxRetries: 10, retryDelay: 250 });
    } catch (error) {
      errors.push(error);
    }
  }
}
if (errors.length === 1) throw errors[0];
if (errors.length) throw new AggregateError(errors, "The install lifecycle and cleanup both failed");
console.log(`PASS ${platform}-${method} (${live ? "live request" : "no request"})`);
