import { UrlScheme, batch, computed, platform, setColorScheme, signal } from "nsh";
import { LOADING_STATE, type Appearance, type AppState, type DesktopApi, type DistributionCapabilities, type NavigationTarget } from "../shared/contracts";
import type { WebSession } from "../shared/backends/create-api";
import { errorMessage, SessionEndedError } from "../shared/lib/error-message";
import { newerState, readState } from "../shared/lib/app-state";
import { returnPath } from "../shared/lib/return-path";
import { unavailableState } from "../shared/lib/protection";
import { notify } from "./ui/Notifications";
import { formatUsageSearch, type UsageFilters } from "./pages/usage-search";

export { notify };
export const isWeb = platform.os === "web";
export const pages = ["overview", "agents", "usage", "models", "settings"] as const;
export type Page = typeof pages[number];
export type Destination = Exclude<NavigationTarget, "confirm-stop-all" | "confirm-codex-service-stop">;
export type Panel = "profiles" | "profile-setup" | "local-api" | "web-ui" | "notifications" | "privacy";
const currentPage = signal<{ name: Page; usageFilters?: UsageFilters }>({ name: "overview" });
const currentSection = signal("");
const appState = signal<AppState>(LOADING_STATE);
const currentAppearance = signal<Appearance | undefined>(undefined);
export const appearance = () => currentAppearance();
const connectionStatus = signal<"loading" | "signIn" | "ready" | "failed">("loading");
export const page = computed(() => currentPage().name);
export const desktopUsageFilters = () => currentPage().usageFilters;
export const section = () => currentSection();
export const state = () => appState();
export const backendConnected = computed(() => state().backendConnected !== false);
export const backendUnavailable = () => !backendConnected() && state().protection.phase !== "starting";
export const status = () => connectionStatus();
export const titles: Record<Page, string> = { overview: "Overview", agents: "Agents", usage: "Usage", models: "Models", settings: "Settings" };

export let api: DesktopApi;
export let capabilities: DistributionCapabilities;
let session: WebSession | undefined;
let generation = 0;
let removeListeners: (() => void)[] = [];

export function report(error: unknown) {
  if (!(error instanceof SessionEndedError)) notify(errorMessage(error), "danger");
}

export function webAddress() {
  return new URL(UrlScheme.url() ?? "/", document.baseURI);
}

function readLocation() {
  let address = webAddress();
  if (address.pathname === "/sign-in") {
    const target = returnPath(address.searchParams.get("redirect"), address.origin) ?? "/";
    UrlScheme.setUrl(target, { history: "replace" });
    address = new URL(target, address);
  }
  const route = address.pathname.slice(1);
  batch(() => {
    currentPage.set({ name: pages.find((candidate) => candidate === route) ?? "overview" });
    currentSection.set(address.searchParams.get("section") ?? "");
  });
}

function writePanelAddress(panel: string) {
  const address = webAddress();
  if (panel) address.searchParams.set("section", panel);
  else address.searchParams.delete("section");
  UrlScheme.setUrl(address.pathname + address.search + address.hash, { history: panel ? "push" : "replace" });
}

// A sheet belongs to the page that opened it, including its filters and scroll position.
export function setPanel(panel: Panel | "") {
  if (panel === section()) return;
  if (isWeb) writePanelAddress(panel);
  currentSection.set(panel);
}

export function navigate(next: Page, usageFilters?: UsageFilters) {
  if (next === page()) {
    setPanel("");
    return;
  }
  if (isWeb) {
    const path = next === "overview" ? "/" : "/" + next;
    // Closing a Dialog already pops its own entry. Keep the originating page behind the new one.
    const search = next === "usage" && usageFilters ? formatUsageSearch(usageFilters) : "";
    UrlScheme.setUrl(path + search, { history: "push" });
  }
  batch(() => {
    currentSection.set("");
    currentPage.set({ name: next, usageFilters: isWeb ? undefined : usageFilters });
    notify("");
  });
}

function receive(next: AppState) {
  const wasConnected = backendConnected();
  appState.set(newerState(state(), next));
  if (!wasConnected && backendConnected() && status() === "ready") void loadAppearance();
}

export async function applyState(request: Promise<AppState>) {
  const started = generation;
  const next = await readState(state, request);
  if (started !== generation) throw new SessionEndedError("Your session ended. Sign in again.");
  receive(next);
  return state();
}

// The header, Overview and tray share the same operation for this session.
const reconnecting = signal(false);
const changingProtection = signal(false);
const resetting = signal(false);
export const resettingSettings = () => resetting();
export const startingBackend = () => reconnecting();
export const protectionPending = () => changingProtection() || reconnecting() || resetting();

