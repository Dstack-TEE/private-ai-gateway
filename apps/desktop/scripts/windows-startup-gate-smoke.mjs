#!/usr/bin/env node
import assert from "node:assert/strict";
import { execFile, execFileSync, spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { stringify } from "smol-toml";

import { stagePortable } from "./package-cli.mjs";

assert.equal(process.platform, "win32");
const [makeNsis] = process.argv.slice(2);
assert.ok(makeNsis && path.isAbsolute(makeNsis), "Supply the absolute makensis.exe path");
await access(makeNsis);

const execute = promisify(execFile);
const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const targetTriple = execFileSync("rustc", ["-vV"], { encoding: "utf8", timeout: 10_000 }).match(/^host: (.+)$/m)?.[1];
assert.ok(targetTriple?.includes("windows"), "Expected a Windows Rust host target");
const { identifier } = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.conf.json"), "utf8"));
assert.match(identifier, /^[A-Za-z0-9.-]+$/);

const scratch = await mkdtemp(path.join(os.tmpdir(), "pap-windows-gate-"));
const portable = path.join(scratch, "bin");
const appData = path.join(scratch, "appdata");
const profile = path.join(scratch, "profile");
const acquired = path.join(scratch, "acquired");
const release = path.join(scratch, "release");
const fixture = path.join(scratch, "gate-fixture.exe");
const pap = path.join(portable, "private-ai-proxy.exe");
const env = {
  ...process.env,
  APPDATA: appData,
  USERPROFILE: profile,
  HOME: profile,
  PRIVATE_AI_PROXY_HOME: "",
  PAP_GATE_ACQUIRED: acquired,
  PAP_GATE_RELEASE: release,
  ACI_API_KEY: "",
  OPENAI_API_KEY: "",
  ANTHROPIC_API_KEY: "",
};
let gate;
let gateSpawned = false;
let backendAttempted = false;

const waitFor = async (check, timeout, message) => {
  const deadline = Date.now() + timeout;
  while (!(await check()) && Date.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 50));
  assert.ok(await check(), message);
};

const waitForExit = async (child, timeout) => {
  if (child.exitCode !== null || child.signalCode !== null) return;
  await once(child, "exit", { signal: AbortSignal.timeout(timeout) });
};

const expectGateFailure = async (arguments_, timeout) => {
  let failure;
  try {
    await execute(pap, ["--json", ...arguments_], { env, timeout, windowsHide: true });
  } catch (error) {
    failure = error;
  }
  assert.ok(failure && !failure.killed, `${arguments_.join(" ")} did not fail cleanly`);
  assert.match(`${failure.stdout ?? ""}\n${failure.stderr ?? ""}`, /Background service startup or an update is already in progress/);
};

const reservePort = async () => {
  const server = net.createServer();
  await new Promise((resolve, reject) => server.once("error", reject).listen(0, "127.0.0.1", resolve));
  const port = server.address().port;
  await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  return port;
};

// Matches the unique scratch name because TEMP may be an 8.3 short path.
const killPortableProcesses = () => execute("powershell.exe", [
  "-NoProfile",
  "-NonInteractive",
  "-Command",
  "Get-CimInstance Win32_Process | Where-Object { $_.ExecutablePath -like ('*\\' + $env:PAP_SMOKE_SCRATCH + '\\bin\\*') } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }",
], { env: { ...process.env, PAP_SMOKE_SCRATCH: path.basename(scratch) }, timeout: 30_000, windowsHide: true });

