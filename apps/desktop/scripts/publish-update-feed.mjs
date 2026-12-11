import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { publishedRelease, shouldAdvance } from "./release-channel.mjs";
import { manifestTargets } from "./release-artifacts.mjs";
import { assertPublishedVersion, updateFeeds } from "./update-feeds.mjs";

const repo = process.env.GH_REPO;
const tag = process.env.TAG;
const bridgeOnly = process.argv.includes("--bridge");
const { PKG_REPO_R2_ENDPOINT: endpoint, PKG_REPO_R2_BUCKET: bucket } = process.env;
if (!bridgeOnly && (!endpoint || !bucket)) throw new Error("Set PKG_REPO_R2_ENDPOINT and PKG_REPO_R2_BUCKET");
if (!/^[\w.-]+\/[\w.-]+$/.test(repo ?? "")) throw new Error("Invalid repository");
if (!tag?.startsWith("desktop-v")) throw new Error("Invalid desktop release tag");
const publicRoot = process.env.PKG_REPO_R2_PUBLIC_ROOT
  ?? readFileSync(new URL("../packaging/linux-repository-url.txt", import.meta.url), "utf8").trim();
const legacyStableTag = "desktop-updates-stable";
const legacyStableKey = `${legacyStableTag}/latest.json`;
const gh = (...args) => execFileSync("gh", [...args, "--repo", repo], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
const metadata = JSON.parse(gh("release", "view", tag, "--json", "tagName,isDraft,isPrerelease"));
if (metadata.isDraft) throw new Error("Draft releases cannot advance an update channel");
const release = publishedRelease(metadata.tagName, metadata.isPrerelease);
if (release.tag !== tag) throw new Error("Release metadata does not match the requested tag");
const releaseRoot = process.env.GITHUB_RELEASES_ROOT ?? `https://github.com/${repo}/releases/download`;
const prefix = `${releaseRoot}/${tag}/`;

class UpdateFileUnavailableError extends Error {
  constructor(status, url) {
    super(`Update file unavailable (${status}): ${url}`);
    this.status = status;
  }
}

async function request(url, { signal = AbortSignal.timeout(30_000), ...options } = {}, allowMissing = false) {
  const response = await fetch(url, { ...options, signal });
  if (!response.ok) {
    await response.body?.cancel();
    if (allowMissing && response.status === 404) return undefined;
    throw new UpdateFileUnavailableError(response.status, url);
  }
  return response;
}

// The package host's no-cache origin policy makes these reads revalidate the
// served object after an upload.
function readFeed(key) {
  const url = `${publicRoot}/${key}`;
  return request(url, {
    headers: { "Cache-Control": "no-cache" },
  }, true);
}

async function readVersion(response, key) {
  if (!response) return undefined;
  const { version } = await response.json();
  if (typeof version !== "string" || !version) throw new Error(`Missing version in ${key}`);
  return version;
}

async function readLegacyStableVersion(signal) {
  const url = `${releaseRoot}/${legacyStableKey}`;
  return readVersion(await request(url, {
    headers: { "Cache-Control": "no-cache" },
    signal,
  }, Boolean(signal)), legacyStableKey);
}

function isTransientReadError(error) {
  if (error instanceof UpdateFileUnavailableError) return error.status >= 500 && error.status < 600;
  // Node fetch reports connection failures during the request or body read.
  return error instanceof TypeError && (error.message === "fetch failed" || error.message === "terminated");
}

function upload(key, contentType, input) {
  execFileSync("aws", [
    "--endpoint-url", endpoint, "s3", "cp", "--only-show-errors", "--cache-control", "no-cache",
    "--content-type", contentType, "-", `s3://${bucket}/${key}`,
  ], { input, stdio: ["pipe", "inherit", "inherit"] });
}

const manifest = await (await request(`${prefix}latest.json`)).json();
if (manifest.version !== release.version || manifest.channel !== release.channel) throw new Error("Manifest and release channel do not match");
const selectedTargets = manifestTargets(manifest);
for (const platform of selectedTargets) {
  const entry = manifest.platforms?.[platform];
  if (typeof entry?.signature !== "string" || !entry.signature.trim() || typeof entry.url !== "string" || !entry.url.startsWith(prefix)) throw new Error(`Invalid update entry: ${platform}`);
  await request(entry.url, { method: "HEAD" });
}

const feeds = updateFeeds(manifest, selectedTargets);
const legacyManifest = release.channel === "stable" && feeds.get("latest.json");

if (bridgeOnly && release.channel !== "stable") {
  throw new Error("Legacy bridge mode requires a stable release");
}

if (!bridgeOnly) {
  // Stable releases also advance the beta feed so beta users receive them.
  for (const channel of release.channel === "stable" ? ["stable", "beta"] : ["beta"]) {
    await advance(channel);
  }
}

if (legacyManifest) {
  if (bridgeOnly) {
    console.log("=== Legacy GitHub stable feed bridge ===");
    try {
      if (await legacyStableNeedsUpdate()) await publishLegacyStable(legacyManifest);
      else console.log(`Legacy stable feed already includes ${release.version}`);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw new Error(`Legacy bridge publish failed: ${message}`, { cause: error });
    }
  }
}

async function legacyStableNeedsUpdate() {
  // Uploads preserve the legacy release's mutable state. A release edit can
  // lock it, so this bridge may only replace assets on the existing release.
  const legacy = JSON.parse(execFileSync("gh", [
    "api", `repos/${repo}/releases/tags/${legacyStableTag}`,
  ], { encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] }));
  if (legacy.tag_name !== legacyStableTag || legacy.draft !== false || legacy.immutable !== false) {
    throw new Error(`Refusing to publish: ${legacyStableTag} must be published and mutable`);
  }
  const current = legacy.assets.some(({ name }) => name === "latest.json")
    ? await readLegacyStableVersion()
    : undefined;
  return shouldAdvance(release.version, current, "stable");
}

