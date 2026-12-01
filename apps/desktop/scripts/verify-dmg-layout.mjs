import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, readdir, rmdir, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { setTimeout as sleep } from "node:timers/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

assert.equal(process.platform, "darwin", "DMG layout verification requires Finder on macOS");
const [dmg] = process.argv.slice(2);
assert.ok(dmg, "Supply the built DMG path");
const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const config = JSON.parse(await readFile(path.join(appRoot, "src-tauri/tauri.conf.json"), "utf8"));
const layout = config.bundle.macOS.dmg;
const mount = await mkdtemp(path.join(tmpdir(), "pap-dmg-layout-"));
let mounted = false;
try {
  execFileSync("hdiutil", ["attach", "-readonly", "-nobrowse", "-mountpoint", mount, path.resolve(dmg)], { timeout: 30_000, stdio: "pipe" });
  mounted = true;
  const entries = await readdir(mount);
  assert.ok(entries.includes(`${config.productName}.app`), "DMG does not contain the application bundle");
  assert.ok(entries.includes("Applications"), "DMG does not contain the Applications link");

  const background = path.join(mount, ".background", path.basename(layout.background));
  assert.deepEqual(await readFile(background), await readFile(path.join(appRoot, "src-tauri", layout.background)));

  const hasFinderLayout = await stat(path.join(mount, ".DS_STORE")).then(() => true).catch(() => false);
  if (hasFinderLayout) {
    const output = execFileSync("osascript", ["-", mount, `${config.productName}.app`], {
      encoding: "utf8",
      timeout: 20_000,
      input: `on run argv
      set volumeFolder to POSIX file (item 1 of argv) as alias
      set appName to item 2 of argv
      tell application "Finder"
        open volumeFolder
        delay 1
        -- Finder can list a fresh volume's items a moment after opening it.
        repeat 20 times
          if exists item appName of volumeFolder then exit repeat
          delay 0.5
        end repeat
        set appPoint to position of item appName of volumeFolder
        set folderPoint to position of item "Applications" of volumeFolder
        set windowBounds to bounds of container window of volumeFolder
        set viewOptions to icon view options of container window of volumeFolder
        set iconSize to icon size of viewOptions
        set viewWidth to (item 3 of windowBounds) - (item 1 of windowBounds)
        set viewHeight to (item 4 of windowBounds) - (item 2 of windowBounds)
        close container window of volumeFolder
      end tell
      return (item 1 of appPoint as text) & "," & (item 2 of appPoint as text) & "," & (item 1 of folderPoint as text) & "," & (item 2 of folderPoint as text) & "," & (viewWidth as text) & "," & (viewHeight as text) & "," & (iconSize as text)
    end run`,
    });
    const coordinates = output.trim();
    const expected = [layout.appPosition.x, layout.appPosition.y, layout.applicationFolderPosition.x, layout.applicationFolderPosition.y, layout.windowSize.width, layout.windowSize.height, 128];
    assert.deepEqual(coordinates.split(",").map(Number), expected, "Finder layout differs from the Tauri configuration");
    console.log(`Verified DMG app/Applications centers, window and icon size: ${coordinates}`);
  } else {
    console.log("Verified DMG contents and background. Finder layout is skipped in CI by Tauri.");
  }
} finally {
  if (mounted) await detach(mount);
  await rmdir(mount).catch((error) => { if (error.code !== "ENOENT") throw error; });
}

// Finder can keep the volume busy for a moment after closing its window, so
// retry the unmount and force only the last attempt.
async function detach(mount) {
  for (let attempt = 1; ; attempt += 1) {
    const force = attempt === 5 ? ["-force"] : [];
    try {
      execFileSync("hdiutil", ["detach", mount, ...force], { timeout: 30_000, stdio: "pipe" });
      return;
    } catch (error) {
      // A failed attempt can still finish the unmount.
      if (!(await isMounted(mount))) return;
      if (force.length) throw error;
      await sleep(1_000 * attempt);
    }
  }
}

// A mount point is on a different device than the folder that contains it.
async function isMounted(mount) {
  const [inner, outer] = await Promise.all([stat(mount), stat(path.dirname(mount))]);
  return inner.dev !== outer.dev;
}
