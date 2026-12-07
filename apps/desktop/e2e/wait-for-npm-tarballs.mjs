import { setTimeout } from "node:timers/promises";

export async function waitForNpmTarballs(version, {
  registry = "https://registry.npmjs.org",
  timeoutMs = 10 * 60_000,
  intervalMs = 10_000,
} = {}) {
  if (!/^\d+\.\d+\.\d+(?:-beta\.[1-9]\d*)?$/.test(version)) {
    throw new Error(`Expected an exact desktop release version, got ${JSON.stringify(version)}`);
  }
  const prefix = `${registry}/private-ai-proxy/-/private-ai-proxy-`;
  const pending = new Set([`${prefix}${version}.tgz`, `${prefix}${version}-linux-x64.tgz`]);
  const signal = AbortSignal.timeout(timeoutMs);
  try {
    while (pending.size > 0) {
      for (const url of pending) {
        // Check the same GET npm uses without downloading the entire tarball.
        const response = await fetch(url, { signal });
        await response.body?.cancel();
        if (response.status === 200) pending.delete(url);
        else if (response.status !== 404) throw new Error(`${url}: HTTP ${response.status}`);
      }
      if (pending.size > 0) await setTimeout(intervalMs, undefined, { signal });
    }
  } catch (error) {
    if (!signal.aborted) throw error;
    throw new Error(`Timed out waiting for HTTP 200 from ${[...pending].join(", ")}`, { cause: error });
  }
}

if (import.meta.main) {
  const [version] = process.argv.slice(2);
  console.log(`Checking npm tarballs for private-ai-proxy@${version} (up to ten minutes)`);
  await waitForNpmTarballs(version);
}