async function publishLegacyStable(candidate) {
  const directory = await mkdtemp(path.join(tmpdir(), "desktop-update-feed-"));
  try {
    const file = path.join(directory, "latest.json");
    await writeFile(file, `${JSON.stringify(candidate, null, 2)}\n`);
    gh("release", "upload", legacyStableTag, file, "--clobber");
    await assertPublishedVersion(
      legacyStableKey,
      release.version,
      readLegacyStableVersion,
      { timeoutMs: 150_000, shouldRetry: isTransientReadError },
    );
    console.log(`Advanced legacy stable feed to ${release.version}`);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

async function advance(channel) {
  const directory = `desktop/${channel}`;
  let advanced = false;
  for (const [name, candidate] of feeds) {
    const key = `${directory}/${name}`;
    const current = await readVersion(await readFeed(key), key);
    const advances = shouldAdvance(release.version, current, channel);
    if (advances) {
      upload(key, "application/json", `${JSON.stringify(candidate, null, 2)}\n`);
      await assertPublishedVersion(key, release.version, async () =>
        readVersion(await readFeed(key), key));
      advanced = true;
    }
    if (name === "latest.json") {
      // A retry can catch the installer up after the manifest already advanced.
      const version = advances ? release.version : current;
      const versionKey = `${directory}/latest-version`;
      const response = await readFeed(versionKey);
      const published = response ? (await response.text()).trim() : undefined;
      if (response && !published) throw new Error(`Missing version in ${versionKey}`);
      if (shouldAdvance(version, published, channel)) {
        upload(versionKey, "text/plain", `${version}\n`);
        await assertPublishedVersion(versionKey, version, async () => {
          const response = await readFeed(versionKey);
          if (!response) return undefined;
          const served = (await response.text()).trim();
          if (!served) throw new Error(`Missing version in ${versionKey}`);
          return served;
        });
        console.log(`Advanced ${versionKey} to ${version}`);
      }
    }
  }
  console.log(advanced ? `Advanced ${channel} feed to ${release.version}` : `No changes to ${channel} manifests`);
}
