import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, mkdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";

export async function installWithWinGet(winget, { file, version }, directory, scratch) {
  const installerName = path.basename(file);
  const bytes = statSync(file).size;
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(file)) hash.update(chunk);
  const server = createServer((request, response) => {
    if (request.url !== `/${installerName}` || !["GET", "HEAD"].includes(request.method)) {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, {
      "Content-Length": bytes,
      "Content-Type": "application/octet-stream",
    });
    if (request.method === "HEAD") response.end();
    else createReadStream(file).on("error", (error) => response.destroy(error)).pipe(response);
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  try {
    const config = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
    const { productName, bundle: { publisher, shortDescription } } = config;
    const compact = (value) => value.replace(/[^a-zA-Z0-9]/g, "");
    const manifest = path.join(scratch, "private-ai-proxy.yaml");
    // WinGet's singleton format keeps a one-architecture test manifest in one file.
    writeFileSync(manifest, `PackageIdentifier: ${compact(publisher)}.${compact(productName)}
PackageVersion: ${JSON.stringify(version)}
PackageLocale: en-US
Publisher: ${JSON.stringify(publisher)}
PackageName: ${JSON.stringify(productName)}
License: Apache-2.0
ShortDescription: ${JSON.stringify(shortDescription)}
InstallerType: nullsoft
Scope: user
Installers:
  - Architecture: ${process.arch}
    InstallerUrl: http://127.0.0.1:${server.address().port}/${installerName}
    InstallerSha256: ${hash.digest("hex").toUpperCase()}
    ProductCode: ${JSON.stringify(productName)}
ManifestType: singleton
ManifestVersion: 1.6.0
`);
    const execute = promisify(execFile);
    const abort = new AbortController();
    const evidence = path.join(process.env.RUNNER_TEMP, "pap-winget-diagnostics");
    const timeout = setTimeout(async () => {
      try {
        mkdirSync(evidence, { recursive: true });
        console.log("WinGet is still running after 90 seconds. Capturing evidence before terminating it.");
        await execute("pwsh.exe", ["-NoProfile", "-File",
          fileURLToPath(new URL("./winget-diagnostics.ps1", import.meta.url)), "-OutputDirectory", evidence],
        { timeout: 90_000, windowsHide: true });
      } catch (error) {
        console.error(`WinGet evidence collection failed: ${error.stderr || error.message}`);
      } finally {
        abort.abort();
      }
    }, 90_000);
    try {
      const { stdout } = await execute(winget, ["install", "--manifest", manifest, "--location", directory,
        "--scope", "user", "--architecture", process.arch, "--silent", "--disable-interactivity", "--verbose-logs"],
      { signal: abort.signal, windowsHide: true });
      assert.match(stdout, /Successfully installed/, "WinGet did not report that the same-run installer was installed");
    } catch (error) {
      const output = `${error.stdout || ""}\n${error.stderr || ""}`.split(/[\r\n]+/)
        .filter((line) => !/^\s*[-\\|/]?\s*$/.test(line)).join("\n");
      if (abort.signal.aborted) writeFileSync(path.join(evidence, "winget-output.txt"), output);
      throw new Error(`WinGet could not install the same-run artifact: ${output || error.message}`);
    } finally {
      clearTimeout(timeout);
    }
  } finally {
    server.closeAllConnections();
    await new Promise((resolve, reject) => server.close((error) => error ? reject(error) : resolve()));
  }
}
