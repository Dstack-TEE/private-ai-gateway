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
