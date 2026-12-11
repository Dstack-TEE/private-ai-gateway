import { getVersion } from "@tauri-apps/api/app";
import { Channel, invoke as tauriInvoke, type InvokeArgs } from "@tauri-apps/api/core";
import type { UnlistenFn } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";

import { ACTION_FAILURE_EVENT, CHECK_FOR_UPDATES_EVENT, NAVIGATE_EVENT, type ActionFailure, type DesktopApi, type DownloadEvent, type DistributionCapabilities, type NavigationTarget, type UiEvent, type UiEventPayloads } from "../../shared/contracts";
import { createDesktopApi, type Backend, type UiPlatform, type UiTransport } from "./create-api";
import { AuthoredError } from "../lib/error-message";

declare global {
  interface Window {
    __PAP_DISTRIBUTION__?: DistributionCapabilities;
  }
}

/**
 * Commands reject with the serialized API error `{code, message}`, whose
 * message is authored; Tauri's own failures, such as invalid arguments,
 * reject with plain text.
 */
async function invoke<T>(command: string, args?: InvokeArgs): Promise<T> {
  try {
    return await tauriInvoke<T>(command, args);
  } catch (error) {
    if (error && typeof error === "object" && "message" in error && typeof error.message === "string") {
      throw new AuthoredError(error.message);
    }
    throw error instanceof Error ? error : new Error(String(error));
  }
}

const transport: UiTransport = {
  call: (method, ...[params]) => invoke(method, params ?? {}),
  subscribe,
};

const platform: UiPlatform = {
  showEditMenu: (editable) => invoke("show_edit_menu", { editable }),
  getAppVersion: getVersion,
  setUpdateChannel: (channel) => invoke("set_update_channel", { channel }),
  prepareUpdate: (onDownload) => {
    const onEvent = new Channel<DownloadEvent>();
    if (onDownload) onEvent.onmessage = onDownload;
    return invoke("prepare_update", { onEvent });
  },
  restartToUpdate: (version) => invoke("restart_to_update", { version }),
  getCliRegistration: () => invoke("get_cli_registration"),
  setCliRegistration: (installed) => invoke("set_cli_registration", { installed }),
  takeSupervisionNotice: () => invoke("take_supervision_notice"),
  stopAllAndQuit: () => invoke("stop_all_and_quit"),
  onNavigate,
  onActionFailure,
  onCheckForUpdates: (listener) => subscribe(CHECK_FOR_UPDATES_EVENT, listener),
  // Goes through the window's close request, which hides it to the tray.
  closeWindow: () => getCurrentWebviewWindow().close(),
  quit: () => invoke("quit_app"),
  relaunch: () => invoke("relaunch_app"),
  copyText: (text, secret) => invoke("copy_text", { text, secret }),
  // The shell shows the system file panels and reads or writes the chosen file.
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

const appWindow = getCurrentWebviewWindow();

function subscribe<E extends UiEvent>(event: E, listener: (payload: UiEventPayloads[E]) => void): () => void {
  return listening((active) => appWindow.listen<UiEventPayloads[E]>(event, ({ payload }) => {
    if (active()) listener(payload);
  }));
}

/**
 * The shell keeps a tray or menu request until the window takes it, and the
 * event says there is one. Taking it once listening also gets a request made
 * while the app was starting, before anything listened.
 */
function onNavigate(listener: Parameters<DesktopApi["onNavigate"]>[0]): () => void {
  return listening(async (active) => {
    const take = () => {
      if (!active()) return;
      invoke<NavigationTarget | null>("take_navigation").then((target) => {
        if (target && active()) listener(target);
      }, reportError);
    };
    const unlisten = await appWindow.listen(NAVIGATE_EVENT, take);
    take();
    return unlisten;
  });
}

/** Failures of tray and menu actions wait in the shell, as navigation requests do. */
function onActionFailure(listener: Parameters<DesktopApi["onActionFailure"]>[0]): () => void {
  return listening(async (active) => {
    const take = () => {
      if (!active()) return;
      invoke<ActionFailure[]>("take_action_failures").then((failures) => {
        if (active()) failures.forEach(listener);
      }, reportError);
    };
    const unlisten = await appWindow.listen(ACTION_FAILURE_EVENT, take);
    take();
    return unlisten;
  });
}

function windowFocus(setFocused: (focused: boolean) => void): () => void {
  return listening((active) => appWindow.onFocusChanged(({ payload }) => {
    if (active()) setFocused(payload);
  }));
}

/** Tauri adds a listener asynchronously; one it could not add is reported. */
function listening(add: (active: () => boolean) => Promise<UnlistenFn>): () => void {
  let disposed = false;
  let unlisten: UnlistenFn | undefined;
  add(() => !disposed).then((next) => {
    if (disposed) next();
    else unlisten = next;
  }, reportError);
  return () => {
    disposed = true;
    unlisten?.();
  };
}

export function createBackend(): Backend {
  const distributionCapabilities = window.__PAP_DISTRIBUTION__;
  delete window.__PAP_DISTRIBUTION__;
  if (!distributionCapabilities) throw new Error("Distribution capabilities were not initialized");
  return {
    desktopApi: createDesktopApi(transport, platform),
    distributionCapabilities,
    session: undefined,
    windowFocus,
  };
}
