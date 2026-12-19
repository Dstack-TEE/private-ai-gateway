import { lifecycle, resource, signal, View } from "nsh";
import type { JSX } from "nsh";
import { api, capabilities, refresh, report } from "../session";
import { Button } from "../ui";
import { AuthoredError } from "../../shared/lib/error-message";
import type { AgentAccessStatus, NotificationConfiguration, NotificationPreferences } from "../../shared/contracts";
import { failure, Notice, operation, Row, Toggle } from "./controls";

const NOTIFICATION_KINDS: ReadonlyArray<readonly [Exclude<keyof NotificationPreferences, "enabled">, string, string]> = [
  ["gateway", "Protection problems", "Protection, connection and agent configuration errors."],
  ["localApi", "Local API problems", "The local listener becomes unavailable."],
  ["verification", "Response verification failures", "A response fails receipt verification."],
];

function permissionNotice(config: NotificationConfiguration | undefined): string | undefined {
  if (!config?.preferences.enabled || (config.permission === "granted" && config.alertsEnabled !== false)) return undefined;
  switch (config.permission) {
    case "granted": return "Notifications are allowed, but banner alerts are disabled in system settings.";
    case "denied": return "Notifications are disabled in system settings.";
    case "notDetermined": return "System permission is needed to show notifications.";
    default: return "System notification permission could not be confirmed. Check your desktop notification settings.";
  }
}

/**
 * Notification preferences with the system permission they need, and on the
 * sandboxed build, access to Home for agent configurations.
 */
export function Permissions(): JSX.Element {
  return <View>
    <If when={capabilities.notifications}><Notifications /></If>
    <If when={capabilities.sandboxHomeAccess}><HomeAccess /></If>
    <If when={!capabilities.notifications && !capabilities.sandboxHomeAccess}>
      <Notice tone="neutral" text={"This version of the app needs no system permissions. Agent configurations are managed by the background service."} />
    </If>
  </View>;
}

function Notifications(): JSX.Element {
  // The user can change permission in system settings while this sheet stays open.
  const config = resource(() => lifecycle() === "active", () => api.getNotificationSettings());
  const saving = operation();
  const busy = () => saving.busy() || config.loading();
  // The shell asks for the system permission when notifications are turned on.
  const change = (key: keyof NotificationPreferences, enabled: boolean) => saving.run(async () => {
    const current = config();
    if (!current) return;
    try {
      await api.saveNotificationSettings({ ...current.preferences, [key]: enabled });
      if (key === "enabled" && enabled && current.permission === "notDetermined") {
        await api.requestNotificationPermission().catch(() => {
          throw new AuthoredError("Notifications are enabled in this app, but system permission could not be requested.");
        });
      }
    } finally {
      config.refetch();
    }
  });
  const permissionAction = () => saving.run(async () => {
    try {
      if (config()?.permission === "notDetermined") await api.requestNotificationPermission();
      else await api.openNotificationSettings();
    } finally {
      config.refetch();
    }
  });
  return <View>
    <Notice tone="warning" text={permissionNotice(config())} />
    <If when={Boolean(permissionNotice(config())) && config()?.permission !== "unsupported"}>
      <View class="mb-2 flex-row justify-end">
        <Button label={config()?.permission === "notDetermined" ? "Allow Notifications" : "Open System Settings"} disabled={busy()} onPress={() => void permissionAction()} />
      </View>
    </If>
    <View>
      <Toggle title="Allow notifications" checked={config()?.preferences.enabled ?? false} disabled={!config() || busy()} onToggle={() => void change("enabled", !config()?.preferences.enabled)} />
      <Each of={NOTIFICATION_KINDS} key={(kind) => kind[0]}>
        {(kind) => <Toggle title={kind()[1]} description={kind()[2]} checked={config()?.preferences[kind()[0]] ?? false} disabled={!config()?.preferences.enabled || busy()} onToggle={() => void change(kind()[0], !config()?.preferences[kind()[0]])} />}
      </Each>
    </View>
    <Notice text={saving.error()} />
    <If when={config.error()}>
      {(error) => <View class="items-start">
        <Notice text={failure("Could not read notification settings.", error())} />
        <Button label="Retry" disabled={busy()} onPress={config.refetch} />
      </View>}
    </If>
  </View>;
}

/** The App Store build reads agent configurations in Home only once the user grants access. */
function HomeAccess(): JSX.Element {
  const status = signal<AgentAccessStatus | undefined>(undefined);
  const requesting = operation();
  void api.getAgentAccess().then((next) => status.set(next), report);
  const describe = (value: AgentAccessStatus | undefined) => value === "authorized" ? "Allowed. Installed agents are detected and the connections you choose are managed."
    : value === "reauthorizationRequired" ? "Access was lost. Allow it again to manage agent connections."
    : "Allow it to detect installed agents and manage the connections you choose. Workspace files are not read.";
  return <View>
    <Row title="Home folder access" description={describe(status())}>
      <If when={status() !== undefined && status() !== "authorized"}>
        <Button label={requesting.busy() ? "Waiting…" : status() === "reauthorizationRequired" ? "Re-enable" : "Enable"} variant="primary" loading={requesting.busy()} disabled={requesting.busy()} onPress={() => void requesting.run(async () => {
          status.set(await api.requestAgentAccess());
          await refresh();
        })} />
      </If>
    </Row>
    <Notice text={requesting.error() && `Could not request access. ${requesting.error()}`} />
  </View>;
}
