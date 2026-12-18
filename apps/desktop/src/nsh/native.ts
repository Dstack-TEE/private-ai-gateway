import { UrlScheme } from "nsh";
import { Application, Window } from "nsh/desktop";
import { AuthoredError } from "../shared/lib/error-message";
let PapHost: typeof import("pap-host").PapHost;
import { createDesktopApi, type Backend, type UiPlatform, type UiTransport } from "../shared/backends/create-api";
import { UNAVAILABLE_STATE } from "../shared/contracts";
import type { DownloadEvent, UiEvent, UiEventPayloads } from "../shared/contracts";

async function invoke<T>(method: string, params: object = {}): Promise<T> {
  const reply: { result: T } | { error: { message: string } } = JSON.parse(await PapHost.call(method, JSON.stringify(params)));
  if ("error" in reply) throw new AuthoredError(reply.error.message);
  return reply.result;
}

const OAUTH_RETURN = "org.dstack.private-ai-proxy://oauth/return";

type Message = { [E in UiEvent]: { event: E; payload: UiEventPayloads[E] } }[UiEvent];

function eventStream(onProgress: (event: DownloadEvent) => void): UiTransport["subscribe"] {
  const listeners = new Set<(message: Message) => void>();
  let running = false;
  async function next() {
    running = true;
    try {
      // The app root is an invisible host. Only the workspace window owns focus.
      const background = Window.get("main")?.state()?.focused === false;
      const messages: (Message | { event: "pap://download"; payload: DownloadEvent })[] = JSON.parse(await PapHost.drainEvents(background));
      for (const message of messages) {
        if (message.event === "pap://download") onProgress(message.payload);
        else for (const listener of listeners) listener(message);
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

export async function createBackend(): Promise<Backend> {
  PapHost = (await import("pap-host")).PapHost;
  let download: ((event: DownloadEvent) => void) | undefined;
  async function closeWindow() {
    const tray = await invoke<boolean>("tray_available");
    const main = Window.get("main");
    if (tray) main?.hide();
    else main?.minimize();
  }
  if (await invoke<boolean>("started_at_login")) await closeWindow();
  // Returning from the browser sign-in brings the window back; other links only reach the host.
  const stopOpen = UrlScheme.on("open", ({ url }) => {
    if (url === OAUTH_RETURN) Window.get("main")?.focus();
  });
  // A quit by the system or the Quit role gets the host's bounded cleanup (NSH allows it 200 ms).
  const stopQuit = Application.on("quit", () => invoke<void>("prepare_exit").catch(() => undefined));
  const subscribe = eventStream((event) => download?.(event));
  const transport: UiTransport = { call: (method, ...[params]) => invoke(method, params), subscribe };
  const platform: UiPlatform = {
    getAppVersion: () => invoke("get_app_version"),
    setUpdateChannel: (channel) => invoke("set_update_channel", { channel }),
    prepareUpdate: async (onDownload) => {
      download = onDownload;
      try {
        return await invoke("prepare_update");
      } finally {
        download = undefined;
      }
    },
    restartToUpdate: (version) => invoke("restart_to_update", { version }),
    getCliRegistration: () => invoke("get_cli_registration"),
    setCliRegistration: (installed) => invoke("set_cli_registration", { installed }),
    takeSupervisionNotice: () => invoke("take_supervision_notice"),
    // The host exits once the background service has stopped.
    stopAllAndQuit: () => invoke("stop_all_and_quit"),
    closeWindow,
    // The app's own Quit lets the host finish its full cleanup before it exits.
    quit: () => invoke("quit_app"),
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
    distributionCapabilities: JSON.parse(PapHost.distribution()),
    session: undefined,
    dispose() {
      stopOpen();
      stopQuit();
    },
  };
}
