import { Application, Window } from "nsh/desktop";
import { call, distribution, drainEvents } from "pap-host";
import { createDesktopApi, type Backend, type UiPlatform, type UiTransport } from "../renderer/backends/create-api";
import { UNAVAILABLE_STATE } from "../shared/contracts";
import type { UiEvent, UiEventPayloads } from "../shared/contracts";

async function invoke<T>(method: string, params: object = {}): Promise<T> {
  const result = await call(method, JSON.stringify(params));
  return JSON.parse(result);
}

type Message = { [E in UiEvent]: { event: E; payload: UiEventPayloads[E] } }[UiEvent];

function eventStream(): UiTransport["subscribe"] {
  const listeners = new Set<(message: Message) => void>();
  let running = false;
  async function next() {
    running = true;
    try {
      const messages: Message[] = JSON.parse(await drainEvents());
      for (const message of messages) {
        for (const listener of listeners) listener(message);
      }
    } catch {
      for (const listener of listeners) listener({ event: "pap://state", payload: UNAVAILABLE_STATE });
    } finally {
      running = listeners.size > 0;
      if (running) setTimeout(next, 250);
    }
  }
  return <E extends UiEvent>(event: E, listener: (payload: UiEventPayloads[E]) => void) => {
    const receive = (message: Message) => {
      if (message.event === event) listener(message.payload as UiEventPayloads[E]);
    };
    listeners.add(receive);
    if (!running) void next();
    return () => listeners.delete(receive);
  };
}

export function createBackend(): Backend {
  const subscribe = eventStream();
  const transport: UiTransport = { call: (method, ...[params]) => invoke(method, params), subscribe };
  const platform: UiPlatform = {
    getAppVersion: () => invoke("get_app_version"),
    showEditMenu: (editable) => invoke("show_edit_menu", { editable }),
    setUpdateChannel: (channel) => invoke("set_update_channel", { channel }),
    prepareUpdate: () => invoke("prepare_update"),
    restartToUpdate: (version) => invoke("restart_to_update", { version }),
    getCliRegistration: () => invoke("get_cli_registration"),
    setCliRegistration: (installed) => invoke("set_cli_registration", { installed }),
    takeSupervisionNotice: () => invoke("take_supervision_notice"),
    stopAllAndQuit: async () => {
      await invoke("stop_all_and_quit");
      Application.quit();
    },
    onNavigate: () => () => undefined,
    onActionFailure: () => () => undefined,
    onCheckForUpdates: (listener) => subscribe("pap://check-for-updates", listener),
    closeWindow: async () => Window.get("main")?.hide(),
    quit: async () => Application.quit(),
    relaunch: () => invoke("relaunch_app"),
    copyText: (text, secret = false) => invoke("copy_text", { text, secret }),
    selectProfileBackup: () => invoke("select_profile_backup"),
    saveProfileExport: () => invoke("export_profiles"),
    saveDiagnosticsExport: () => invoke("export_diagnostics"),
    requestNotificationPermission: () => invoke("request_notification_permission"),
    openNotificationSettings: () => invoke("open_notification_settings"),
    revealSettingsFile: () => invoke("reveal_settings_file"),
    openAboutLink: (target) => invoke("open_about_link", { target }),
    openWebUi: () => invoke("open_web_ui"),
    openAgentWebsite: (agentId) => invoke("open_agent_website", { agentId }),
    openApiKeyPage: (provider) => invoke("open_api_key_page", { provider }),
    presentAccountLogin: () => undefined,
    openOrganization: (organizationSlug) => invoke("open_organization", { organizationSlug }),
    openTopUp: (provider, scopeSlug) => invoke("open_top_up", { provider, scopeSlug }),
  };
  return {
    desktopApi: createDesktopApi(transport, platform),
    distributionCapabilities: JSON.parse(distribution()),
    session: undefined,
    windowFocus: undefined,
  };
}
