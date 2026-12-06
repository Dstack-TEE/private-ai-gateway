// Node runs `npm run test:state` on this file as is, so a value import names its file.
import { AGENTS_CHANGED_EVENT, APPEARANCE_EVENT, CLIENT_KEY_CHANGED_EVENT, LAUNCH_PREFERENCES_EVENT, SETTINGS_RESET_EVENT, STATE_EVENT } from "../../shared/contracts.generated.ts";
import type { DesktopApi, DistributionCapabilities, LoginPresentation, UiEvent, UiEventPayloads, UiMethod, UiRequests, UiResponses } from "../../shared/contracts";

/** A UI method's parameters, which a method that takes none may omit. */
export type UiParams<M extends UiMethod> = {} extends UiRequests[M] ? [params?: UiRequests[M]] : [params: UiRequests[M]];

export interface UiTransport {
  call<M extends UiMethod>(method: M, ...params: UiParams<M>): Promise<UiResponses[M]>;
  subscribe<E extends UiEvent>(event: E, listener: (payload: UiEventPayloads[E]) => void): () => void;
}

/** What the shell or the browser does itself, without a UI method. */
export type UiPlatform = Pick<DesktopApi, "showEditMenu" | "getAppVersion" | "setUpdateChannel" | "prepareUpdate" | "restartToUpdate"
  | "getCliRegistration" | "setCliRegistration" | "takeSupervisionNotice" | "stopAllAndQuit" | "onNavigate" | "onActionFailure" | "onCheckForUpdates" | "closeWindow" | "quit" | "relaunch" | "copyText"
  | "selectProfileBackup" | "saveProfileExport" | "saveDiagnosticsExport" | "requestNotificationPermission"
  | "openNotificationSettings" | "revealSettingsFile" | "openAboutLink" | "openWebUi" | "openAgentWebsite" | "openApiKeyPage" | "openOrganization" | "openTopUp"> & {
  /** Shows the page an account sign-in continues on. */
  presentAccountLogin(login: LoginPresentation): void;
};

/** The browser's web UI session: the router signs in before any page loads. */
export interface WebSession {
  /** Whether this browser has a live session; starts the event stream when it does. */
  check(): Promise<boolean>;
  /** Whether this page confirmed a session that has not ended since; asks nothing, so it never fails. */
  active(): boolean;
  /** Exchanges the web UI password for an `HttpOnly` session cookie. */
  signIn(password: string): Promise<void>;
  signOut(): Promise<void>;
  /** Called with a notice when the session ends, here or on the server. */
  onEnded(listener: (notice: string) => void): () => void;
}

/** What `#backend` provides: the Tauri shell, or the web UI's HTTP API. */
export interface Backend {
  desktopApi: DesktopApi;
  distributionCapabilities: DistributionCapabilities;
  /** Only the web UI has one. */
  session: WebSession | undefined;
  /**
   * Follows the focus of the desktop window for TanStack Query's
   * `focusManager`; a browser keeps the default, page visibility.
   */
  windowFocus: ((setFocused: (focused: boolean) => void) => () => void) | undefined;
}

export function createDesktopApi(transport: UiTransport, { presentAccountLogin, ...platform }: UiPlatform): DesktopApi {
  const call = transport.call.bind(transport);
  const subscribe = transport.subscribe.bind(transport);
  return {
    startBackendService: () => call("start_backend_service"),
    getAppearance: () => call("get_appearance"),
    setAppearance: (appearance) => call("set_appearance", { appearance }),
    onAppearanceChange: (listener) => subscribe(APPEARANCE_EVENT, listener),
    getLaunchPreferences: () => call("get_launch_preferences"),
    setLaunchPreference: (name, enabled) => call("set_launch_preference", { name, enabled }),
    onLaunchPreferencesChange: (listener) => subscribe(LAUNCH_PREFERENCES_EVENT, listener),
    getClientKey: () => call("get_client_key"),
    rotateClientKey: () => call("rotate_client_key"),
    saveLocalApiConfig: (config) => call("save_local_api_config", { config }),
    saveWebUi: (config) => call("save_web_ui", { config }),
    getWebUiPassword: () => call("get_web_ui_password"),
    rotateWebUiPassword: () => call("rotate_web_ui_password"),
    setWebUiPassword: (password) => call("set_web_ui_password", { password }),
    listListenAddresses: () => call("list_listen_addresses"),
    getNotificationSettings: () => call("get_notification_settings"),
    importProfiles: (backup) => call("import_profiles", { backup }),
    saveNotificationSettings: (config) => call("save_notification_settings", { config }),
    getState: () => call("get_state"),
    resetSettings: () => call("reset_settings"),
    onSettingsReset: (listener) => subscribe(SETTINGS_RESET_EVENT, listener),
    onStateChange: (listener) => subscribe(STATE_EVENT, listener),
    onAgentsChange: (listener) => subscribe(AGENTS_CHANGED_EVENT, listener),
    onClientKeyChange: (listener) => subscribe(CLIENT_KEY_CHANGED_EVENT, listener),
    start: (config) => call("start", { config }),
    saveConfiguration: (profile, key) => call("save_configuration", { profile, key }),
    beginAccountLogin: async (profile) => {
      const login = await call("begin_account_login", { profile });
      presentAccountLogin(login);
      return login;
    },
    pollAccountLogin: (id) => call("poll_account_login", { id }),
    saveAccountLogin: (id, profile, workspaceId, funding, overflowToCredits) => call("save_account_login", { id, profile, workspaceId, funding, overflowToCredits }),
    getAccountDetails: (profileId) => call("get_account_details", { profileId }),
    getAccountBalance: (target) => call("get_account_balance", { target }),
    cancelAccountLogin: (id) => call("cancel_account_login", { id }),
    activateProfile: (profileId) => call("activate_profile", { profileId }),
    deleteProfile: (profileId) => call("delete_profile", { profileId }),
    stop: () => call("stop"),
    queryUsage: (query) => call("query_usage", { query }),
    getUsageRecord: (recordId) => call("get_usage_record", { recordId }),
    getUsageReceipt: (recordId) => call("get_usage_receipt", { recordId }),
    getUsageRetention: () => call("get_usage_retention"),
    saveUsageRetention: (days) => call("save_usage_retention", { days }),
    listAgents: () => call("list_agents"),
    getAgentAccess: () => call("get_agent_access"),
    requestAgentAccess: () => call("request_agent_access"),
    setAgentConnection: (agentId, connect) => call("set_agent_connection", { agentId, connect }),
    agentServiceRunning: (agentId) => call("agent_service_running", { agentId }),
    stopAgentService: (agentId) => call("stop_agent_service", { agentId }),
    ...platform,
  };
}
