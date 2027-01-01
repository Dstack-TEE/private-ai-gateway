import { expect, test } from "nsh/test";
import type { UpdateInfo } from "../../shared/contracts";
import { checkForUpdates, restartToUpdate, startUpdates, updates } from "./update-state";

function pendingCheck() {
  let finish: (info: UpdateInfo) => void = () => { throw new Error("Missing resolver"); };
  const response = new Promise<UpdateInfo>((resolve) => { finish = resolve; });
  return {
    api: {
      getAppVersion: async () => "0.15.0",
      prepareUpdate: () => response,
      setUpdateChannel: async () => "stable" as const,
      restartToUpdate: async () => undefined,
    },
    finish: (version: string) => finish({
      enabled: true, systemManaged: false, packageManagerChannel: false,
      currentVersion: "0.15.0", channel: "stable", version, upgradeCommands: [],
    }),
  };
}

test("a late update response cannot finish a new workspace's check", async () => {
  const old = pendingCheck();
  const logout = startUpdates(old.api, true);
  const previous = checkForUpdates();
  await Promise.resolve();
  logout();
  const next = pendingCheck();
  const close = startUpdates(next.api, true);
  try {
    const current = checkForUpdates();
    old.finish("0.16.0");
    await previous;
    expect(updates.info()).toBe(undefined);
    expect(updates.activity()).toBe("checking");
    next.finish("0.17.0");
    await current;
    expect(updates.info()?.version).toBe("0.17.0");
  } finally {
    close();
  }
});

test("restart waits for a concurrent check and installs only the confirmed version", async () => {
  const pending = pendingCheck();
  const installed: string[] = [];
  const close = startUpdates({
    ...pending.api,
    restartToUpdate: async (version) => { installed.push(version); },
  }, true);
  try {
    void checkForUpdates();
    const restarting = restartToUpdate("0.16.0");
    pending.finish("0.16.0");
    await restarting;
    expect(installed).toEqual(["0.16.0"]);
  } finally {
    close();
  }
});
