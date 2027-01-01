// Generated from the Rust contracts by `npm run generate:contracts`. Do not edit.

/**
 * `AppState` as the management API answers and publishes it: the state and
 * the [`Protection`] it presents. Every state-returning command answers one
 * and every state event carries one, each built from its state with `From`,
 * so none can carry a presentation of another state.
 */
export type AppState = { protection: Protection,
/**
 * The backend process whose state this is (its `/api/version` instance).
 */
backendInstance?: string,
/**
 * Increases with every state the backend instance publishes, so a client
 * that receives states from events and command results keeps the newest.
 */
sequence: number, clientKeyRevision: number, clientKeyAvailable?: boolean,
/**
 * Client connection state; the backend leaves this unset. `false`
 * without an `error` while the client is still starting the backend.
 */
backendConnected?: boolean,
/**
 * Client state; the backend leaves this unset. `true` once a newer
 * backend of this installation answers: the client must restart.
 */
appOutdated?: boolean, wakeMonitorAvailable?: boolean, status: VerificationStatus,
/**
 * True while Settings is verifying a candidate configuration without
 * opening the forwarding session or turning protection on.
 */
configurationVerification: boolean,
/**
 * What the gateway is doing while `verifying`.
 */
progress?: string, remoteUrl?: string,
/**
 * The stable local endpoint agents use; present only while it is bound.
 */
proxyUrl?: string,
/**
 * Why the local endpoint could not be bound; blocks starting and connecting.
 */
endpointError?: string, identity?: ServiceIdentity, checks: Array<VerificationCheck>, activity: Array<RequestActivity>,
/**
 * Stable id and complete persisted totals for the current protection run.
 */
sessionId?: string,
/**
 * Unix seconds when this user protection session began.
 */
protectedSince?: number, reconnecting: boolean,
/**
 * The last verification reached a verdict other than VERIFIED: the
 * service answered but did not pass. `checks` and `error` say why, and a
 * retry keeps them until its own result replaces them.
 */
verificationFailed: boolean,
/**
 * User protection session, independent of the current verified transport.
 */
sessionActive: boolean, sessionUsage: UsageSummary,
/**
 * Changes only when persisted usage changes; renderer queries can depend
 * on this instead of the bounded activity preview.
 */
usageRevision: number, error?: string,
/**
 * The configuration the next start (window or tray toggle) will use.
 */
config: StartConfig, profiles: Array<ConfidentialProfile>, activeProfileId: string, localApi: ListenConfig, apiKeySaved: boolean,
/**
 * The most recently verified catalog. A stopped gateway may retain it for
 * agent projection and readiness state; the proxy still requires a live
 * verified session before forwarding.
 */
catalog?: CatalogSummary, webUi: WebUiStatus, configFiles: ConfigFiles,
/**
 * Changes whenever the agents the backend reports change.
 */
agentsRevision: number, };
/**
 * The verifier's state. `Verifying` lasts until the service identity and
 * the catalog are both in.
 */
export type VerificationStatus = "stopped" | "verifying" | "verified" | "error";
export type Protection = { phase: ProtectionPhase, title: string, tone: Tone, action: ProtectionAction, };
/**
 * What protection is doing, as the user sees it.
 */
export type ProtectionPhase = "starting" | "reconnecting" | "appUpdated" | "localApiUnavailable" | "verifyingConfiguration" | "verifying" | "verificationFailed" | "interrupted" | "profileRequired" | "notProtected" | "configurationVerified" | "apiKeyRequired" | "protected";
export type ProtectionAction = { operation: ProtectionOperation, label: string, enabled: boolean, };
/**
 * What the protection switch and the tray's protection item do.
 */
