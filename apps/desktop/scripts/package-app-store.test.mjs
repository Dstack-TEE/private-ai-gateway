import assert from "node:assert/strict";
import test from "node:test";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { load } from "js-yaml";
import { appStoreEntitlements, appStoreRuntimeEntitlements, embedProvisioningProfile, readProvisioningProfile, stageStoreProject, validateAppStoreManifest } from "./package-app-store.mjs";
import { MAC_APP_STORE_SIDECARS } from "./distribution.mjs";

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

test("Store staging resolves the host and includes tray, application and agent icons", async () => {
  const scratch = await mkdtemp(path.join(os.tmpdir(), "pap-store-"));
  try {
    const manifest = { dependencies: { "pap-host": { path: "ext/pap-host" } } };
    const project = await stageStoreProject(scratch, manifest);
    const config = JSON.parse(await readFile(path.join(project, "nsh.json"), "utf8"));
    const host = config.dependencies["pap-host"];
    assert.equal(path.resolve(project, host.path), path.join(appRoot, "ext/pap-host"));
    assert.deepEqual(host.features, ["mac-app-store"]);
    for (const item of [
      "assets/tray/protected.svg",
      "assets/tray/unprotected.svg",
      "src-tauri/icons/icon.png",
      "node_modules/@lobehub/icons-static-svg/icons/claudecode-color.svg",
    ]) {
      assert.deepEqual(await readFile(path.join(project, item)), await readFile(path.join(appRoot, item)));
    }
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
});

test("reads a real plist Date without attempting to JSON-encode certificate Data", { skip: process.platform === "win32" }, async () => {
  const directory = await mkdtemp(path.join(os.tmpdir(), "pap-profile-test-"));
  try {
    const file = path.join(directory, "profile.plist");
    await writeFile(file, `<?xml version="1.0"?><plist version="1.0"><dict>
      <key>ExpirationDate</key><date>2099-01-01T00:00:00Z</date>
      <key>DeveloperCertificates</key><array><data>AQID</data></array>
      <key>TeamIdentifier</key><array><string>TEAM123</string></array>
      <key>Entitlements</key><dict><key>get-task-allow</key><false/></dict>
    </dict></plist>`);
    assert.deepEqual(readProvisioningProfile(file), {
      ExpirationDate: "2099-01-01T00:00:00Z",
      TeamIdentifier: ["TEAM123"],
      Entitlements: { "get-task-allow": false },
    });
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("embeds a provisioning profile readable by non-root users", { skip: process.platform === "win32" }, async () => {
  const directory = await mkdtemp(path.join(os.tmpdir(), "pap-embedded-profile-test-"));
  try {
    const profile = path.join(directory, "source.provisionprofile");
    const app = path.join(directory, "Private AI Proxy.app");
    await mkdir(path.join(app, "Contents"), { recursive: true });
    await writeFile(profile, "fixture", { mode: 0o600 });
    await embedProvisioningProfile(profile, app);
    assert.equal((await stat(path.join(app, "Contents/embedded.provisionprofile"))).mode & 0o777, 0o644);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

const profile = {
  ExpirationDate: "2099-01-01T00:00:00Z",
  TeamIdentifier: ["TEAM123"],
  Entitlements: {
    "com.apple.application-identifier": "TEAM123.org.dstack.private-ai-proxy",
    "com.apple.developer.team-identifier": "TEAM123",
    "get-task-allow": false,
  },
};

test("derives separate main and child App Sandbox entitlements", () => {
  const runtime = appStoreRuntimeEntitlements();
  const result = appStoreEntitlements(profile, "org.dstack.private-ai-proxy");
  assert.deepEqual(result.main, {
    ...runtime.main,
    "com.apple.application-identifier": "TEAM123.org.dstack.private-ai-proxy",
    "com.apple.developer.team-identifier": "TEAM123",
  });
  assert.deepEqual(result.child, runtime.child);
});

test("rejects profiles for another application or development", () => {
  assert.throws(() => appStoreEntitlements(profile, "org.example.other"), /does not allow/);
  assert.throws(() => appStoreEntitlements({ ...profile, Entitlements: { ...profile.Entitlements, "get-task-allow": true } }, "org.dstack.private-ai-proxy"), /development/);
  assert.throws(() => appStoreEntitlements({ ...profile, Entitlements: { ...profile.Entitlements, "com.apple.security.get-task-allow": true } }, "org.dstack.private-ai-proxy"), /development/);
  assert.throws(() => appStoreEntitlements({ ...profile, ProvisionedDevices: ["device"] }, "org.dstack.private-ai-proxy"), /Mac App Store Connect/);
  assert.throws(() => appStoreEntitlements({ ...profile, ProvisionsAllDevices: true }, "org.dstack.private-ai-proxy"), /Mac App Store Connect/);
});

test("App Store configuration embeds the required runtime executables", async () => {
  const config = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.appstore.conf.json"), "utf8"));
  assert.deepEqual(
    config.bundle.externalBin,
    MAC_APP_STORE_SIDECARS.map((name) => `binaries/${name}`),
  );
});

const manifest = {
  CFBundleIdentifier: "org.dstack.private-ai-proxy",
  CFBundleExecutable: "private-ai-proxy-desktop",
  CFBundleShortVersionString: "1.2.3",
  CFBundleVersion: "42.1",
  LSMinimumSystemVersion: "14.0",
  LSApplicationCategoryType: "public.app-category.developer-tools",
};

test("package manifest requires a stable Universal-era app and valid build version", () => {
  const identifier = manifest.CFBundleIdentifier;
  assert.deepEqual(validateAppStoreManifest(manifest, identifier), [manifest.CFBundleExecutable, ...MAC_APP_STORE_SIDECARS]);
  for (const patch of [
    // TN2420's illegal build numbers, four components and more than 18 characters.
    { CFBundleVersion: "a1" }, { CFBundleVersion: "1.a" }, { CFBundleVersion: ".1" }, { CFBundleVersion: "1." },
    { CFBundleVersion: "1.10000.1.5" }, { CFBundleVersion: "1".repeat(19) },
    { CFBundleShortVersionString: "1.2.3-beta.1" }, { LSMinimumSystemVersion: "13.0" },
    { CFBundleIdentifier: "com.invalid.desktop-app" }, { CFBundleExecutable: "../outside" },
  ]) assert.throws(() => validateAppStoreManifest({ ...manifest, ...patch }, identifier));
  for (const ExpirationDate of [undefined, "invalid", "2000-01-01"]) {
    assert.throws(() => appStoreEntitlements({ ...profile, ExpirationDate }, identifier), /expiry/);
  }
});

test("MAS config disables updater packaging and external credential helpers", async () => {
  const config = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.appstore.conf.json"), "utf8"));
  assert.equal(config.plugins.updater, null);
  assert.equal(config.bundle.createUpdaterArtifacts, false);
  assert.deepEqual(config.bundle.targets, ["app"]);
  assert(!MAC_APP_STORE_SIDECARS.includes("private-ai-proxy-helper"));
});

test("workflow rejects incomplete signing/upload settings before checkout without leaking values", { skip: process.platform === "win32" }, async () => {
  const workflow = load(await readFile(path.join(appRoot, "../../.github/workflows/desktop-mac-app-store.yml"), "utf8"));
  const steps = workflow.jobs.package.steps;
  const [signing, upload, checkout] = steps;
  assert.match(checkout.uses, /^actions\/checkout@/);
  const imported = steps.find((step) => step.name === "Import App Store signing material");
  assert.deepEqual(imported.env, signing.env);
  const consumedSettings = new Set([...imported.run.matchAll(/(?:process\.env\.|\$)(MAC_APP_STORE_[A-Z_]+)/g)].map((match) => match[1]));
  assert.deepEqual(Object.keys(signing.env).sort(), [...consumedSettings].sort());
  assert.equal(steps.at(-1).if, "always()");
  const settings = Object.fromEntries(Object.keys(signing.env).map((name) => [name, name.endsWith("_PASSWORD") ? "fixture-password" : "AQID"]));
  Object.assign(settings, {
    APPLE_APPLICATION_IDENTITY: "Apple Distribution: Fixture",
    APPLE_INSTALLER_IDENTITY: "3rd Party Mac Developer Installer: Fixture",
  });
  const run = (step, env) => spawnSync("bash", ["-e", "-c", step.run], {
    // Only synthetic settings enter these processes; never inherit developer credentials.
    env: { PATH: process.env.PATH, ...env }, encoding: "utf8",
  });
  assert.equal(run(signing, settings).status, 0);
  const asc = {
    APPLE_API_KEY: "ABCDEFGHIJ",
    APPLE_API_ISSUER: "12345678-1234-1234-1234-123456789abc",
    APPLE_API_PRIVATE_KEY: "-----BEGIN PRIVATE KEY-----\nAQID\n-----END PRIVATE KEY-----\n",
  };
  assert.deepEqual(Object.keys(upload.env).sort(), Object.keys(asc).sort());
  assert.equal(run(upload, asc).status, 0);
  for (const [step, complete] of [[signing, settings], [upload, asc]]) {
    for (const name of Object.keys(complete)) {
      const failed = run(step, { ...complete, [name]: "  " });
      assert.notEqual(failed.status, 0, name);
      assert.match(failed.stderr, new RegExp(name));
      for (const secret of Object.values(complete)) assert(!`${failed.stdout}${failed.stderr}`.includes(secret));
    }
  }
  assert.notEqual(run(signing, { ...settings, MAC_APP_STORE_PROVISIONING_PROFILE: "not base64!" }).status, 0);
  for (const name of Object.keys(asc)) assert.notEqual(run(upload, { ...asc, [name]: "invalid" }).status, 0);
  // Certificate payloads/passwords and the upload private key are scoped to their consumers.
  for (const step of steps.filter((step) => step.name?.includes("Build") || step.uses?.startsWith("actions/checkout"))) {
    assert(!JSON.stringify(step.env ?? {}).includes("secrets."));
  }
});
