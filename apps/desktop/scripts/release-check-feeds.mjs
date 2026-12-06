import { readFileSync } from "node:fs";
import { publishedRelease, releaseChannel, shouldAdvance, versionRelease } from "./release-channel.mjs";

const packageHost = readFileSync(new URL("../packaging/linux-repository-url.txt", import.meta.url), "utf8").trim();

async function readFeedVersion(url, channel, file) {
  let response;
  try {
    response = await fetch(url, {
      headers: { "Cache-Control": "no-cache" },
      signal: AbortSignal.timeout(30_000),
    });
  } catch (error) {
    throw new Error(`Cannot reach ${url}: ${error.message}`, { cause: error });
  }
  if (!response.ok) throw new Error(`${url} returned HTTP ${response.status}`);

  try {
    const version = file === "latest.json" ? (await response.json())?.version : (await response.text()).trim();
    const release = channel === "stable" ? releaseChannel(version, channel) : versionRelease(version);
    return release.version;
  } catch (error) {
    const reason = error instanceof SyntaxError ? "invalid JSON" : error.message;
    throw new Error(`Invalid feed at ${url}: ${reason}`, { cause: error });
  }
}

export async function checkFeeds(stableTag, betaTag, publicRoot = packageHost) {
  if (!stableTag) throw new Error("No published stable desktop release exists");
  const stable = publishedRelease(stableTag, false).version;
  const prerelease = betaTag ? publishedRelease(betaTag, true).version : undefined;
  const beta = prerelease && shouldAdvance(prerelease, stable, "beta") ? prerelease : stable;

  for (const channel of ["stable", "beta"]) {
    for (const file of ["latest.json", "latest-version"]) {
      const url = `${publicRoot}/desktop/${channel}/${file}`;
      const version = await readFeedVersion(url, channel, file);
      if (channel === "stable" && version !== stable) {
        throw new Error(`${url} serves ${version}, expected latest stable ${stable}`);
      }
      if (channel === "beta" && shouldAdvance(beta, version, channel)) {
        throw new Error(`${url} serves ${version}, expected at least ${beta}`);
      }
      console.log(`${url} serves ${version}`);
    }
  }
}

if (import.meta.main) {
  try {
    await checkFeeds(...process.argv.slice(2, 4));
  } catch (error) {
    console.error(`Desktop feed check failed: ${error.message}`);
    process.exitCode = 1;
  }
}