export type ProtectionOperation = "start" | "stop" | "setUpProfile";
export type Tone = "success" | "warning" | "danger" | "neutral";
export type VerificationCheck = { id: string, section: string, title: string, status: "pass" | "fail" | "skip" | "info", detail: string,
/**
 * A passed check's caveat, such as a TCB status that needs attention.
 */
warning?: string, };
export type ServiceIdentity = { teeType: string, trustLevel: string, keysetDigest: string, keysetNotAfter: number, tlsSpki?: string, source: SourceProvenance, serving: string, supportedE2eeVersions: Array<string>, };
export type SourceProvenance = { repoUrl?: string, repoCommit?: string, imageDigest?: string, };
/**
 * Why response delivery ended early. The values are stored in the usage
 * database, with revocation taking precedence when both causes are reported.
 */
export type ResponseInterruption = "clientCancelled" | "protectionRevoked";
/**
 * One request seen by the local proxy: forwarded through the verifier (with
 * its receipt verdict) or answered locally (rejected before any receipt).
 */
export type RequestActivity = { id: string, sessionId: string, method: string, path: string, model?: string, status: number, streamed: boolean, receiptId?: string, verified: boolean | null, responseInterruption?: ResponseInterruption, detail: string, at: number,
/**
 * The connected agent that sent it, when it presented a token.
 */
agent?: string,
/**
 * Whether the verifier applied its ACI policy to the body before
 * forwarding; the receipt binds those bytes, not the agent's original.
 */
localPolicyApplied?: boolean,
/**
 * Whether the receipt records a service-side rewrite of the request.
 */
rewritten?: boolean,
/**
 * False means the request was rejected by the local proxy before any
 * bytes left the device.
 */
leftDevice: boolean, inputTokens?: number, outputTokens?: number, cacheReadTokens?: number, cacheWriteTokens?: number, costUsd?: number,
/**
 * Images an image generation returned, as billed.
 */
imageCount?: number,
/**
 * Billed seconds of audio a transcription reported.
 */
audioSeconds?: number,
/**
 * Unicode scalar characters billed by speech synthesis, from the signed receipt.
 */
speechCharacters?: number, };
export type UsageSummary = { requests: number, inputTokens: number, outputTokens: number, cacheReadTokens: number, cacheWriteTokens: number, imageCount: number, audioSeconds: number, speechCharacters: number, costUsd: number, protected: number, blockedLocally: number, failedProof: number, };
export type CatalogSummary = { revision: string, fetchedAt: number, models: Array<ModelSummary>,
/**
 * Ids served by an earlier refresh that the service no longer lists.
 */
removed: Array<string>, };
export type ModelSummary = { id: string, name: string,
/**
 * The Local API paths that serve the model.
 */
supportedEndpoints?: Array<string>, contextLength?: number, maxOutputLength?: number, isTee?: boolean,
/**
 * The service marks the model uncensored.
 */
uncensored?: boolean, inputPricePerMillion?: number, outputPricePerMillion?: number, cacheReadPricePerMillion?: number, cacheWritePricePerMillion?: number,
/**
 * USD per generated image, for image models.
 */
imagePrice?: number,
/**
 * USD per second of input audio, for transcription models.
 */
audioPricePerSecond?: number,
/**
 * USD per generated speech character.
 */
speechPricePerCharacter?: number, kind: ModelKind, inputModalities: Array<string>, outputModalities: Array<string>, capabilities: Array<string>, description?: string,
/**
 * When the service retires the model, in Unix seconds.
 */
deprecationDate?: number, };
/**
 * What a model returns, and so the endpoint that calls it; derived from its
 * output modalities in the order the RedPill web catalog uses.
 */
export type ModelKind = "chat" | "image" | "transcription" | "embeddings" | "decisions" | "speech" | "rerank";
export type ServiceProvider = "phala" | "redpill" | "custom";
/**
 * A provider as the profile editor presents it.
 */
