import { appInfo, Clipboard } from "nsh";
import { openAllowed } from "./web-links";
import {
  ABOUT_LINKS,
  AGENTS,
  API_KEY_PAGES,
  SERVICE_PROVIDERS,
  STATE_EVENT,
  UNAVAILABLE_STATE,
  WEB_DISTRIBUTION,
  type AppState,
  type ProfileBackup,
  type UiEvent,
  type UiEventPayloads,
  type UiMethod,
  type UiResponses,
  type UpdateInfo,
  type WebBootstrap,
} from "../shared/contracts";
import { createDesktopApi, type Backend, type UiParams, type UiPlatform, type UiTransport, type WebSession } from "../shared/backends/create-api";
import { shouldReload } from "../shared/lib/build-version";
import { AuthoredError, SessionEndedError } from "../shared/lib/error-message";

const sessionEnded = "Your web UI session ended. Sign in again.";
const signedOut = "You signed out. Sign in again to continue.";
/** Dispatches each event of the stream as a `MessageEvent` of its name. */
const listeners = new EventTarget();
const endListeners = new Set<(notice: string) => void>();
let events: EventSource | undefined;
/** A session was confirmed and has not ended since, so its end is announced once. */
let signedIn = false;
let sessionId = 0;

export function createBackend(): Backend {
  const transport: UiTransport = { call: rpc, subscribe };
  const session: WebSession = {
    check,
    active: () => signedIn,
    signIn,
    signOut,
    onEnded: (listener) => {
      endListeners.add(listener);
      return () => endListeners.delete(listener);
    },
  };
  return {
    desktopApi: createDesktopApi(transport, platform),
    distributionCapabilities: WEB_DISTRIBUTION,
    session,
    dispose() {
      events?.close();
      events = undefined;
      signedIn = false;
      sessionId++;
    },
  };
}

const unavailable = async (): Promise<never> => {
  throw new AuthoredError("This is only available in the desktop app");
};

const platform: UiPlatform = {
  getAppVersion: async () => (await request<WebBootstrap>("/api/bootstrap")).version,
  setUpdateChannel: async (channel) => channel,
  // The backend's own installation owns updates; the browser announces them and may start one.
  prepareUpdate: async (): Promise<UpdateInfo> => {
    const notice = await rpc("get_update_notice");
    return {
      enabled: notice.canInstall,
      systemManaged: true,
      packageManagerChannel: notice.installation === "linuxRepo" || notice.installation === "desktopLinuxRepo",
      packageUrl: notice.packageUrl,
      currentVersion: notice.currentVersion,
      channel: notice.channel,
      version: notice.version,
      upgradeCommands: notice.commands,
      downloadUrl: notice.downloadUrl,
    };
  },
  restartToUpdate: installUpdate,
  getCliRegistration: unavailable,
  takeSupervisionNotice: async () => null,
  setCliRegistration: unavailable,
  stopAllAndQuit: async () => undefined,
  closeWindow: undefined,
  quit: undefined,
  // The web UI is served by the backend, so it is never older than it.
  relaunch: undefined,
  copyText: async (text) => {
    // Absent outside secure contexts, such as plain HTTP on a network address.
    if (!window.isSecureContext) throw new AuthoredError("Copying needs 127.0.0.1 or HTTPS in this browser. Select and copy the text instead.");
    // NSH owns the focused document. The app's own browser realm cannot write to the clipboard.
    if (await Clipboard.writeText(text) === "failed") {
      throw new AuthoredError("The browser could not copy the text. Check clipboard permissions and try again.");
    }
  },
  selectProfileBackup,
  saveProfileExport: async () => download(
    "private-ai-proxy-profiles.json",
    await rpc("export_profiles_content"),
  ),
  saveDiagnosticsExport: async () => download(
    "private-ai-proxy-diagnostics.json",
    await rpc("export_diagnostics_content"),
  ),
  requestNotificationPermission: async () => ({ permission: "unsupported", alertsEnabled: false }),
  openNotificationSettings: async () => undefined,
  revealSettingsFile: async () => {
    throw new AuthoredError("The web UI cannot show files on the host");
  },
  openWebUi: async () => {
    throw new AuthoredError("The web UI is already open in this browser");
  },
  openAboutLink: async (target) => openAllowed(ABOUT_LINKS[target]),
  openAgentWebsite: async (agentId) => openAllowed(AGENTS.find((agent) => agent.id === agentId)?.website),
  openApiKeyPage: async (provider) => openAllowed(API_KEY_PAGES[provider]),
  presentAccountLogin: (login) => {
    // The sign-in also shows a link to the page, so a blocked or rejected tab must not fail the login.
    try {
      openAllowed(login.url);
    } catch {
      return;
    }
  },
  openOrganization: async (organizationSlug) => openAllowed(
    await rpc("get_organization_url", { organizationSlug }),
  ),
  openTopUp: async (provider, scopeSlug) => openAllowed(
    await rpc("get_top_up_url", { provider, scopeSlug }),
  ),
};

