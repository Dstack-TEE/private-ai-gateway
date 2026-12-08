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

export async function assertPublishedVersion(key, expected, read, { timeoutMs, intervalMs = 5_000, shouldRetry } = {}) {
  const signal = timeoutMs === undefined ? undefined : AbortSignal.timeout(timeoutMs);
  let served;
  let lastError;
  while (!signal?.aborted) {
    try {
      served = await read(signal);
      if (served === expected) return;
      lastError = undefined;
    } catch (error) {
      if (signal?.aborted) {
        lastError ??= error;
        break;
      }
      if (!signal || !shouldRetry?.(error)) throw error;
      lastError = error;
    }
    if (!signal) break;
    await setTimeout(intervalMs, undefined, { signal }).catch((error) => {
      if (!signal.aborted) throw error;
    });
  }
  const outcome = lastError
    ? `last read failed: ${lastError.message}${served ? ` (last served ${served})` : ""}`
    : `served ${served ?? "missing"}`;
  throw new Error(`Read-back mismatch for ${key}: expected ${expected}, ${outcome}`, { cause: lastError });
}