async function runServiceAction(pending: typeof reconnecting, request: () => Promise<AppState>) {
  if (pending()) return;
  const started = generation;
  pending.set(true);
  try {
    await applyState(request());
  } catch (error) {
    if (started === generation) throw error;
  } finally {
    if (started === generation) pending.set(false);
  }
}

export function startBackend() {
  if (backendUnavailable()) return runServiceAction(reconnecting, () => api.startBackendService()).catch(report);
}

export async function toggleProtection() {
  const { action } = state().protection;
  if (!action.enabled || protectionPending()) return;
  if (action.operation === "setUpProfile") {
    setPanel("profile-setup");
    return;
  }
  await runServiceAction(changingProtection, () => action.operation === "stop" ? api.stop() : api.start(state().config));
}

/** A reset outlives the Settings page, but never the session that requested it. */
export async function resetSettings(onSettled: () => void) {
  if (protectionPending() || !backendConnected()) return;
  const started = generation;
  resetting.set(true);
  try {
    await applyState(api.resetSettings());
    if (started === generation) notify("Settings reset");
  } catch (error) {
    if (started !== generation) return;
    // Login registration can fail after the service has reset its settings.
    await refresh().catch(report);
    if (started === generation) report(error);
  } finally {
    if (started === generation) {
      resetting.set(false);
      onSettled();
    }
  }
}

export function refresh() {
  return applyState(api.getState());
}

function applyAppearance(next: Appearance) {
  currentAppearance.set(next);
  setColorScheme(next);
}

/** The preference event can arrive before the read, or be missing while reconnecting. */
async function loadAppearance() {
  if (appearance() !== undefined) return;
  const started = generation;
  const current = () => generation === started && backendConnected() && appearance() === undefined;
  try {
    const value = await api.getAppearance();
    if (current()) applyAppearance(value);
  } catch (error) {
    if (current()) report(error);
  }
}

export async function saveAppearance(next: Appearance) {
  const started = generation;
  const previous = appearance();
  await api.setAppearance(next);
  if (started === generation && previous === appearance()) applyAppearance(next);
}

function disconnect() {
  generation++;
  reconnecting.set(false);
  changingProtection.set(false);
  resetting.set(false);
  for (const remove of removeListeners) remove();
  removeListeners = [];
  currentAppearance.set(undefined);
  appState.set(LOADING_STATE);
}

async function connect() {
  disconnect();
  const started = generation;
  const authenticated = !session || await session.check();
  if (generation !== started) return;
  if (!authenticated) {
    connectionStatus.set("signIn");
    return;
  }
  // A deep link opens two layers. Give the page its own address before NSH mounts the Dialog.
  if (isWeb && section()) writePanelAddress("");
  removeListeners = [
    api.onStateChange(receive),
    api.onAppearanceChange(applyAppearance),
    api.onSettingsReset(() => navigate("settings")),
  ];
  await refresh().catch((error) => {
    if (generation === started && state() === LOADING_STATE) appState.set(unavailableState(error));
  });
  if (generation !== started) return;
  if (backendConnected()) await loadAppearance();
  if (generation !== started) return;
  connectionStatus.set("ready");
  if (isWeb && section()) writePanelAddress(section());
}

export async function signIn(password: string) {
  if (!session) return;
  const started = generation;
  await session.signIn(password);
  if (generation !== started) return;
  notify("");
  await connect();
}

export function signOut() {
  void session?.signOut().catch(report);
}

export function retryConnection() {
  notify("");
  connectionStatus.set("loading");
  return initialize();
}

export function initialize() {
  let end: (() => void) | undefined;
  let releaseBackend: (() => void) | undefined;
  let disposed = false;
  let removeHistory: (() => void) | undefined;
  async function load() {
    const backend = isWeb ? await import("./web") : await import("./native");
    if (disposed) return;
    if (isWeb) {
      readLocation();
      removeHistory = UrlScheme.on("change", readLocation);
    }
    const instance = await backend.createBackend();
    if (disposed) {
      instance.dispose?.();
      return;
    }
    releaseBackend = instance.dispose;
    api = instance.desktopApi;
    capabilities = instance.distributionCapabilities;
    session = instance.session;
    end = session?.onEnded((message) => {
      connectionStatus.set("signIn");
      disconnect();
      notify(message, "neutral");
    });
    await connect();
  }
  void load().catch((error) => {
    if (disposed) return;
    report(error);
    connectionStatus.set("failed");
  });
  return () => {
    disposed = true;
    removeHistory?.();
    end?.();
    disconnect();
    releaseBackend?.();
  };
}