async function check(): Promise<boolean> {
  // Confirmed sessions are remembered until they end, so navigating costs no request.
  if (signedIn) return true;
  const started = sessionId;
  const response = await send("/api/bootstrap");
  // Signed-in requests are never throttled, so 429 also means there is no session.
  if (response.status === 401 || response.status === 429) return false;
  // Nothing may run on another build's backend while the page reloads.
  if (reloadIfUpgraded(await read<WebBootstrap>(response, started))) return new Promise(() => undefined);
  sessionId++;
  signedIn = true;
  events ??= readEvents();
  return true;
}

/** Sessions outlast an upgrade of the service, so a page open since before it reloads to match. */
function reloadIfUpgraded({ version }: WebBootstrap): boolean {
  if (!shouldReload(version, appInfo().version)) return false;
  // NSH runs the app in a hidden frame of the page.
  window.parent.location.reload();
  return true;
}

/** How long an update may take in all: the installer's download is retried within this. */
const UPDATE_DEADLINE = 10 * 60_000;

/**
 * Has the service install the offered release. It answers only when it keeps
 * running, with the reason. Otherwise the updater stopped it, and the version
 * that comes back tells whether the update was installed.
 */
async function installUpdate(): Promise<void> {
  const { backendInstance } = await rpc("get_state");
  // A stalled connection or updater never answers, so this limits every request below.
  const deadline = AbortSignal.timeout(UPDATE_DEADLINE);
  try {
    await call("install_update", {}, deadline);
    return;
  } catch (error) {
    // Any other failure lost the answer: the connection, a proxy's error or the deadline.
    if (error instanceof AuthoredError) throw error;
  }
  while (!deadline.aborted) {
    await new Promise((resolve) => window.setTimeout(resolve, 2_000));
    try {
      const bootstrap = await request<WebBootstrap>("/api/bootstrap", { signal: deadline });
      if (bootstrap.version !== appInfo().version) {
        if (reloadIfUpgraded(bootstrap)) return;
        throw new AuthoredError(`Version ${bootstrap.version} is installed. Reload this page to use it.`);
      }
      // The same instance means only this page's connection was lost.
      if ((await call("get_state", {}, deadline)).backendInstance !== backendInstance) {
        throw new AuthoredError("The update was not installed; the previous version is running again. Run `pap update` on the host to see why.");
      }
    } catch (error) {
      // Includes the end of the session, which returns the page to sign-in.
      if (error instanceof AuthoredError) throw error;
    }
  }
  throw new AuthoredError("The update did not finish. Run `pap status` and `pap update` on the host.");
}

async function signIn(password: string): Promise<void> {
  const response = await send("/api/session", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ password }) });
  if (!response.ok) throw errorFrom(await response.json().catch(() => undefined));
}

/** Ends this browser's session on the server. */
async function signOut(): Promise<void> {
  const started = sessionId;
  await answer(await send("/api/session", { method: "DELETE" }), started);
  if (started === sessionId) endSession(signedOut);
}

function endSession(notice: string): void {
  events?.close();
  events = undefined;
  if (!signedIn) return;
  sessionId++;
  signedIn = false;
  for (const listener of endListeners) listener(notice);
}

function rpc<M extends UiMethod>(method: M, ...[params]: UiParams<M>): Promise<UiResponses[M]> {
  return call(method, params);
}

async function call<M extends UiMethod>(method: M, params?: UiParams<M>[0], signal?: AbortSignal): Promise<UiResponses[M]> {
  const { result } = await request<{ result: UiResponses[M] }>(`/api/rpc/${encodeURIComponent(method)}`, {
    method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(params ?? {}), signal,
  });
  return result;
}

/** Answers are `{"result": …}` in the shapes the generated contracts declare. */
async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const started = sessionId;
  return read<T>(await send(path, init), started);
}

/** Requests carry the session cookie and are never cached. */
function send(path: string, init?: RequestInit): Promise<Response> {
  // Bound startup reads like the native client's management requests. A hung
  // response must eventually reach the retry UI, even if the stream is down.
  const startup = path === "/api/bootstrap" || path === "/api/rpc/get_state" || path === "/api/rpc/get_appearance";
  const limit = startup ? AbortSignal.timeout(120_000) : undefined;
  const signal = limit && init?.signal ? AbortSignal.any([limit, init.signal]) : init?.signal ?? limit;
  return fetch(path, { ...init, signal, cache: "no-store", credentials: "same-origin" });
}

async function read<T>(response: Response, started: number): Promise<T> {
  const value = await (await answer(response, started)).json();
  if (started !== sessionId) throw new SessionEndedError(sessionEnded);
  return value;
}

/** A failed answer is `{"error": {code, message}}` with the status of its code. */
async function answer(response: Response, started: number): Promise<Response> {
  if (started !== sessionId) throw new SessionEndedError(sessionEnded);
  if (response.status === 401) {
    endSession(sessionEnded);
    throw new SessionEndedError(sessionEnded);
  }
  if (!response.ok) throw errorFrom(await response.json().catch(() => undefined));
  return response;
}