export type ServiceProviderInfo = { id: ServiceProvider, label: string, presetUrl: string | null, keyLabel: string, accountLogin: boolean, workspaces: boolean, };
export type ProfileAuth = { "kind": "apiKey" } | { "kind": "oauth", accountId: string, accountName?: string, images?: AccountImages, scope?: AccountScope, funding?: AccountFunding,
/**
 * Whether a subscription key bills the account balance beyond the plan.
 */
overflowToCredits?: boolean, };
export type AccountImages = { user: string | null, organization: string | null, };
export type AccountScope = { organizationId?: string | null, organizationSlug?: string | null, organization: string | null, workspace: string | null, workspaceSlug?: string | null, workspaceId: number | null, };
export type ConfidentialProfile = { id: string, credentialRef?: string, name: string, provider: ServiceProvider, remoteUrl: string, auth: ProfileAuth,
/**
 * Non-secret presence metadata, independent of verification history.
 */
credentialSaved: boolean, verifiedAt?: number, };
export type ConfidentialProfileInput = { id: string, name: string, provider: ServiceProvider, remoteUrl: string, };
export type AccountWorkspace = { id: number, name: string, isDefault: boolean, };
export type AccountLoginDetails = { auth: ProfileAuth, workspaces: Array<AccountWorkspace>, };
export type AccountFunding = "credits" | "subscription";
export type AccountBalance = { balanceUsd: string | null, canTopUp: boolean, organizationId: string | null, grantedUsd: string | null, scope: AccountScope, usedPercent: number | null, resetsAt: string | null, planName: string | null,
/**
 * Whether the plan has lapsed; absent when the account does not report it.
 */
subscriptionInactive?: boolean | null,
/**
 * The key's billing method as the account reports it; `None` when unknown.
 */
funding: AccountFunding | null,
/**
 * Whether the subscription key bills the balance beyond the plan, when reported.
 */
overflowToCredits: boolean | null, };
export type AccountBalanceTarget = { "kind": "login", id: string, } | { "kind": "profile", profileId: string, };
export type LoginPresentation = { id: string, url: string, userCode: string | null, };
export type StartConfig = { remoteUrl: string, };
/**
 * A TCP listener shared by the Local API and the web UI. Non-loopback
 * addresses require `allow_network_access`; see [`crate::listen::resolve`].
 */
export type ListenConfig = { listenAddress: string, allowNetworkAccess: boolean, port: number, clientHost?: string, };
/**
 * The service-hosted browser UI. It is off until the user enables it and
 * listens on loopback unless network access is explicitly allowed. Browsers
 * sign in with a generated password (`pap web-ui password show`).
 */
export type WebUiConfig = { enabled: boolean, listenAddress: string, allowNetworkAccess: boolean, port: number, clientHost?: string, };
/**
 * Listener state of the service-hosted web UI. Never carries the password, its hash or session tokens.
 */
export type WebUiStatus = { enabled: boolean, listenAddress: string, allowNetworkAccess: boolean, port: number, clientHost?: string,
/**
 * Present only while the listener is bound.
 */
url?: string, error?: string, };
/**
 * The settings files the backend reads. Never carries their contents.
 */
export type ConfigFiles = { configPath: string, credentialsPath: string,
/**
 * Why the current file contents are not in effect (the previous settings
 * stay in effect), with the file, line and column.
 */
error?: string,
/**
 * Unknown settings keys, which are ignored when the files are applied.
 */
warnings: Array<string>,
/**
 * Changes whenever applied settings change, including external edits.
 */
revision: number, };
export type ListenAddress = { address: string, name: string, };
export type Appearance = "system" | "light" | "dark";
export type UpdateChannel = "beta" | "stable";
export type Installation = "desktopApp" | "desktopPacman" | "desktopLinuxRepo" | "desktopAur" | "deb" | "rpm" | "pacman" | "linuxRepo" | "aur" | "installScript" | "windowsInstallScript" | "homebrew" | "npm" | "pnpm" | "bun" | "yarn" | "winget" | "portable";
export type UpdateNotice = { installation: Installation, channel: UpdateChannel, currentVersion: string,
/**
 * A newer release in the selected channel.
 */
version: string | null,
/**
 * Shell steps that install `version`, when the installation has them.
 */
commands: Array<string>,
/**
 * Whether the background service can run those steps for the web UI.
 */
canInstall: boolean, packageUrl?: string | null,
/**
 * Portable archive to extract into a fresh directory.
 */
downloadUrl: string | null, };
/**
 * Desktop notifications. The OS permission is managed by the desktop app.
 */
