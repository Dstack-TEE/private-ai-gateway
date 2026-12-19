import { cleanup, effect, signal, View } from "nsh";
import type { JSX } from "nsh";
import { api, appearance, backendConnected, capabilities, report, resettingSettings, saveAppearance, setPanel } from "../session";
import { agentsView } from "../pages/agents";
import type { Appearance, LaunchPreference, LaunchPreferences } from "../../shared/contracts";
import { icons, Segmented, type IconSource } from "../ui";
import { confirm, Link, List, Notice, operation, Row, SectionTitle, Toggle } from "./controls";

/** Launch at login, background service and protect on launch. */
export function General(): JSX.Element {
  const preferences = signal<LaunchPreferences | undefined>(undefined);
  const saving = operation();
  effect(() => {
    if (!backendConnected()) {
      preferences.set(undefined);
      return;
    }
    let active = true;
    void api.getLaunchPreferences().then((next) => {
      if (active) preferences.update((current) => current ?? next);
    }, (error) => { if (active) report(error); });
    return () => { active = false; };
  });
  // The tray, the CLI and another window may change them too.
  cleanup(api.onLaunchPreferencesChange((next) => preferences.set(next)));

  const change = (name: LaunchPreference, enabled: boolean) => saving.run(async () => {
    preferences.set(await api.setLaunchPreference(name, enabled));
  });
  const toggleBackground = async () => {
    const enabled = !preferences()?.backgroundAtLogin;
    if (enabled || await confirm({
      title: "Turn off background service at login?",
      message: "Protection stops now, and managed agent configurations are restored.",
      confirmLabel: "Turn Off",
      destructive: true,
    })) await change("backgroundAtLogin", enabled);
  };
  const unavailable = () => !preferences() || saving.busy() || resettingSettings();

  return <View>
    <SectionTitle title="General" />
    <List>
      <If when={capabilities.launchAtLogin}>
        <Toggle title="Open at login" description="Opens the app in the menu bar or tray when you log in." checked={preferences()?.openAtLogin ?? false} disabled={unavailable()} onToggle={() => void change("openAtLogin", !preferences()?.openAtLogin)} />
      </If>
      <If when={capabilities.backgroundAtLogin}>
        <Toggle title="Start background service at login" description="Starts the background service when you log in and restarts it after a crash, without opening the app." checked={preferences()?.backgroundAtLogin ?? false} disabled={unavailable() || agentsView.changing()} onToggle={() => void toggleBackground()} />
      </If>
      <Toggle title="Protect on launch" description="Turns protection on whenever the background service starts." checked={preferences()?.connectOnLaunch ?? false} disabled={unavailable()} onToggle={() => void change("connectOnLaunch", !preferences()?.connectOnLaunch)} />
      <AppearanceRow />
      <If when={capabilities.notifications}>
        <Link title="Notifications" onPress={() => setPanel("notifications")} />
      </If>
    </List>
    <Notice text={saving.error() && `Could not change the preference. ${saving.error()}`} />
  </View>;
}

/** The original's Monitor, Sun and Moon toggles. */
const APPEARANCES: ReadonlyArray<{ value: Appearance; label: string; icon: IconSource }> = [
  { value: "system", label: "System", icon: icons.monitor },
  { value: "light", label: "Light", icon: icons.sun },
  { value: "dark", label: "Dark", icon: icons.moon },
];

/** The saved appearance as icon toggles; the shell applies it to the window natively. */
function AppearanceRow(): JSX.Element {
  const saving = operation();
  return <>
    <Row title="Appearance">
      <Segmented iconOnly label="Appearance" value={appearance()} options={APPEARANCES} disabled={!backendConnected() || resettingSettings() || saving.busy()}
        onChange={(next) => void saving.run(() => saveAppearance(next))} />
    </Row>
    <Notice text={saving.error() && `Could not change the appearance. ${saving.error()}`} />
  </>;
}
