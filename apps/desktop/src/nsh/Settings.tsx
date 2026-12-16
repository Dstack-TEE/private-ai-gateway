import { Text, View } from "nsh";
import type { JSX } from "nsh";
import { capabilities, navigate, section, state } from "./session";
import { ConfirmHost, Notice } from "./settings/controls";
import { AppearanceSettings, General } from "./settings/General";
import { Profiles } from "./settings/Profiles";
import { LocalApi } from "./settings/LocalApi";
import { WebUi } from "./settings/WebUi";
import { Privacy } from "./settings/Privacy";
import { Permissions } from "./settings/Permissions";
import { About, Advanced, Updates } from "./settings/Updates";

/** The Settings sections, addressed by `navigate("settings", id)`. */
export const SETTINGS_SECTIONS = [
  { id: "general", label: "General" },
  { id: "profiles", label: "Profiles" },
  { id: "appearance", label: "Appearance" },
  { id: "local-api", label: "Local API" },
  { id: "web-ui", label: "Web UI" },
  { id: "privacy", label: "Privacy" },
  { id: "permissions", label: "Permissions" },
  { id: "updates", label: "Updates" },
] as const;

export type SettingsSection = (typeof SETTINGS_SECTIONS)[number]["id"];

/** The section a `section()` value opens; tray targets such as `profile-setup` open theirs. */
function current(value: string): SettingsSection {
  if (value === "profile-setup") return "profiles";
  return SETTINGS_SECTIONS.find((entry) => entry.id === value)?.id ?? "general";
}

function visible(id: SettingsSection): boolean {
  return id !== "web-ui" || capabilities.webUi;
}

export function Settings(): JSX.Element {
  return <View class="mx-auto w-full max-w-3xl gap-4">
    <Notice text={state().configFiles.error && `Settings file not applied. The previous settings stay in effect until the file is fixed.\n${state().configFiles.error}`} />
    <Notice tone="warning" text={state().configFiles.warnings.length ? `Check your settings. Unknown keys are ignored:\n${state().configFiles.warnings.join("\n")}` : undefined} />
    <View class="flex-row flex-wrap gap-1.5" role="tablist" accessibilityLabel="Settings sections">
      <Each of={SETTINGS_SECTIONS.filter((entry) => visible(entry.id))} key={(entry) => entry.id}>
        {(entry) => <View
          role="tab"
          focusable
          accessibilityState={{ selected: current(section()) === entry().id }}
          onPress={() => navigate("settings", entry().id)}
          class={`rounded-full px-3 py-1.5 ${current(section()) === entry().id ? "bg-indigo-600" : "bg-slate-100 hover:bg-slate-200 dark:bg-slate-800 dark:hover:bg-slate-700"}`}
        >
          <Text class={`text-sm ${current(section()) === entry().id ? "font-semibold text-white" : "text-slate-700 dark:text-slate-200"}`}>{entry().label}</Text>
        </View>}
      </Each>
    </View>
    <ConfirmHost />
    <View role="tabpanel">
      <If when={current(section()) === "general"}><General /><View class="mt-6"><Advanced /></View></If>
      <If when={current(section()) === "profiles"}><Profiles /></If>
      <If when={current(section()) === "appearance"}><AppearanceSettings /></If>
      <If when={current(section()) === "local-api"}><LocalApi /></If>
      <If when={current(section()) === "web-ui" && capabilities.webUi}><WebUi /></If>
      <If when={current(section()) === "privacy"}><Privacy /></If>
      <If when={current(section()) === "permissions"}><Permissions /></If>
      <If when={current(section()) === "updates"}><Updates /><View class="mt-6"><About /></View></If>
    </View>
  </View>;
}