export type NotificationPreferences = { enabled: boolean, gateway: boolean, localApi: boolean, verification: boolean, };
export type LaunchPreferences = { openAtLogin: boolean, backgroundAtLogin: boolean, connectOnLaunch: boolean, };
/**
 * One of the [`LaunchPreferences`].
 */
export type LaunchPreference = "openAtLogin" | "backgroundAtLogin" | "connectOnLaunch";
/**
 * The system's permission to show this app's notifications.
 */
export type NotificationPermission = "granted" | "denied" | "notDetermined" | "unknown" | "unsupported";
export type NotificationPermissionStatus = { permission: NotificationPermission,
/**
 * Whether banner alerts are on, where the system reports it.
 */
alertsEnabled?: boolean, };
/**
 * The notification preferences and the system permission they need.
 */
export type NotificationConfiguration = { preferences: NotificationPreferences, permission: NotificationPermission,
/**
 * Whether banner alerts are on, where the system reports it.
 */
alertsEnabled?: boolean, };
/**
 * What a tray or menu item asks the main window to show or open.
 */
export type NavigationTarget = "overview" | "agents" | "usage" | "models" | "settings" | "profiles" | "profile-setup" | "confirm-stop-all" | "confirm-codex-service-stop";
/**
 * An action the tray or the menu bar started that failed, which the main
 * window reports.
 */
export type ActionFailure = { title: string, message: string, };
export type ProfileBackup = { version: number, profiles: Array<ProfileConfiguration>, };
export type ProfileConfiguration = { name: string, provider: ServiceProvider, remoteUrl: string, };
export type ImportResult = { imported: number, skipped: number, };
export type UsageQuery = { agent?: string, model?: string, sessionId?: string, since?: number, until?: number, cursor?: string, limit?: number, };
export type UsagePage = { items: Array<RequestActivity>, nextCursor: string | null, summary: UsageSummary, series: Array<UsagePoint>, modelSeries: Array<UsageModelPoint>, agents: Array<string>, models: Array<string>, };
export type UsagePoint = { day: string, requests: number, inputTokens: number, outputTokens: number, tokens: number, costUsd: number, };
export type UsageModelPoint = { day: string, model: string | null, requests: number, tokens: number, costUsd: number, };
export type AgentStatus = { id: string, name: string, configPath: string, configPathSource?: string,
/**
 * The agent's configuration folder exists; each agent creates it on
 * first run, so detection does not depend on how the CLI was installed.
 */
installed: boolean,
/**
 * The agent's configuration routes it through the Local API. A
 * connection suspended until protection resumes is recorded, not
 * connected: its own configuration is restored.
 */
connected: boolean,
/**
 * A connection record exists (whatever the config now says), including
 * a suspended one.
 */
recorded: boolean,
/**
 * The proxy would authorize this agent's token right now: recorded,
 * enabled, config readable and its routing/authentication still managed.
 */
authorized: boolean,
/**
 * Something the user must act on (removed model, incomplete disconnect).
 */
attention?: string, error?: string, repairAction?: AgentRepairAction, };
export type AgentRepairAction = "reconnect" | "disconnect";
export type AgentPreview = { agent: AgentStatus, connect: boolean, changes: Array<ConfigChange>, note: string,
/**
 * Fingerprint of the inputs the preview was computed from; `apply`
 * refuses when it no longer matches.
 */
revision: string, };
/**
 * One config field a connection changes. Sensitive fields never show their
 * values; `None` means absent.
 */
export type ConfigChange = { key: string, before: string | null, after: string | null, sensitive: boolean, };
/**
 * User choices a connection is projected with.
 */
export type ConnectOptions = {
/**
 * Optional default selected from the verified catalog. The full model
 * list is discovered natively or generated from that catalog.
 */
defaultModel?: string, };
export type AgentAccessStatus = "authorized" | "authorizationRequired" | "reauthorizationRequired";
/**
 * The desktop app's update check result for the renderer.
 */
