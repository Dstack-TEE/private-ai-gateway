import React, { useEffect, useState } from "react";
import { queryOptions, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { cliRegistrationQuery } from "../lib/queries";
import { useConfirm, useReportFailure } from "../components/confirm";
import { Check, ChevronRight, Copy, FolderOpen } from "lucide-react";
import { brand } from "../brand/brand";
import { UpdateControl, UpdateChannelControl } from "../updates";
import { Button } from "../components/ui/button";
import { AppearanceControl } from "../components/appearance";
import { ExportDiagnostics } from "../components/maintenance";
import { ItemActions, ItemContent, ItemTitle, ItemDescription } from "../components/ui/item";
import { Alert, AlertDescription, AlertTitle } from "../components/ui/alert";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "../components/ui/collapsible";
import { SettingsItem, SettingsSection, SettingsList, SettingsLink, SettingsToggle } from "../components/settings";
import type { LaunchPreference, WebUiStatus } from "../../shared/contracts";
import { desktopApi, distributionCapabilities as distribution, platform, session } from "../lib/environment";
import { parentDirectory, serviceHost } from "../lib/format";
import { localAddressKind } from "../lib/local-api-config";
import { activeProfile, profileIsAvailable } from "../lib/protection";
import { useShell } from "../lib/shell";
import { useCopy } from "../hooks/use-copy";
import { IconButton } from "../components/controls";
import { Input } from "../components/ui/input";

function UsageRetentionControl(): React.JSX.Element {
  const reportFailure = useReportFailure();
  const { data, isLoading } = useQuery({ queryKey: ["usage-retention"], queryFn: () => desktopApi.getUsageRetention() });
  const [draft, setDraft] = useState("");
  useEffect(() => { if (data !== undefined) setDraft(data === null ? "" : String(data)); }, [data]);
  const mutation = useMutation({
    mutationFn: () => {
      if (draft.trim() === "") return desktopApi.saveUsageRetention(undefined);
      const days = Number(draft);
      if (!Number.isInteger(days) || days < 1 || days > 36500) throw new Error("Enter a whole number from 1 to 36500, or leave this field empty.");
      return desktopApi.saveUsageRetention(days);
    },
    onSuccess: (next) => setDraft(next == null ? "" : String(next)),
    onError: (error) => reportFailure("Could not save usage retention", error),
  });
  const disabled = isLoading || mutation.isPending;
  return <SettingsItem>
    <ItemContent><ItemTitle>Usage history retention</ItemTitle><ItemDescription>Keep completed requests for a number of days. Leave empty to keep them indefinitely. The default is 90 days.</ItemDescription></ItemContent>
    <ItemActions><Input aria-label="Usage history retention in days" className="w-24" type="number" min="1" max="36500" placeholder="Off" value={draft} disabled={disabled} onChange={(event) => setDraft(event.target.value)} onBlur={() => mutation.mutate()} /></ItemActions>
  </SettingsItem>;
}

/** VS Code's names for showing a file in the platform's file manager. */
const REVEAL_LABEL = { macos: "Reveal in Finder", windows: "Reveal in File Explorer", linux: "Open Containing Folder" } as const;

/** The settings file, with its path to copy and, in the desktop app, to show in the file manager. */
function SettingsFile({ path }: { path: string }): React.JSX.Element {
  const reportFailure = useReportFailure();
  const { copy, isCopied, status } = useCopy((error) => reportFailure("Could not copy the path", error));
  const reveal = useMutation({ mutationFn: () => desktopApi.revealSettingsFile(), meta: { errorTitle: "Could not show the settings file" } });
  return <SettingsItem>
    <ItemContent>
      <ItemTitle>Settings file</ItemTitle>
      <ItemDescription className="select-text break-all">{path}. API keys and the web UI password are in credentials.toml beside it.</ItemDescription>
    </ItemContent>
    <ItemActions>
      <IconButton size="icon-sm" label="Copy Path" onClick={() => copy("Path", path)}>{isCopied(path) ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}</IconButton>
      {platform && <IconButton size="icon-sm" label={REVEAL_LABEL[platform]} disabled={reveal.isPending} onClick={() => reveal.mutate()}><FolderOpen aria-hidden="true" /></IconButton>}
      {status}
    </ItemActions>
  </SettingsItem>;
}

function CliRegistrationControl(): React.JSX.Element {
  const client = useQueryClient();
  const reportFailure = useReportFailure();
  const { data: registration } = useQuery(cliRegistrationQuery);
  const mutation = useMutation({
    mutationFn: (installed: boolean) => desktopApi.setCliRegistration(installed),
    onMutate: () => client.cancelQueries({ queryKey: cliRegistrationQuery.queryKey }),
    onSuccess: (next) => { client.setQueryData(cliRegistrationQuery.queryKey, next); },
    onError: (error, installed) => reportFailure(installed ? "Could not install the pap command" : "Could not remove the pap command", error),
  });
  const busy = mutation.isPending;
  const directory = registration ? parentDirectory(registration.commandPath) : undefined;
  const description = registration?.installed
      ? registration.onPath
        ? <>Installed at {directory}. This app can run <code>pap</code>; your terminal’s PATH may differ.</>
        : <>Installed at {directory}. Add this directory to your terminal’s PATH.</>
      : directory ? `Default location: ${directory}` : "Command registration is unavailable.";
  return <SettingsItem>
    <ItemContent>
      <ItemTitle><code>pap</code> command</ItemTitle>
      <ItemDescription>{description}</ItemDescription>
    </ItemContent>
    <ItemActions>
      <Button variant="outline" disabled={busy || !registration} onClick={() => { if (registration) mutation.mutate(!registration.installed); }}>
        {busy ? "Working…" : registration?.installed ? "Remove" : "Install"}
      </Button>
    </ItemActions>
  </SettingsItem>;
}

/** One scannable line, like the Local API row; the dialog holds the controls. */
function webUiSummary(status: WebUiStatus): string {
  if (!status.enabled) return "Off";
  if (!status.url) return status.error ?? "Starting…";
  const network = localAddressKind(status.listenAddress) !== "loopback";
  return `${status.listenAddress}:${status.port} · ${network ? "Network access over unencrypted HTTP" : "This device only"}`;
}

function SignOutControl({ onSignOut }: { onSignOut(): Promise<void> }): React.JSX.Element {
  const mutation = useMutation({ mutationFn: onSignOut, meta: { errorTitle: "Could not sign out" } });
  return <SettingsItem>
    <ItemContent>
      <ItemTitle>This browser</ItemTitle>
      <ItemDescription>Signing out ends this browser session. Sign in again with the web UI password.</ItemDescription>
    </ItemContent>
    <ItemActions>
      <Button variant="outline" disabled={mutation.isPending} onClick={() => mutation.mutate()}>
        {mutation.isPending ? "Signing Out…" : "Sign Out"}
      </Button>
    </ItemActions>
  </SettingsItem>;
}

const launchPreferencesQuery = queryOptions({
  queryKey: ["launch-preferences"],
  queryFn: () => desktopApi.getLaunchPreferences(),
  meta: { errorTitle: "Could not read launch preferences" },
});

function useLaunchPreferences() {
  const client = useQueryClient();
  const { queryKey } = launchPreferencesQuery;
  const { data } = useQuery(launchPreferencesQuery);
  useEffect(() => desktopApi.onLaunchPreferencesChange((next) => {
    void client.cancelQueries({ queryKey }).then(() => client.setQueryData(queryKey, next));
  }), [client, queryKey]);
  const mutation = useMutation({
    mutationFn: ({ name, enabled }: { name: LaunchPreference; enabled: boolean }) => desktopApi.setLaunchPreference(name, enabled),
    onMutate: () => client.cancelQueries({ queryKey }),
    onSuccess: (next) => { client.setQueryData(queryKey, next); },
    onError: () => { void client.invalidateQueries({ queryKey }); },
    meta: { errorTitle: "Could not change the preference" },
  });
  return {
    preferences: data,
    saving: mutation.isPending,
    change: (name: LaunchPreference, enabled: boolean) => mutation.mutate({ name, enabled }),
  };
}

export function SettingsPage(): React.JSX.Element {
  const shell = useShell();
  const { state, updates } = shell;
  const launch = useLaunchPreferences();
  const confirm = useConfirm();
  const locked = shell.applying || shell.agents.changing;
  const profile = activeProfile(state);
  const starting = state.protection.phase === "starting";
  const toggleBackgroundAtLogin = async () => {
    const enabled = !launch.preferences?.backgroundAtLogin;
    if (enabled || await confirm({
      title: "Turn off background service at login?",
      message: "Protection stops now, and managed agent configurations are restored.",
      confirmLabel: "Turn Off",
      destructive: true,
    })) launch.change("backgroundAtLogin", enabled);
  };
  return (
    <div className="mx-auto min-h-full max-w-230">
      {state.configFiles.error && <Alert variant="destructive" className="mb-5">
        <AlertTitle>Settings file not applied</AlertTitle>
        <AlertDescription className="select-text whitespace-pre-wrap font-mono text-xs">{state.configFiles.error}</AlertDescription>
        <AlertDescription>The previous settings stay in effect until the file is fixed.</AlertDescription>
      </Alert>}
      {state.configFiles.warnings.length > 0 && <Alert role="status" className="mb-5">
        <AlertTitle>Check your settings</AlertTitle>
        <AlertDescription className="select-text whitespace-pre-wrap font-mono text-xs">{state.configFiles.warnings.join("\n")}</AlertDescription>
      </Alert>}

      <SettingsSection title="General">
          {distribution.launchAtLogin && <SettingsToggle label="Open at login" description="Opens the app in the tray when you log in." checked={launch.preferences?.openAtLogin ?? false} disabled={!launch.preferences || launch.saving} onToggle={() => launch.change("openAtLogin", !launch.preferences?.openAtLogin)} />}
          {distribution.backgroundAtLogin && <SettingsToggle label="Start background service at login" description="Starts the background service when you log in and restarts it after a crash, without opening the app." checked={launch.preferences?.backgroundAtLogin ?? false} disabled={!launch.preferences || launch.saving || locked} onToggle={() => void toggleBackgroundAtLogin()} />}
          <SettingsToggle label="Protect on launch" description="Turns protection on whenever the background service starts." checked={launch.preferences?.connectOnLaunch ?? false} disabled={!launch.preferences || launch.saving} onToggle={() => launch.change("connectOnLaunch", !launch.preferences?.connectOnLaunch)} />
          <AppearanceControl />
          {distribution.notifications && <SettingsLink title="Notifications" aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "notifications" })} />}
      </SettingsSection>
      <SettingsSection title="Connections">
          <SettingsLink title="Profiles" aria-haspopup="dialog" disabled={starting} onClick={shell.openProfiles} description={profile ? `${profile.name} · ${serviceHost(profile.remoteUrl)} · ${state.protection.phase === "protected" ? "Protected" : profileIsAvailable(profile, state) ? "Ready" : "Sign in or add an API key"}` : "No provider configured"} />
          <SettingsLink title="Local API" description="Listener and client access" aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "local-api" })} />
          {distribution.webUi && <SettingsLink title="Web UI" description={webUiSummary(state.webUi)} aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "web-ui" })} />}
          {session && <SignOutControl onSignOut={session.signOut} />}
      </SettingsSection>

      <Collapsible className="mt-5 first:mt-0">
        <CollapsibleTrigger render={<Button variant="ghost" className="mb-2" />}><ChevronRight className="group-aria-expanded/button:rotate-90" size={15} aria-hidden="true" /><span>Advanced</span></CollapsibleTrigger>
        <CollapsibleContent>
          <SettingsList>
          {distribution.nativeUpdates && <UpdateChannelControl updates={updates} />}
          {distribution.cliRegistration && <CliRegistrationControl />}
          <UsageRetentionControl />
          {state.configFiles.configPath && <SettingsFile path={state.configFiles.configPath} />}
          <ExportDiagnostics />
          <SettingsLink title="Reset settings" disabled={locked} onClick={shell.resetSettings} />
          </SettingsList>
        </CollapsibleContent>
      </Collapsible>


      <SettingsSection title="About">
          <UpdateControl updates={updates} productName={brand.productName} desktop={distribution.channel !== "web"} />
          {([ ["documentation", "Documentation"], ["github", "GitHub"] ] as const).map(([target, label]) => <SettingsLink key={target} title={label} external onClick={() => shell.openAboutLink(target)} />)}
      </SettingsSection>
    </div>
  );
}
