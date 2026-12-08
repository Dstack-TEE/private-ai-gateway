import { setTimeout } from "node:timers/promises";
import { desktopTargets } from "./release-artifacts.mjs";

// The assets a release writes to one channel feed. Tauri's static manifest has
// one version for all its packages: never merge packages from different
// releases beneath that version.
export function updateFeeds(manifest, selectedTargets) {
  const feeds = new Map();
  if (desktopTargets.every((target) => selectedTargets.includes(target))) {
    feeds.set("latest.json", manifest);
  }
  return feeds;
}

export async function assertPublishedVersion(key, expected, read, { timeoutMs, intervalMs = 5_000 } = {}) {
  const signal = timeoutMs === undefined ? undefined : AbortSignal.timeout(timeoutMs);
  let served;
  try {
    served = await read(signal);
    while (signal && served !== expected) {
      await setTimeout(intervalMs, undefined, { signal });
      served = await read(signal);
    }
  } catch (error) {
    if (!signal?.aborted) throw error;
  }
  if (served !== expected) {
    throw new Error(`Read-back mismatch for ${key}: expected ${expected}, served ${served ?? "missing"}`);
  }
}