export type UpdateInfo = { enabled: boolean, systemManaged: boolean, packageManagerChannel: boolean,
/**
 * A package page for update instructions from its owning repository.
 */
packageUrl?: string | null, currentVersion: string, channel: UpdateChannel, version: string | null,
/**
 * Steps that install `version` when a package manager or the user owns
 * the installation.
 */
upgradeCommands: Array<string>,
/**
 * Portable archive to extract into a fresh directory.
 */
downloadUrl?: string | null,
/**
 * The release page of the update the app prepared.
 */
releaseUrl?: string | null, };
/**
 * Download progress sent by the native host to the desktop UI.
 */
export type DownloadEvent = { "event": "Started", "data": { contentLength: number | null, } } | { "event": "Progress", "data": { chunkLength: number, } } | { "event": "Finished" };
/**
 * A `pap cli status|install|uninstall` result; the desktop shell reads it
 * from the CLI's JSON output.
 */
export type CommandRegistration = { executable: string, commandPath: string, installed: boolean, onPath: boolean,
/**
 * The system package owns this command and controls its removal.
 */
systemManaged: boolean, };
/**
 * The `pap` command registration the renderer shows, with the error from
 * the desktop app's automatic registration attempt, if any.
 */
export type CliRegistration = { startupError?: string, executable: string, commandPath: string, installed: boolean, onPath: boolean,
/**
 * The system package owns this command and controls its removal.
 */
systemManaged: boolean, };
export type DistributionChannel = "direct" | "macAppStore" | "web";
/**
 * What this distribution of the app may offer; the renderer hides the rest.
 */
export type DistributionCapabilities = { channel: DistributionChannel, nativeUpdates: boolean, cliRegistration: boolean, accountPortalLinks: boolean, sandboxHomeAccess: boolean, launchAtLogin: boolean, backgroundAtLogin: boolean, notifications: boolean, webUi: boolean, };
/**
 * `GET /api/bootstrap` on the web UI; it also tells whether this browser has
 * a session.
 */
export type WebBootstrap = { version: string, };
/**
 * A project resource Settings, the Help menu and the tray link to. The
 * renderer receives the URLs as generated constants.
 */
