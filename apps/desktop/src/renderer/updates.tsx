import React, { useEffect, useRef, useState } from "react";
import { queryOptions, useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Copy, RotateCw } from "lucide-react";
import type { UpdateChannel, UpdateInfo } from "../shared/contracts";
import { Button } from "./components/ui/button";
import { ToggleGroup, ToggleGroupItem } from "./components/ui/toggle-group";
import { FieldLabel } from "./components/ui/field";
import { ItemContent, ItemTitle, ItemDescription, ItemActions } from "./components/ui/item";
import { SettingsItem } from "./components/settings";
import { IconButton } from "./components/controls";
import { useCopy } from "./hooks/use-copy";
import { useConfirm } from "./components/confirm";
import { desktopApi, distributionCapabilities } from "./lib/environment";
import { errorMessage } from "./lib/error-message";
import { trackDownload } from "./lib/download-progress";
import { activityLabel, offersRestart, type UpdateActivity } from "./lib/update-status";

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
    // The interval, its retries and Check for Updates keep it current; a
    // check on every window focus would only interrupt.
    refetchOnWindowFocus: false,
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
  /** Whether Restart to Update is asking for confirmation. */
  const asking = useRef(false);
  const restart = useMutation({
    mutationKey: UPDATE_OPERATION,
    scope: UPDATE_SCOPE,
    // Installs the release the user confirmed, without checking again first,
    // as Squirrel's quitAndInstall does. The shell refuses it when a newer
    // release replaced it meanwhile.
    mutationFn: async (version: string) => {
      try {
        await desktopApi.restartToUpdate(version);
      } catch (error) {
        // The alert explains the failure. Hide the button until a check
        // confirms the release the shell still has, if any.
        void prepareAgain();
        throw error;
      }
    },
    meta: { errorTitle: "Could not install the update" },
  });

  // Only in-app installs restart to update; other installations show their
  // upgrade steps. A failed check keeps the release prepared before it.
  const ready = Boolean(info?.enabled && info.version);
  const busy: UpdateActivity = changing ? "changing" : restart.isPending ? "restarting" : checking ? "checking" : undefined;
  const restartable = offersRestart(ready, busy);
  return {
    info, ready, restartable, busy, checks, recheck, prepareAgain,
    currentVersion: installedVersion ?? info?.currentVersion,
    checkError,
    downloaded,
    channel: info?.channel,
    check: () => {
      if (!busy) checkNow();
    },
    restart: () => void (async () => {
      const version = info?.version;
      if (!restartable || !version || asking.current) return;
      // Asked before the installation starts, so the status reads
      // "Restarting to update…" only once the user confirms.
      asking.current = true;
      try {
        if (!await confirm({ title: "Restart to update?", message: `Version ${version} is ready. Protection will pause during the restart and resume only after fresh verification. In-flight requests may be interrupted.`, confirmLabel: "Restart to Update" })) return;
      } finally {
        asking.current = false;
      }
      restart.mutate(version);
    })(),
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
  const { info, ready, restartable, currentVersion, busy, checkError, downloaded } = updates;
  const activity = activityLabel(busy, downloaded);
  const label = activity ?? (!updates.checks ? "Updates are provided by the App Store"
    : checkError ? errorMessage(checkError)
    : !info ? "Update status unavailable"
    : !info.enabled && !info.systemManaged ? "Automatic updates unavailable in this build"
    : info.version ? `Version ${info.version} is available`
    : "You’re up to date");
  const manual = !busy && !ready && info?.version ? info : undefined;
  const commands = manual?.upgradeCommands ?? [];
  const instructions = commands.length ? commands.join("\n") : manual?.downloadUrl;
  return <SettingsItem>
    <ItemContent className="min-w-0">
      <ItemTitle>{productName}</ItemTitle>
      {ready && info?.releaseUrl && <ItemDescription><a className="underline" href={info.releaseUrl} target="_blank" rel="noreferrer">What’s new in {info.version}</a></ItemDescription>}
      {manual?.packageUrl ? <ItemDescription>Update with your AUR helper. <a className="underline" href={manual.packageUrl} target="_blank" rel="noreferrer">View the AUR package</a>.</ItemDescription>
        : manual && !instructions && <ItemDescription>Update it from the {productName} desktop app or its package manager.</ItemDescription>}
    </ItemContent>
    <ItemActions className="ml-auto max-w-full flex-wrap justify-end text-right">
      <span className="text-sm font-medium tabular-nums">{currentVersion ? `v${currentVersion}` : "Version unavailable"}</span>
      {(!restartable || activity) && <ItemDescription className="line-clamp-none max-w-sm text-right wrap-anywhere select-text" role="status">{label}</ItemDescription>}
      {restartable && <Button onClick={updates.restart}><RotateCw aria-hidden="true" />Restart to Update</Button>}
      {!ready && updates.checks && <Button variant="outline" size="sm" disabled={Boolean(busy)} onClick={updates.check}>Check for Updates</Button>}
      {restartable && !activity && <span role="status" className="sr-only">{label}</span>}
    </ItemActions>
    {!manual?.packageUrl && instructions && <ManualUpdate text={instructions} label={commands.length ? "Update commands" : "Download link"}
      intro={commands.length ? (desktop ? `Quit ${productName}, then run:` : "Run:") : "Extract this archive into a new directory:"} />}
  </SettingsItem>;
}

/** Commands or a link to copy, on a row of its own so they wrap only between words. */
function ManualUpdate({ text, label, intro }: { text: string; label: string; intro: string }): React.JSX.Element {
  const { copy, copying, error, isCopied, status } = useCopy();
  return <div className="grid basis-full gap-1.5">
    <p className="text-sm text-muted-foreground">{intro}</p>
    <div className="flex items-start gap-2 rounded-md bg-muted py-1 pr-1 pl-3">
      <pre className="min-w-0 flex-1 py-1 text-xs whitespace-pre-wrap wrap-break-word select-text">{text}</pre>
      <IconButton label={`Copy ${label.toLowerCase()}`} variant="ghost" size="icon-sm" disabled={copying} onClick={() => copy(label, text)}>{isCopied(text) ? <Check /> : <Copy />}</IconButton>
    </div>
    {error && <p className="text-xs text-destructive">Could not copy. {errorMessage(error)}</p>}
    {status}
  </div>;
}
