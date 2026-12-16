import { isWeb, signOut } from "./session";
import { Scroll, Text, View } from "nsh";
import type { JSX } from "nsh";
import { capabilities, navigate, section, state } from "./session";
import { Action } from "./ui";
import type { WebUiStatus } from "../shared/contracts";
import { serviceHost } from "../renderer/lib/format";
import { localAddressKind } from "../renderer/lib/local-api-config";
import { activeProfile, profileIsAvailable } from "../renderer/lib/protection";
import { ConfirmHost, Link, List, Notice, Row, SectionTitle } from "./settings/controls";
import { General } from "./settings/General";
import { Profiles } from "./settings/Profiles";
import { LocalApi } from "./settings/LocalApi";
import { WebUi } from "./settings/WebUi";
import { Privacy } from "./settings/Privacy";
import { Permissions } from "./settings/Permissions";
import { About, Advanced } from "./settings/Updates";

/**
 * The dialogs Settings opens, addressed by `navigate("settings", id)` as the
 * original page opened them; `profile-setup` opens the profile editor.
 */
export const SETTINGS_DIALOGS = [
  { id: "profiles", title: "Profiles" },
  { id: "local-api", title: "Local API settings" },
  { id: "web-ui", title: "Web UI settings" },
  { id: "notifications", title: "Notifications" },
  { id: "privacy", title: "Privacy verification" },
] as const;

export type SettingsDialog = (typeof SETTINGS_DIALOGS)[number]["id"];

function dialogOf(value: string): SettingsDialog | undefined {
  if (value === "profile-setup") return "profiles";
  return SETTINGS_DIALOGS.find((entry) => entry.id === value)?.id;
}

/** One scannable line, as the original Web UI row. */
function webUiSummary(status: WebUiStatus): string {
  if (!status.enabled) return "Off";
  if (!status.url) return status.error ?? "Starting…";
  const network = localAddressKind(status.listenAddress) !== "loopback";
  return `${status.listenAddress}:${status.port} · ${network ? "Network access over unencrypted HTTP" : "This device only"}`;
}

function profileSummary(): string {
  const current = state();
  const profile = activeProfile(current);
  if (!profile) return "No provider configured";
  const status = current.protection.phase === "protected" ? "Protected" : profileIsAvailable(profile, current) ? "Ready" : "Sign in or add an API key";
  return `${profile.name} · ${serviceHost(profile.remoteUrl)} · ${status}`;
}

export function Settings(): JSX.Element {
  return <View class="mx-auto w-full max-w-230">
    <Notice text={state().configFiles.error && `Settings file not applied\n${state().configFiles.error}\nThe previous settings stay in effect until the file is fixed.`} />
    <Notice tone="warning" text={state().configFiles.warnings.length ? `Check your settings\n${state().configFiles.warnings.join("\n")}` : undefined} />
    <If when={dialogOf(section()) === undefined}><ConfirmHost /></If>

    <General />

    <SectionTitle title="Connections" />
    <List>
      <Link title="Profiles" description={profileSummary()} disabled={state().protection.phase === "starting"} onPress={() => navigate("settings", "profiles")} />
      <Link title="Local API" description="Listener and client access" onPress={() => navigate("settings", "local-api")} />
      <If when={capabilities.webUi}>
        <Link title="Web UI" description={webUiSummary(state().webUi)} onPress={() => navigate("settings", "web-ui")} />
      </If>
      <If when={isWeb}>
        <Row title="This browser"><Action label="Sign Out" onPress={signOut} /></Row>
      </If>
    </List>

    <Advanced />

    <View class="mt-5"><About /></View>

    <If when={dialogOf(section())}>
      {(dialog) => <SettingsDialogFrame id={dialog()} />}
    </If>
  </View>;
}

/** A modal over the page, as the original `AppDialog`: title, body and a Done footer. */
function SettingsDialogFrame(props: { id: SettingsDialog }): JSX.Element {
  const close = () => navigate("settings");
  return <View class="absolute inset-0 z-50 items-center justify-center bg-black/10 p-4 dark:bg-black/50" role="dialog" accessibilityLabel={SETTINGS_DIALOGS.find((entry) => entry.id === props.id)?.title ?? "Settings"}>
    <View class="max-h-full w-full max-w-xl gap-4 overflow-hidden rounded-4xl bg-white p-6 shadow-xl ring-1 ring-neutral-950/5 dark:bg-neutral-900 dark:ring-white/10">
      <View class="flex-row items-center justify-between gap-2">
        <Text class="text-base font-medium text-neutral-950 dark:text-neutral-50">{SETTINGS_DIALOGS.find((entry) => entry.id === props.id)?.title ?? ""}</Text>
        <View role="button" focusable accessibilityLabel="Close" onPress={close} class="size-8 items-center justify-center rounded-4xl hover:bg-neutral-100 dark:hover:bg-neutral-800">
          <Text class="text-base text-neutral-500">✕</Text>
        </View>
      </View>
      <ConfirmHost />
      <Scroll class="min-h-0 flex-shrink">
        <If when={props.id === "profiles"}><Profiles /></If>
        <If when={props.id === "local-api"}><LocalApi /></If>
        <If when={props.id === "web-ui"}><WebUi /></If>
        <If when={props.id === "notifications"}><Permissions /></If>
        <If when={props.id === "privacy"}><Privacy /></If>
      </Scroll>
      <View class="flex-row justify-end">
        <Action label="Done" onPress={close} />
      </View>
    </View>
  </View>;
}
