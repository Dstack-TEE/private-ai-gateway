import assert from "node:assert/strict";
import { execFile, execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, existsSync } from "node:fs";
import { mkdtemp, rm, stat } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { promisify } from "node:util";

import { aliases, binaries } from "../scripts/distribution.mjs";
import { appVersion } from "../scripts/release-channel.mjs";
import { wingetAssets, writeWingetManifests } from "../scripts/winget-manifests.mjs";
import { processExists, serviceStdio, waitFor } from "./install-lifecycle.mjs";

const { GITHUB_REPOSITORY, GITHUB_SHA, LOCALAPPDATA, PAP_E2E_PLATFORM, RUNNER_TEMP } = process.env;
assert.equal(PAP_E2E_PLATFORM, `windows-${process.arch}`);
const version = appVersion();
const execute = promisify(execFile);
const run = async (file, args) => (await execute(file, args, { timeout: 90_000, windowsHide: true })).stdout.trim();
const winGet = async (command, directory, ...args) => {
  const output = await run("winget.exe", [command, "--manifest", directory, "--silent", "--disable-interactivity",
    "--accept-source-agreements", ...args]);
  console.log(output.split(/[\r\n]+/).filter((line) => !/^\s*[-\\|/]?\s*$/.test(line)).join("\n"));
};

const assets = new Map();
for (const asset of wingetAssets(version).filter(({ arch }) => arch === process.arch)) {
  const file = path.join(RUNNER_TEMP, "pap-packages", asset.name);
  const { size } = await stat(file);
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  assets.set(`/${asset.name}`, { ...asset, file, size, sha256: hash.digest("hex") });
}

const scratch = await mkdtemp(path.join(RUNNER_TEMP, "pap-winget-"));
const server = createServer((request, response) => {
  const asset = assets.get(request.url);
  if (!asset || !["GET", "HEAD"].includes(request.method)) {
    response.writeHead(404).end();
    return;
  }
  response.writeHead(200, { "Content-Length": asset.size, "Content-Type": "application/octet-stream" });
  if (request.method === "HEAD") response.end();
  else createReadStream(asset.file).on("error", (error) => response.destroy(error)).pipe(response);
});

const originalPath = process.env.PATH;
let backendPid;

async function checkCli() {
  const userPath = await run("pwsh.exe", ["-NoProfile", "-Command", "[Environment]::GetEnvironmentVariable('Path', 'User')"]);
  process.env.PATH = `${originalPath};${userPath}`;
  const cli = (await run("where.exe", [`${binaries[0]}.exe`])).split(/\r?\n/)[0];
  const directory = path.dirname(cli);
  const packages = path.join(LOCALAPPDATA, "Microsoft", "WinGet", "Packages");
  assert.equal(path.dirname(path.dirname(directory)).toLowerCase(), packages.toLowerCase(), "CLI did not resolve to the WinGet package");

  for (const file of [...binaries.map((name) => `${name}.exe`), ...aliases.map((name) => `${name}.cmd`)]) {
    assert.ok(existsSync(path.join(directory, file)), `Missing ZIP file ${file}`);
  }
  for (const name of [binaries[0], ...aliases]) {
    const command = (await run("where.exe", [name])).split(/\r?\n/)[0];
    assert.equal(path.dirname(command).toLowerCase(), directory.toLowerCase(), `${name} resolved outside the package`);
    assert.equal(await run("cmd.exe", ["/d", "/c", name, "--version"]), `private-ai-proxy ${version}`);
  }

  try {
    execFileSync(cli, ["service", "start"], { timeout: 30_000, windowsHide: true, stdio: serviceStdio(["service", "start"]) });
    const { backend } = JSON.parse(await run(cli, ["--json", "service", "status"]));
    backendPid = backend?.processId;
    assert.ok(backendPid > 0, "The installed backend did not start");
    const doctor = JSON.parse(await run(cli, ["--json", "doctor"]));
    assert.ok(doctor.backendRunning && doctor.cli.installed && doctor.cli.onPath, "Doctor did not recognize the WinGet CLI and backend");
    console.log(`CLI ${version} and its installed backend passed Doctor`);
  } finally {
    await run(cli, ["--yes", "service", "stop"]);
  }
  return path.dirname(directory);
}

try {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const manifests = await writeWingetManifests(scratch, {
    version, repository: GITHUB_REPOSITORY, revision: GITHUB_SHA,
  }, [...assets.values()].map((asset) => ({ ...asset, url: `http://127.0.0.1:${server.address().port}/${asset.name}` })));

  for (const manifest of manifests) {
    await winGet("install", manifest.directory, "--scope", "user", "--accept-package-agreements");
    let installedDirectory;
    try {
      if (manifest.cli) {
        installedDirectory = await checkCli();
      } else {
        installedDirectory = path.join(LOCALAPPDATA, manifest.productName);
        assert.ok(existsSync(path.join(installedDirectory, "private-ai-proxy-desktop.exe")), "Desktop executable is missing");
      }
    } finally {
      process.env.PATH = originalPath;
      await winGet("uninstall", manifest.directory);
    }
    await waitFor(`${manifest.id} to remove its installation`, () => !existsSync(installedDirectory), 30_000);
    if (manifest.cli) assert.ok(!processExists(backendPid), "CLI uninstall left the backend running");
    console.log(`PASS ${manifest.id} ${version} install and uninstall`);
  }
} finally {
  server.closeAllConnections();
  if (server.listening) await new Promise((resolve) => server.close(resolve));
  await rm(scratch, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
}