export type AboutLink = "documentation" | "github" | "aci";
/** The parameters each UI method takes (`ui_api::Method`). */
export type UiRequests = {
  get_state: Record<string, never>;
  start: { config: StartConfig, };
  stop: Record<string, never>;
  activate_profile: { profileId: string, };
  delete_profile: { profileId: string, };
  save_configuration: { profile: ConfidentialProfileInput, key?: string, };
  begin_account_login: { profile: ConfidentialProfileInput, };
  poll_account_login: { id: string, };
  get_account_details: { profileId: string, };
  get_account_balance: { target: AccountBalanceTarget, };
  cancel_account_login: { id: string, };
  get_client_key: Record<string, never>;
  rotate_client_key: Record<string, never>;
  save_local_api_config: { config: ListenConfig, };
  save_web_ui: { config: WebUiConfig, };
  get_web_ui_password: Record<string, never>;
  rotate_web_ui_password: Record<string, never>;
  set_web_ui_password: { password: string, };
  import_profiles: { backup: ProfileBackup, };
  export_profiles_content: Record<string, never>;
  export_diagnostics_content: Record<string, never>;
  query_usage: { query: UsageQuery, };
  get_usage_record: { recordId: string, };
  get_usage_receipt: { recordId: string, };
  list_agents: Record<string, never>;
  set_agent_connection: { agentId: string, connect: boolean, };
  agent_service_running: { agentId: string, };
  stop_agent_service: { agentId: string, };
  start_backend_service: Record<string, never>;
  save_account_login: { id: string, profile: ConfidentialProfileInput, workspaceId?: number, funding?: AccountFunding, overflowToCredits?: boolean, };
  get_organization_url: { organizationSlug: string, };
  get_top_up_url: { provider: ServiceProvider, scopeSlug?: string, };
  list_listen_addresses: Record<string, never>;
  get_agent_access: Record<string, never>;
  request_agent_access: Record<string, never>;
  get_appearance: Record<string, never>;
  set_appearance: { appearance: Appearance, };
  get_launch_preferences: Record<string, never>;
  set_launch_preference: { name: LaunchPreference, enabled: boolean, };
  get_notification_settings: Record<string, never>;
  save_notification_settings: { config: NotificationPreferences, };
  reset_settings: Record<string, never>;
  get_update_notice: Record<string, never>;
  install_update: Record<symbol, never>;
};
/** The result each UI method answers. */
export type UiResponses = {
  get_state: AppState;
  start: AppState;
  stop: AppState;
  activate_profile: AppState;
  delete_profile: AppState;
  save_configuration: AppState;
  begin_account_login: LoginPresentation;
  poll_account_login: AccountLoginDetails | null;
  get_account_details: AccountLoginDetails;
  get_account_balance: AccountBalance | null;
  cancel_account_login: void;
  get_client_key: string;
  rotate_client_key: string;
  save_local_api_config: AppState;
  save_web_ui: AppState;
  get_web_ui_password: string | null;
  rotate_web_ui_password: string;
  set_web_ui_password: AppState;
  import_profiles: ImportResult;
  export_profiles_content: string;
  export_diagnostics_content: string;
  query_usage: UsagePage;
  get_usage_record: RequestActivity;
  get_usage_receipt: string | null;
  list_agents: Array<AgentStatus>;
  set_agent_connection: AgentStatus;
  agent_service_running: boolean;
  stop_agent_service: void;
  start_backend_service: AppState;
  save_account_login: AppState;
  get_organization_url: string;
  get_top_up_url: string;
  list_listen_addresses: Array<ListenAddress>;
  get_agent_access: AgentAccessStatus;
  request_agent_access: AgentAccessStatus;
  get_appearance: Appearance;
  set_appearance: void;
  get_launch_preferences: LaunchPreferences;
  set_launch_preference: LaunchPreferences;
  get_notification_settings: NotificationConfiguration;
  save_notification_settings: void;
  reset_settings: AppState;
  get_update_notice: UpdateNotice;
  install_update: void;
};
/** A method the shared UI API accepts. */
export type UiMethod = keyof UiRequests;
export const APPEARANCE_EVENT = "pap://appearance";
export const LAUNCH_PREFERENCES_EVENT = "pap://launch-preferences";
export const SETTINGS_RESET_EVENT = "pap://settings-reset";
export const STATE_EVENT = "pap://state";
export const CLIENT_KEY_CHANGED_EVENT = "pap://client-key-changed";
export const AGENTS_CHANGED_EVENT = "pap://agents-changed";
export const NAVIGATE_EVENT = "pap://navigate";
export const ACTION_FAILURE_EVENT = "pap://action-failure";
export const CHECK_FOR_UPDATES_EVENT = "pap://check-for-updates";
/** The payload each event carries. */
export type UiEventPayloads = { "pap://appearance": Appearance, "pap://launch-preferences": LaunchPreferences, "pap://settings-reset": null, "pap://state": AppState, "pap://client-key-changed": boolean, "pap://agents-changed": null, "pap://navigate": null, "pap://action-failure": null, "pap://check-for-updates": null };
export type UiEvent = keyof UiEventPayloads;
export const ABOUT_LINKS: Record<AboutLink, string> = {"documentation":"https://github.com/Dstack-TEE/private-ai-gateway/blob/main/docs/quickstart.md","github":"https://github.com/Dstack-TEE/private-ai-gateway","aci":"https://github.com/Dstack-TEE/private-ai-gateway/blob/main/docs/attested-confidential-inference.md"};
export const AGENTS: ReadonlyArray<{ id: string, name: string, website: string }> = [{"id":"claude-code","name":"Claude Code","website":"https://code.claude.com"},{"id":"codex","name":"Codex","website":"https://developers.openai.com/codex/cli/"},{"id":"dsh","name":"DeepSeek Harness","website":"https://deepseek-harness.github.io/deepseek-harness/"},{"id":"hermes","name":"Hermes Agent","website":"https://hermes-agent.nousresearch.com"},{"id":"pi","name":"Pi","website":"https://pi.dev"},{"id":"oh-my-pi","name":"Oh My Pi","website":"https://omp.sh"},{"id":"opencode","name":"OpenCode","website":"https://opencode.ai"},{"id":"openclaw","name":"OpenClaw","website":"https://openclaw.ai"}];
export const API_KEY_PAGES: Partial<Record<ServiceProvider, string>> = {"phala":"https://cloud.phala.com/dashboard","redpill":"https://www.redpill.ai/dashboard"};
export const SERVICE_PROVIDERS: Readonly<Record<ServiceProvider, ServiceProviderInfo>> = {"phala":{"id":"phala","label":"Phala","presetUrl":"https://rapid.inference.phala.com","keyLabel":"Phala API key","accountLogin":true,"workspaces":false},"redpill":{"id":"redpill","label":"RedPill","presetUrl":"https://rapid.api.redpill.ai","keyLabel":"RedPill API key","accountLogin":true,"workspaces":true},"custom":{"id":"custom","label":"Custom","presetUrl":null,"keyLabel":"API key","accountLogin":false,"workspaces":false}};
export const DEFAULT_SERVICE_PROVIDER: ServiceProvider = "redpill";
export const BYLINE: string = "by dstack TEE";
export const LOADING_STATE: AppState = {"sequence":0,"clientKeyRevision":0,"backendConnected":false,"status":"stopped","configurationVerification":false,"checks":[],"activity":[],"reconnecting":false,"verificationFailed":false,"sessionActive":false,"sessionUsage":{"requests":0,"inputTokens":0,"outputTokens":0,"cacheReadTokens":0,"cacheWriteTokens":0,"imageCount":0,"audioSeconds":0,"speechCharacters":0,"costUsd":0.0,"protected":0,"blockedLocally":0,"failedProof":0},"usageRevision":0,"config":{"remoteUrl":"https://rapid.api.redpill.ai"},"profiles":[],"activeProfileId":"","localApi":{"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4180},"apiKeySaved":false,"webUi":{"enabled":false,"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4182},"configFiles":{"configPath":"","credentialsPath":"","warnings":[],"revision":0},"agentsRevision":0,"protection":{"phase":"starting","title":"Starting…","tone":"neutral","action":{"operation":"setUpProfile","label":"Add Profile…","enabled":false}}};
export const UNAVAILABLE_STATE: AppState = {"sequence":0,"clientKeyRevision":0,"backendConnected":false,"status":"error","configurationVerification":false,"endpointError":"The background service stopped.","checks":[],"activity":[],"reconnecting":false,"verificationFailed":false,"sessionActive":false,"sessionUsage":{"requests":0,"inputTokens":0,"outputTokens":0,"cacheReadTokens":0,"cacheWriteTokens":0,"imageCount":0,"audioSeconds":0,"speechCharacters":0,"costUsd":0.0,"protected":0,"blockedLocally":0,"failedProof":0},"usageRevision":0,"error":"The background service is unavailable.","config":{"remoteUrl":"https://rapid.api.redpill.ai"},"profiles":[],"activeProfileId":"","localApi":{"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4180},"apiKeySaved":false,"webUi":{"enabled":false,"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4182},"configFiles":{"configPath":"","credentialsPath":"","warnings":[],"revision":0},"agentsRevision":0,"protection":{"phase":"localApiUnavailable","title":"Background service stopped","tone":"danger","action":{"operation":"setUpProfile","label":"Add Profile…","enabled":false}}};
export const WEB_UI_PASSWORD_MIN_LENGTH: number = 12;
export const WEB_DISTRIBUTION: DistributionCapabilities = {"channel":"web","nativeUpdates":false,"cliRegistration":false,"accountPortalLinks":true,"sandboxHomeAccess":false,"launchAtLogin":false,"backgroundAtLogin":false,"notifications":false,"webUi":true};
export const DEFAULT_LOCAL_API_CONFIG: ListenConfig = {"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4180};
export const DEFAULT_WEB_UI_CONFIG: WebUiConfig = {"enabled":false,"listenAddress":"127.0.0.1","allowNetworkAccess":false,"port":4182};
