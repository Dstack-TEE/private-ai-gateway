import React, { useEffect, useRef, useState } from "react";
import { queryOptions, useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { RotateCw } from "lucide-react";
import type { UpdateChannel, UpdateInfo } from "../shared/contracts";
import { Button } from "./components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "./components/ui/toggle-group";
import { FieldLabel } from "./components/ui/field";
import { ItemContent, ItemTitle, ItemDescription, ItemActions } from "./components/ui/item";
import { SettingsItem } from "./components/settings";
import { useConfirm } from "./components/confirm";
import { desktopApi, distributionCapabilities } from "./lib/environment";
import { errorMessage } from "./lib/error-message";
import { trackDownload } from "./lib/download-progress";

const CHECK_INTERVAL = 6 * 60 * 60_000;

/** Channel changes and installs, which run one at a time and pause checks. */
const UPDATE_OPERATION = ["app-update-operation"];
const CHANNEL_CHANGE = [...UPDATE_OPERATION, "channel"];
const UPDATE_SCOPE = { id: "app-update" };
/** The App Store owns updates of its build; every other build checks. */
const checks = distributionCapabilities.nativeUpdates || distributionCapabilities.channel === "web";
/** The check, which `useUpdates` runs to follow the download it starts. */
const updateQuery = queryOptions<UpdateInfo>({ queryKey: ["app-update"] });

export function useUpdates() {
  const client = useQueryClient();
  const confirm = useConfirm();
  const operating = useIsMutating({ mutationKey: UPDATE_OPERATION }) > 0;
  const changing = useIsMutating({ mutationKey: CHANNEL_CHANGE }) > 0;
  // The query counts every failed check; these came before the last success.
  const earlierFailures = useRef(0);
  /** The percent of a download under way; `null` when its size is unknown. */
  const [downloaded, setDownloaded] = useState<number | null>();
  const { data: info, error: checkError, isFetching: checking, refetch } = useQuery({
    ...updateQuery, enabled: checks && !operating,
    queryFn: async () => {
      try {
        return await desktopApi.prepareUpdate(trackDownload(setDownloaded));
      } finally {
        setDownloaded(undefined);
      }
    },
    // A failed check runs again after 1 minute, then backs off up to the
    // interval. Unlike retries, which wait for the window to be focused, the
    // interval keeps running while it is hidden: a tray app prepares updates
    // while its window is hidden or inactive.
    refetchInterval: ({ state }) => {
      if (state.status === "success") earlierFailures.current = state.errorUpdateCount;
      const failures = state.errorUpdateCount - earlierFailures.current;
      return failures ? Math.min(60_000 * 2 ** (failures - 1), CHECK_INTERVAL) : CHECK_INTERVAL;
    },
    refetchIntervalInBackground: true,
    staleTime: 15 * 60_000,
    retry: false,
  });
  const { data: installedVersion } = useQuery({ queryKey: ["app-version"], queryFn: () => desktopApi.getAppVersion(), staleTime: Infinity });
  /** Checks again now, in place of a check in progress. */
  const recheck = async () => {
    await client.cancelQueries({ queryKey: updateQuery.queryKey });
    void refetch();
  };
  /** The shell dropped the prepared release: forget it, then check again. */
  const prepareAgain = async () => {
    client.setQueryData(updateQuery.queryKey, (current) => current && { ...current, version: null });
    await recheck();
  };
  // Check for Updates, in Settings or the menu bar, checks now and joins a
  // check under way: the shell runs one update operation at a time, so a
  // second would fail. A failure of a check the user asked for is reported.
  const check = useMutation({
    mutationFn: () => client.refetchQueries({ queryKey: updateQuery.queryKey, exact: true }, { cancelRefetch: false, throwOnError: true }),
    meta: { errorTitle: "Could not check for updates" },
  });
  const { mutate: checkNow } = check;
  useEffect(() => desktopApi.onCheckForUpdates(() => checkNow()), [checkNow]);
  const restart = useMutation({
    mutationKey: UPDATE_OPERATION,
    scope: UPDATE_SCOPE,
    // Installs the release the last check prepared, without checking again
    // first, as Squirrel's quitAndInstall does.
    mutationFn: async (version: string) => {
      if (!await confirm({ title: "Restart to update?", message: `Version ${version} is ready. Protection will pause during the restart and resume only after fresh verification. In-flight requests may be interrupted.`, confirmLabel: "Restart to Update" })) return;
      try {
        await desktopApi.restartToUpdate();
      } catch (error) {
        // The prepared release stays for a retry; look for a newer one.
        void recheck();
        throw error;
      }
    },
    meta: { errorTitle: "Could not install the update" },
  });

  // Only in-app installs restart to update; other installations show their
  // upgrade steps. A failed check keeps the release prepared before it.
  const ready = Boolean(info?.enabled && info.version);
  const busy = changing ? "changing" : restart.isPending ? "restarting" : checking ? "checking" : undefined;
  return {
    info, ready, busy, checks, recheck, prepareAgain,
    currentVersion: installedVersion ?? info?.currentVersion,
    checkError,
    downloaded,
    channel: info?.channel,
    check: () => {
      if (!busy) checkNow();
    },
    restart: () => {
      if (!busy && ready && info?.version) restart.mutate(info.version);
    },
  };
}

export function UpdateChannelControl({ updates }: { updates: ReturnType<typeof useUpdates> }): React.JSX.Element {
  const client = useQueryClient();
  const change = useMutation({
    mutationKey: CHANNEL_CHANGE,
    scope: UPDATE_SCOPE,
    mutationFn: (next: UpdateChannel) => desktopApi.setUpdateChannel(next),
    onSuccess: async (saved) => {
      client.setQueryData(updateQuery.queryKey, (current) => current && { ...current, channel: saved, version: null });
      await updates.recheck();
    },
    meta: { errorTitle: "Could not change the update channel" },
  });
  if (updates.info?.packageManagerChannel || updates.info?.packageUrl) return <SettingsItem>
    <ItemContent>
      <ItemTitle>Update channel</ItemTitle>
      <ItemDescription>{updates.info.packageUrl ? "Stable releases from the Arch User Repository" : "Managed by your package repositories"}</ItemDescription>
    </ItemContent>
  </SettingsItem>;
  return <SettingsItem>
    <ItemContent>
      <ItemTitle><FieldLabel id="update-channel-label">Update channel</FieldLabel></ItemTitle>
      <ItemDescription id="update-channel-note">{updates.channel === "beta" ? "Beta and stable releases" : "Stable releases"}</ItemDescription>
    </ItemContent>
    <ItemActions>
      <ToggleGroup size="sm" variant="outline" spacing={0} aria-labelledby="update-channel-label" aria-describedby="update-channel-note" value={updates.channel ? [updates.channel] : []} disabled={!updates.channel || Boolean(updates.busy)} onValueChange={([value]) => {
        if (!updates.busy && (value === "stable" || value === "beta") && value !== updates.channel) change.mutate(value);
      }}><ToggleGroupItem value="stable">Stable</ToggleGroupItem><ToggleGroupItem value="beta">Beta</ToggleGroupItem></ToggleGroup>
    </ItemActions>
  </SettingsItem>;
}

export function UpdateControl({ updates, productName, desktop }: { updates: ReturnType<typeof useUpdates>; productName: string; desktop: boolean }): React.JSX.Element {
  const { info, ready, currentVersion, busy, checkError, downloaded } = updates;
  const label = busy === "changing" ? "Saving update channel…" : busy === "restarting" ? "Restarting to update…"
    : busy === "checking" ? downloaded === undefined ? "Checking for updates…" : downloaded === null ? "Downloading…" : `Downloading… ${downloaded}%`
    : !updates.checks ? "Updates are provided by the App Store"
    : checkError ? errorMessage(checkError)
    : !info ? "Update status unavailable"
    : !info.enabled && !info.systemManaged ? "Automatic updates unavailable in this build"
    : info.version ? `Version ${info.version} is available`
    : "You’re up to date";
  const manual = !busy && !ready && info?.version ? info : undefined;
  const commands = manual?.upgradeCommands ?? [];
  return <SettingsItem>
    <ItemContent className="min-w-0">
      <ItemTitle>{productName}</ItemTitle>
      {manual?.packageUrl ? <ItemDescription>Update with your AUR helper. <a className="underline" href={manual.packageUrl} target="_blank" rel="noreferrer">View the AUR package</a>.</ItemDescription> : manual && <>
        <ItemDescription>{commands.length ? (desktop ? `Quit ${productName}, then run:` : "Run:")
          : manual.downloadUrl ? "Extract this archive into a new directory:" : `Update it from the ${productName} desktop app or its package manager.`}</ItemDescription>
        {(commands.length > 0 || manual.downloadUrl) && <pre className="whitespace-pre-wrap break-all rounded-md bg-muted px-3 py-2 text-xs select-text">{commands.length ? commands.join("\n") : manual.downloadUrl}</pre>}
      </>}
    </ItemContent>
    <ItemActions className="ml-auto max-w-full flex-wrap justify-end text-right">
      <span className="text-sm font-medium tabular-nums">{currentVersion ? `v${currentVersion}` : "Version unavailable"}</span>
      {ready ? <Button disabled={Boolean(busy)} onClick={updates.restart}><RotateCw aria-hidden="true" />Restart to Update</Button> : <>
        <ItemDescription className="max-w-sm text-right" role="status">{label}</ItemDescription>
        {updates.checks && <Button variant="outline" size="sm" disabled={Boolean(busy)} onClick={updates.check}>Check for Updates</Button>}
      </>}
      {ready && <span role="status" className="sr-only">{label}</span>}
    </ItemActions>
  </SettingsItem>;
}
