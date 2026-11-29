import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { setTimeout as sleep } from "node:timers/promises";

export const launchdLabel = "org.dstack.private-ai-proxy.backend";
const launchdDomain = () => `gui/${process.getuid()}`;
const launchdTarget = () => `${launchdDomain()}/${launchdLabel}`;

export function launchdJob() {
  const result = spawnSync("launchctl", ["print", launchdTarget()], { encoding: "utf8", timeout: 15_000 });
  if (result.error) throw result.error;
  if (result.status === 113 || result.stderr.includes("Could not find service")) return null;
  assert.equal(result.status, 0, `Could not inspect the PAP launchd job: ${result.stderr}`);
  return result.stdout;
}

export function processExists(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if (error.code === "ESRCH") return false;
    throw error;
  }
}

// Windows backends can inherit the CLI's pipe handles and keep them open
// after the CLI exits. Stream these two commands directly to the CI log.
export function serviceStdio([command, action]) {
  if (process.platform === "win32" && command === "service" && ["start", "restart"].includes(action)) {
    return ["ignore", "inherit", "inherit"];
  }
}

export async function waitFor(description, check, timeout = 60_000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await check();
    if (value) return value;
    assert.ok(Date.now() < deadline, `timed out waiting for ${description}`);
    await sleep(1_000);
  }
}

export function assertLoginBackend(status) {
  assert.ok(status.backend?.processId > 0, "PAP status did not report a running backend process");
  // Older published CLIs only report the backend. Inspect their native login
  // mechanism directly, just as for current builds.
  const login = status.loginService;
  const previous = process.env.PAP_E2E_FROM_TAG === `desktop-v${status.backend.version}`;
  assert.ok(login || previous || process.env.PAP_E2E_TAG, "PAP status did not report login supervision for a current build");
  if (process.platform === "darwin") {
    if (login) assert.ok(login.enabled && login.active, `PAP did not report active launchd supervision: ${login.detail}`);
    const job = launchdJob();
    assert.ok(job, "PAP did not register its LaunchAgent in the GUI login domain");
    assert.match(job, new RegExp(`^\\s*pid = ${status.backend.processId}\\s*$`, "m"),
      "The installed backend is not the process running under launchd");
  } else if (login) {
    assert.equal(login.reason, "unsupported", "Windows should report the absence of CLI backend login supervision");
  }
}

export async function restartInstalledBackend(pap, status, plist, ready = () => true) {
  const previous = status();
  assertLoginBackend(previous);
  if (process.platform === "darwin") {
    // This replays the same unload and RunAtLoad sequence as a new login.
    execFileSync("launchctl", ["bootout", launchdTarget()], { encoding: "utf8" });
    await waitFor("launchd to unload and stop the previous backend", () => !launchdJob() && !processExists(previous.backend.processId));
    execFileSync("launchctl", ["bootstrap", launchdDomain(), plist], { encoding: "utf8" });
  } else {
    // Windows CLI starts on demand. Its restart command preserves protection.
    pap(["service", "restart"]);
  }
  const resumed = await waitFor("a replacement backend with the expected state", () => {
    const current = status();
    return current.backend && current.backend.instanceId !== previous.backend.instanceId && ready(current) && current;
  }, 90_000);
  assert.notEqual(resumed.backend.processId, previous.backend.processId, "The previous backend process survived the restart");
  assertLoginBackend(resumed);
}
