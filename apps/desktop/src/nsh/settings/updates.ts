import { signal } from "nsh";
import { api, capabilities } from "../session";
import type { UpdateChannel, UpdateInfo } from "../../shared/contracts";
import { errorMessage } from "../../renderer/lib/error-message";
import { trackDownload } from "../../renderer/lib/download-progress";
import { activityLabel, offersRestart, type UpdateActivity } from "../../renderer/lib/update-status";

const CHECK_INTERVAL = 6 * 60 * 60_000;

/** The App Store owns updates of its build; every other build checks. */
export const checks = capabilities.nativeUpdates || capabilities.channel === "web";

/**
 * The app's update state, shared by Settings and the menu bar's Check for
 * Updates. One operation runs at a time, as the shell allows.
 */
export const updates = {
  info: signal<UpdateInfo | undefined>(undefined),
  installedVersion: signal<string | undefined>(undefined),
  checkError: signal<string | undefined>(undefined),
  /** The percent of a download under way; `null` when its size is unknown. */
  downloaded: signal<number | null | undefined>(undefined),
  activity: signal<UpdateActivity>(undefined),
};

let checking: Promise<void> | undefined;
let failures = 0;
let timer: ReturnType<typeof setTimeout> | undefined;

function schedule(): void {
  if (timer !== undefined) clearTimeout(timer);
  // A failed check runs again after 1 minute, backing off up to the interval.
  const delay = failures ? Math.min(60_000 * 2 ** (failures - 1), CHECK_INTERVAL) : CHECK_INTERVAL;
  timer = setTimeout(() => void checkForUpdates(), delay);
}

/** Checks now, joining a check under way; a channel change or installation defers it. */
export function checkForUpdates(): Promise<void> {
  if (!checks) return Promise.resolve();
  const activity = updates.activity();
  if (activity === "changing" || activity === "restarting") return Promise.resolve();
  checking ??= (async () => {
    updates.activity.set("checking");
    try {
      updates.info.set(await api.prepareUpdate(trackDownload((percent) => updates.downloaded.set(percent))));
      updates.checkError.set(undefined);
      failures = 0;
    } catch (error) {
      updates.checkError.set(errorMessage(error));
      failures += 1;
    } finally {
      updates.downloaded.set(undefined);
      updates.activity.set(undefined);
      checking = undefined;
      schedule();
    }
  })();
  return checking;
}

let started = false;
/**
 * Reads the installed version and starts the periodic check once; the app
 * calls this at launch so a tray app prepares updates while hidden. Settings
 * calls it too, which is harmless.
 */
export function startUpdates(): void {
  if (started) return;
  started = true;
  void api.getAppVersion().then((version) => updates.installedVersion.set(version), () => undefined);
  api.onCheckForUpdates(() => void checkForUpdates());
  void checkForUpdates();
}

export function ready(): boolean {
  const info = updates.info();
  return Boolean(info?.enabled && info.version);
}

export function restartable(): boolean {
  return offersRestart(ready(), updates.activity());
}

export function statusLabel(): string {
  const info = updates.info();
  const error = updates.checkError();
  return activityLabel(updates.activity(), updates.downloaded()) ?? (!checks ? "Updates are provided by the App Store"
    : error ? error
    : !info ? "Update status unavailable"
    : !info.enabled && !info.systemManaged ? "Automatic updates unavailable in this build"
    : info.version ? `Version ${info.version} is available`
    : "You’re up to date");
}

/** Installs the prepared release the user confirmed; the shell refuses a replaced one. */
export async function restartToUpdate(version: string): Promise<void> {
  updates.activity.set("restarting");
  try {
    await api.restartToUpdate(version);
  } catch (error) {
    // Hide the button until a check confirms the release the shell still has.
    const info = updates.info();
    if (info) updates.info.set({ ...info, version: null });
    updates.activity.set(undefined);
    void checkForUpdates();
    throw error;
  }
}

export async function changeChannel(next: UpdateChannel): Promise<void> {
  if (updates.activity()) return;
  updates.activity.set("changing");
  try {
    const saved = await api.setUpdateChannel(next);
    const info = updates.info();
    if (info) updates.info.set({ ...info, channel: saved, version: null });
  } finally {
    updates.activity.set(undefined);
  }
  await checkForUpdates();
}

/** A reset drops the prepared update and may change the channel. */
export function afterReset(): void {
  const info = updates.info();
  if (info) updates.info.set({ ...info, version: null });
  void checkForUpdates();
}
