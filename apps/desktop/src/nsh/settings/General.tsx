import { cleanup, signal, View } from "nsh";
import type { JSX } from "nsh";
import { api, capabilities, report } from "../session";
import type { Appearance, LaunchPreference, LaunchPreferences } from "../../shared/contracts";
import { Choice, confirm, List, Notice, operation, Row, SectionTitle, Toggle } from "./controls";

/** Launch at login, background service and protect on launch. */
export function General(): JSX.Element {
  const preferences = signal<LaunchPreferences | undefined>(undefined);
  const saving = operation();
  void api.getLaunchPreferences().then((next) => preferences.set(next), report);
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
  const unavailable = () => !preferences() || saving.busy();

  return <View>
    <SectionTitle title="General" />
    <List>
      <If when={capabilities.launchAtLogin}>
        <Toggle title="Open at login" description="Opens the app in the menu bar or tray when you log in." checked={preferences()?.openAtLogin ?? false} disabled={unavailable()} onToggle={() => void change("openAtLogin", !preferences()?.openAtLogin)} />
      </If>
      <If when={capabilities.backgroundAtLogin}>
        <Toggle title="Start background service at login" description="Starts the background service when you log in and restarts it after a crash, without opening the app." checked={preferences()?.backgroundAtLogin ?? false} disabled={unavailable()} onToggle={() => void toggleBackground()} />
      </If>
      <Toggle title="Protect on launch" description="Turns protection on whenever the background service starts." checked={preferences()?.connectOnLaunch ?? false} disabled={unavailable()} onToggle={() => void change("connectOnLaunch", !preferences()?.connectOnLaunch)} />
    </List>
    <Notice text={saving.error() && `Could not change the preference. ${saving.error()}`} />
  </View>;
}

const APPEARANCES: ReadonlyArray<{ value: Appearance; label: string }> = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

/** The saved appearance; the shell applies it to the window natively. */
export function AppearanceSettings(): JSX.Element {
  const appearance = signal<Appearance | undefined>(undefined);
  const saving = operation();
  void api.getAppearance().then((next) => appearance.set(next), report);
  cleanup(api.onAppearanceChange((next) => appearance.set(next)));
  return <View>
    <SectionTitle title="Appearance" />
    <List>
      <Row title="Theme" description="Follow the system, or always use light or dark.">
        <Choice label="Theme" value={appearance()} options={APPEARANCES} disabled={!appearance() || saving.busy()} onChange={(next) => void saving.run(async () => {
          await api.setAppearance(next);
          appearance.set(next);
        })} />
      </Row>
    </List>
    <Notice text={saving.error() && `Could not change the appearance. ${saving.error()}`} />
  </View>;
}