/** The backend's API error, whose message is authored; any other answer, such as a proxy's, is not. */
function errorFrom(payload: unknown): Error {
  if (payload && typeof payload === "object" && "error" in payload) {
    const error = payload.error;
    if (error && typeof error === "object" && "message" in error && typeof error.message === "string") {
      return new AuthoredError(error.message);
    }
  }
  return new Error("Web UI request failed");
}

function subscribe<E extends UiEvent>(event: E, listener: (payload: UiEventPayloads[E]) => void): () => void {
  const receive = (message: Event) => {
    if (message instanceof MessageEvent) listener(message.data);
  };
  listeners.addEventListener(event, receive);
  return () => listeners.removeEventListener(event, receive);
}

/** The server sends a full state snapshot on every connection, so reconnecting loses nothing. */
function readEvents(): EventSource {
  const source = new EventSource("/api/events");
  let revision = 0;
  let drops = 0;
  // After an upgrade the page must not stay on the new backend because one read failed.
  const checkBuild = async (drop: number): Promise<void> => {
    if (events !== source || drop !== drops) return;
    try {
      reloadIfUpgraded(await request<WebBootstrap>("/api/bootstrap"));
    } catch {
      window.setTimeout(() => void checkBuild(drop), 5_000);
    }
  };
  source.addEventListener("message", (message) => {
    if (events !== source) return;
    let decoded: unknown;
    try {
      decoded = JSON.parse(message.data);
    } catch {
      return;
    }
    if (!isWebEvent(decoded)) return;
    if (decoded.event === STATE_EVENT) revision++;
    listeners.dispatchEvent(new MessageEvent(decoded.event, { data: decoded.payload }));
  });
  // EventSource retries dropped connections itself but stops at an error
  // response, such as after the session ended. Meanwhile the state is read
  // again, so a backend that stopped doesn't keep showing its last state.
  source.addEventListener("error", () => {
    if (events !== source) return;
    drops++;
    const started = ++revision;
    const publish = (state: AppState) => {
      if (events === source && started === revision) publishState(state);
    };
    rpc("get_state").then(publish, () => publish(UNAVAILABLE_STATE));
    if (source.readyState === EventSource.CLOSED) window.setTimeout(() => void resumeEvents(source), 1_000);
  });
  source.addEventListener("open", () => {
    if (drops) void checkBuild(drops);
  });
  return source;
}

/** Reopens the stream while the session lives; an ended session returns to sign-in. */
async function resumeEvents(closed: EventSource): Promise<void> {
  if (events !== closed) return;
  let bootstrap: WebBootstrap;
  try {
    bootstrap = await request<WebBootstrap>("/api/bootstrap");
  } catch {
    if (events === closed) window.setTimeout(() => void resumeEvents(closed), 5_000);
    return;
  }
  if (events === closed && !reloadIfUpgraded(bootstrap)) events = readEvents();
}

function publishState(state: AppState): void {
  listeners.dispatchEvent(new MessageEvent(STATE_EVENT, { data: state }));
}

function isWebEvent(value: unknown): value is { event: string; payload: unknown } {
  return Boolean(
    value && typeof value === "object" && "event" in value
      && typeof value.event === "string" && "payload" in value,
  );
}

function selectProfileBackup(): Promise<ProfileBackup | null> {
  return new Promise((resolve, reject) => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = "application/json,.json";
    input.addEventListener("change", () => {
      const file = input.files?.[0];
      if (!file) {
        resolve(null);
        return;
      }
      if (file.size > 256 * 1024) {
        reject(new AuthoredError("Profile configuration file is too large"));
        return;
      }
      void parseProfileBackup(file).then(resolve, reject);
    }, { once: true });
    input.addEventListener("cancel", () => resolve(null), { once: true });
    input.click();
  });
}

async function parseProfileBackup(file: File): Promise<ProfileBackup> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(await file.text());
  } catch {
    throw new AuthoredError("Could not read the profile configuration file");
  }
  if (!isProfileBackup(parsed)) throw new AuthoredError("The profile configuration file is invalid");
  return parsed;
}

function isProfileBackup(value: unknown): value is ProfileBackup {
  if (!value || typeof value !== "object" || !("version" in value) || value.version !== 1
    || !("profiles" in value) || !Array.isArray(value.profiles) || value.profiles.length > 50) return false;
  // Match ProfileBackup's deny_unknown_fields before sending a file that might contain credentials.
  if (Object.keys(value).some((key) => key !== "version" && key !== "profiles")) return false;
  return value.profiles.every((profile: unknown) => Boolean(
    profile && typeof profile === "object"
      && Object.keys(profile).every((key) => key === "name" || key === "provider" || key === "remoteUrl")
      && "name" in profile && typeof profile.name === "string"
      && "provider" in profile && typeof profile.provider === "string" && Object.hasOwn(SERVICE_PROVIDERS, profile.provider)
      && "remoteUrl" in profile && typeof profile.remoteUrl === "string",
  ));
}

function download(name: string, content: string): void {
  const url = URL.createObjectURL(new Blob([content], { type: "application/json" }));
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  document.body.append(link);
  link.click();
  link.remove();
  window.setTimeout(() => URL.revokeObjectURL(url), 30_000);
}
