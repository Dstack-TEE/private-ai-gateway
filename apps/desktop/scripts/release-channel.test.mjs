import assert from "node:assert/strict";
import { test } from "node:test";
import { execFileSync } from "node:child_process";
import { readFile } from "node:fs/promises";
import {
  appVersion,
  publishedRelease,
  releaseChannel,
  shouldAdvance,
  versionRelease,
} from "./release-channel.mjs";
import { runtimeBuildVersion } from "./distribution.mjs";

test("channels require canonical matching versions and release metadata", () => {
  assert.equal(releaseChannel("0.2.0-beta.1").tag, "desktop-v0.2.0-beta.1");
  assert.equal(releaseChannel("0.2.0", "stable").tag, "desktop-v0.2.0");
  for (const version of ["0.2.0", "v0.2.0-beta.1", "0.2.0-beta.0", "0.2.0-beta.01", "0.2.0-rc.1", "0.2.0-beta.1+build", "01.2.0-beta.1"]) assert.throws(() => releaseChannel(version));
  assert.throws(() => releaseChannel("0.2.0-beta.1", "stable"));
  assert.throws(() => releaseChannel("0.2.0", "unknown"));
  assert.throws(() => publishedRelease("desktop-v0.2.0-beta.1", false));
  assert.throws(() => publishedRelease("desktop-v0.2.0", true));
  assert.equal(publishedRelease("desktop-v0.2.0-beta.1", true).channel, "beta");
  assert.equal(versionRelease("0.2.0").channel, "stable");
  assert.equal(versionRelease("0.2.0-beta.3").channel, "beta");
  assert.throws(() => versionRelease("0.2.0-rc.1"));
});

test("runtime build identity distinguishes App Store builds without changing the marketing version", () => {
  assert.equal(runtimeBuildVersion({ APPLE_APP_STORE_BUILD_NUMBER: "11" }), `${appVersion()}+11`);
  assert.equal(runtimeBuildVersion({}), undefined);
});

test("release-please bumps every manifest that carries the app version", async () => {
  const appRoot = new URL("..", import.meta.url);
  const read = async (file) => JSON.parse(await readFile(new URL(file, appRoot), "utf8"));
  const config = (await read("release-please-config.json")).packages["apps/desktop"];
  const version = (await read(".release-please-manifest.json"))["apps/desktop"];
  const files = config["extra-files"].map((file) => `${file.path} ${file.jsonpath}`);
  // Cargo checks Cargo.lock itself: every build runs with --locked.
  const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--no-deps", "--format-version", "1"], { cwd: appRoot, encoding: "utf8" }));
  assert.equal(appVersion(), version);
  assert.equal((await read("package.json")).version, version);
  // Every crate inherits the one workspace version.
  assert.ok(files.includes("Cargo.toml $.workspace.package.version"));
  for (const crate of metadata.packages) {
    assert.equal(crate.version, version, crate.name);
    assert.match(await readFile(crate.manifest_path, "utf8"), /^version\.workspace = true$/m, crate.name);
    assert.ok(files.includes(`Cargo.lock $.package[?(@.name.value == '${crate.name}')].version`), crate.name);
  }
});

test("shared feed rules", async () => {
  const fixtures = new URL("../tests/fixtures/release-feed-rules.json", import.meta.url);
  const cases = JSON.parse(await readFile(fixtures, "utf8"));
  for (const { version, channel, current, expected } of cases) {
    const description = `${channel} feed: ${current} -> ${version}`;
    if (expected === "reject") {
      assert.throws(() => shouldAdvance(version, current, channel), description);
    } else {
      assert.equal(shouldAdvance(version, current, channel) ? "advance" : "hold", expected, description);
    }
  }
});

test("publishing validates the current feed version and can bootstrap a feed", () => {
  assert.equal(shouldAdvance("0.2.0-beta.1", undefined, "beta"), true);
  assert.throws(() => shouldAdvance("0.2.0", "0.2.0-beta.1", "stable"));
  assert.throws(() => shouldAdvance("0.2.0-beta.1", undefined, "stable"));
});
