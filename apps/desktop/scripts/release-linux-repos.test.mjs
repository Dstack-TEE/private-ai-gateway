import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const publisher = fileURLToPath(new URL("./publish-linux-repos.mjs", import.meta.url));
const invalidPart = "An error occurred (InvalidPart) when calling the CompleteMultipartUpload operation";
const accessDenied = "An error occurred (AccessDenied) when calling the PutObject operation";

async function publish(t, failures) {
  const root = await mkdtemp(path.join(tmpdir(), "pap-linux-repos-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const repo = path.join(root, "repo");
  await mkdir(repo);
  const commandsPath = path.join(root, "commands");
  await writeFile(path.join(root, "aws"), `#!/usr/bin/env node
const fs = require("node:fs");
const [service, verb, ...args] = process.argv.slice(4);
const commands = ${JSON.stringify(commandsPath)};
const stage = args[args.indexOf("--include") + 1];
const previous = fs.existsSync(commands) ? fs.readFileSync(commands, "utf8").trim().split("\\n") : [];
const entry = verb === "sync" ? "sync " + stage : verb;
fs.appendFileSync(commands, entry + "\\n");
if (service === "s3api") console.log("{}");
if (entry === "sync apt/pool/*") {
  const attempt = previous.filter((command) => command === entry).length;
  const error = ${JSON.stringify(failures)}[attempt];
  if (error) {
    console.error(error);
    process.exitCode = 1;
  }
}
`, { mode: 0o755 });
  const result = spawnSync(process.execPath, [publisher, repo], {
    encoding: "utf8",
    env: {
      ...process.env,
      PATH: `${root}${path.delimiter}${process.env.PATH}`,
      PKG_REPO_R2_ENDPOINT: "https://r2.example.invalid",
      PKG_REPO_R2_BUCKET: "fixture",
    },
    timeout: 15_000,
  });
  assert.ifError(result.error);
  return { ...result, commands: (await readFile(commandsPath, "utf8")).trim().split("\n") };
}

test("retries the package sync before uploading any metadata", { skip: process.platform === "win32" }, async (t) => {
  const { commands, status, stderr } = await publish(t, [invalidPart]);
  assert.equal(status, 0, stderr);
  assert.deepEqual(commands, ["list-objects-v2", "sync apt/pool/*", "sync apt/pool/*",
    "sync */by-hash/*", "cp", "cp", "cp", "cp"]);
});

test("stops after three failed package sync attempts", { skip: process.platform === "win32" }, async (t) => {
  const { commands, status, stderr } = await publish(t, Array(3).fill(invalidPart));
  assert.equal(status, 1);
  assert.match(stderr, /InvalidPart/);
  assert.deepEqual(commands, ["list-objects-v2", ...Array(3).fill("sync apt/pool/*")]);
});

test("does not retry an unrelated AWS failure", { skip: process.platform === "win32" }, async (t) => {
  const { commands, status, stderr } = await publish(t, [accessDenied]);
  assert.equal(status, 1);
  assert.match(stderr, /AccessDenied/);
  assert.deepEqual(commands, ["list-objects-v2", "sync apt/pool/*"]);
});