try {
  await stagePortable({
    sourceDir: path.join(appRoot, "src-tauri/binaries"),
    targetTriple,
    platform: "windows",
    destination: portable,
  });
  const nsisEnv = Object.fromEntries(Object.entries(env).filter(
    ([key]) => !["NSISDIR", "NSISCONFDIR"].includes(key.toUpperCase()),
  ));
  const productKey = `Software\\${path.basename(scratch)}`;
  const buildFixture = (output, defines = []) => execute(makeNsis, [
    `-DBUNDLEID=${identifier}`,
    `-DHOOKS_DIR=${path.join(appRoot, "src-tauri/installer")}`,
    `-DMANUPRODUCTKEY=${productKey}`,
    `-DOUTPUT=${output}`,
    ...defines,
    path.join(appRoot, "src-tauri/installer/windows-startup-gate-fixture.nsi"),
  ], { env: nsisEnv, timeout: 20_000, windowsHide: true });
  await buildFixture(fixture);

  // Installation must complete for a missing, failing, or hung CLI.
  const failedInstall = path.join(scratch, "failed-install");
  const childPidFile = path.join(scratch, "registration-child-pid");
  await mkdir(failedInstall);
  const launchRegistration = (pidFile = "", timeout = 10_000) => execute(fixture, ["/S"], {
    env: { ...env, PAP_TEST_CLI_DIR: failedInstall, PAP_TEST_CLI_PID: pidFile }, timeout, windowsHide: true,
  });
  const cliStub = path.join(failedInstall, "private-ai-proxy.exe");
  const stopCalls = path.join(scratch, "stop-calls");
  const registryKey = `HKCU\\${productKey}`;
  const registryOptions = { timeout: 10_000, windowsHide: true };
  await execute("reg.exe", ["add", registryKey, "/ve", "/d", failedInstall, "/f"], registryOptions);
  try {
    await launchRegistration();
    await buildFixture(cliStub, ["-DPAP_CLI_STUB"]);
    await launchRegistration();
    try {
      await launchRegistration(childPidFile, 40_000);
      const child = Number(await readFile(childPidFile, "utf8"));
      assert.ok(Number.isInteger(child) && child > 0);
      assert.throws(() => process.kill(child, 0), { code: "ESRCH" });
    } finally {
      const child = Number(await readFile(childPidFile, "utf8").catch(() => ""));
      if (child > 0) {
        try { process.kill(child); } catch (error) { if (error.code !== "ESRCH") throw error; }
      }
    }

    // An older CLI can refuse both the resume command and the fallback stop.
    const originalCli = await readFile(cliStub);
    await assert.rejects(execute(fixture, ["/S"], {
      env: { ...env, PAP_TEST_UPGRADE_DIR: failedInstall, PAP_TEST_STOP_CALLS: stopCalls },
      timeout: 10_000, windowsHide: true,
    }), { code: 1 });
    const [prepare, stop] = (await readFile(stopCalls, "utf8")).trimEnd().split(/\r?\n/);
    assert.match(prepare, /^service installer-restart --resume-marker /);
    assert.equal(stop, "--yes service stop");
    assert.deepEqual(await readFile(cliStub), originalCli, "The installer replaced files after service stop failed");
  } finally {
    await execute("reg.exe", ["delete", registryKey, "/f"], registryOptions);
  }

  gate = spawn(fixture, ["/S"], { env, stdio: "ignore", windowsHide: true });
  await once(gate, "spawn");
  gateSpawned = true;
  await waitFor(() => access(acquired).then(() => true, () => false), 10_000, "NSIS did not acquire startup.lock");
  // `app open` starts a backend too if the gate fails to hold.
  backendAttempted = true;
  await expectGateFailure(["app", "open"], 5_000);
  await expectGateFailure(["service", "start"], 20_000);

  await writeFile(release, "release");
  await waitForExit(gate, 10_000);
  assert.equal(gate.exitCode, 0);

  const settings = path.join(profile, ".config", "private-ai-proxy");
  await mkdir(settings, { recursive: true });
  await writeFile(path.join(settings, "config.toml"), stringify({ "local-api": { port: await reservePort() } }));
  const started = JSON.parse((await execute(pap, ["--json", "service", "start"], { env, timeout: 20_000, windowsHide: true })).stdout);
  assert.ok(Number.isInteger(started.processId) && started.processId > 0);
} finally {
  let cleanupError;
  await writeFile(release, "release").catch((error) => { cleanupError = error; });
  if (gateSpawned && gate.exitCode === null && gate.signalCode === null) {
    gate.kill();
    await waitForExit(gate, 2_000).catch((error) => { cleanupError ??= error; });
  }
  if (backendAttempted) {
    await execute(pap, ["--json", "--yes", "service", "stop"], {
      env, timeout: 10_000, windowsHide: true,
    }).catch((error) => {
      const output = `${error.stdout ?? ""}\n${error.stderr ?? ""}`.trim();
      cleanupError ??= new Error(`Could not stop the test-owned backend${output ? `: ${output}` : ""}`);
    });
  }
  if (cleanupError) {
    // Keep the state for diagnosis but never a process running from it.
    await killPortableProcesses().catch((error) => console.error(`Could not kill test-owned processes: ${error.message}`));
    console.error(`Preserving failed startup-gate state at ${scratch}`);
    throw cleanupError;
  }
  await rm(scratch, { recursive: true, force: true });
}
