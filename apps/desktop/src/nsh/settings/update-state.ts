import { batch, signal } from "nsh";
import { capabilities } from "../session";
import type { DesktopApi, UpdateChannel, UpdateInfo } from "../../shared/contracts";
import { AuthoredError, errorMessage } from "../../shared/lib/error-message";
import { trackDownload } from "../../shared/lib/download-progress";
import { activityLabel, offersRestart, type UpdateActivity } from "../../shared/lib/update-status";

const CHECK_INTERVAL = 6 * 60 * 60_000;

/** The App Store owns updates of its build; every other build checks. Read once the backend has loaded. */
export function checks(): boolean {
  return capabilities.nativeUpdates || capabilities.channel === "web";
}

/**
 * The app's update state, shared by Settings and the menu bar's Check for
 * Updates. One operation runs at a time, as the shell allows.
 */
const store = {
  info: signal<UpdateInfo | undefined>(undefined),
  installedVersion: signal<string | undefined>(undefined),
  checkError: signal<string | undefined>(undefined),
  /** The percent of a download under way; `null` when its size is unknown. */
  downloaded: signal<number | null | undefined>(undefined),
  activity: signal<UpdateActivity>(undefined),
};

export const updates = {
  info: () => store.info(),
  installedVersion: () => store.installedVersion(),
  activity: () => store.activity(),
};

type UpdateApi = Pick<DesktopApi, "getAppVersion" | "prepareUpdate" | "restartToUpdate" | "setUpdateChannel">;
interface UpdateSession {
  api: UpdateApi;
  enabled: boolean;
  checking?: Promise<void>;
  failures: number;
  timer?: ReturnType<typeof setTimeout>;
}
let active: UpdateSession | undefined;

async function check(session: UpdateSession): Promise<void> {
  // Start outside the mounting component and publish the shared promise before calling the host.
  await Promise.resolve();
  if (active !== session) return;
  store.activity.set("checking");
  try {
    const info = await session.api.prepareUpdate(trackDownload((percent) => {
      if (active === session) store.downloaded.set(percent);
    }));
    if (active !== session) return;
    store.info.set(info);
    store.checkError.set(undefined);
    session.failures = 0;
  } catch (error) {
    if (active !== session) return;
    store.checkError.set(errorMessage(error));
    session.failures++;
  } finally {
    if (active === session) {
      session.checking = undefined;
      store.downloaded.set(undefined);
      store.activity.set(undefined);
      const delay = session.failures ? Math.min(60_000 * 2 ** (session.failures - 1), CHECK_INTERVAL) : CHECK_INTERVAL;
      session.timer = setTimeout(() => void checkForUpdates(), delay);
    }
  }
}

export function checkForUpdates(): Promise<void> {
  const session = active;
  if (!session?.enabled) return Promise.resolve();
  if (session.checking) return session.checking;
  if (store.activity()) return Promise.resolve();
  clearTimeout(session.timer);
  session.checking = check(session);
  return session.checking;
}

/** A request from a previous login must never publish into the next workspace. */
export function startUpdates(api: UpdateApi, enabled: boolean): () => void {
  if (active) return () => undefined;
  const session: UpdateSession = { api, enabled, failures: 0 };
  active = session;
  void api.getAppVersion().then((version) => {
    if (active === session) store.installedVersion.set(version);
  }, () => undefined);
  void checkForUpdates();
  return () => {
    if (active !== session) return;
    active = undefined;
    clearTimeout(session.timer);
    batch(() => {
      store.info.set(undefined);
      store.installedVersion.set(undefined);
      store.checkError.set(undefined);
      store.activity.set(undefined);
      store.downloaded.set(undefined);
    });
  };
}

export function ready(): boolean {
  const info = store.info();
  return Boolean(info?.enabled && info.version);
}

export function restartable(): boolean {
  return offersRestart(ready(), store.activity());
}

export function statusLabel(): string {
  const info = store.info();
  const error = store.checkError();
  return activityLabel(store.activity(), store.downloaded()) ?? (!checks() ? "Updates are provided by the App Store"
    : error ? error
    : !info ? "Update status unavailable"
    : !info.enabled && !info.systemManaged ? "Automatic updates unavailable in this build"
    : info.version ? `Version ${info.version} is available`
    : "You’re up to date");
}

/** Installs the prepared release the user confirmed; the shell refuses a replaced one. */
export async function restartToUpdate(version: string): Promise<void> {
  const session = active;
  if (!session) return;
  if (session.checking) await session.checking;
  if (active !== session || store.activity() === "restarting") return;
  if (!restartable() || store.info()?.version !== version) {
    throw new AuthoredError("The available update changed. Check for updates again.");
  }
  store.activity.set("restarting");
  try {
    await session.api.restartToUpdate(version);
  } catch (error) {
    if (active !== session) return;
    // Hide the button until a check confirms the release the shell still has.
    const info = store.info();
    if (info) store.info.set({ ...info, version: null });
    store.activity.set(undefined);
    void checkForUpdates();
    throw error;
  }
}

export async function changeChannel(next: UpdateChannel): Promise<void> {
  const session = active;
  if (!session || session.checking || store.activity()) return;
  store.activity.set("changing");
  try {
    const saved = await session.api.setUpdateChannel(next);
    if (active !== session) return;
    const info = store.info();
    if (info) store.info.set({ ...info, channel: saved, version: null });
  } finally {
    if (active === session) store.activity.set(undefined);
  }
  await checkForUpdates();
}

/** A reset drops the prepared update and may change the channel. */
export function afterReset(): void {
  const info = store.info();
  if (info) store.info.set({ ...info, version: null });
  void checkForUpdates();
}
