import { UrlScheme, batch, platform, setColorScheme, signal } from "nsh";
import { LOADING_STATE, type AppState, type DesktopApi, type DistributionCapabilities, type NavigationTarget } from "../shared/contracts";
import type { WebSession } from "../shared/backends/create-api";
import { errorMessage } from "../shared/lib/error-message";
import { newerState, readState } from "../shared/lib/app-state";
import { returnPath } from "../shared/lib/return-path";
import { unavailableState } from "../shared/lib/protection";

export const isWeb = platform.os === "web";
export const pages = ["overview", "agents", "usage", "models", "settings"] as const;
export type Page = typeof pages[number];
export type Destination = Exclude<NavigationTarget, "confirm-stop-all" | "confirm-codex-service-stop">;
export type Panel = "profiles" | "profile-setup" | "local-api" | "web-ui" | "notifications" | "privacy";
const currentPage = signal<Page>("overview");
const currentSection = signal("");
const appState = signal<AppState>(LOADING_STATE);
const currentNotice = signal("");
const connectionStatus = signal<"loading" | "signIn" | "ready" | "failed">("loading");
export const page = () => currentPage();
export const section = () => currentSection();
export const notice = () => currentNotice();
export const state = () => appState();
export const backendUnavailable = () => state().backendConnected === false && state().protection.phase !== "starting";
export const status = () => connectionStatus();
export const titles: Record<Page, string> = { overview: "Overview", agents: "Agents", usage: "Usage", models: "Models", settings: "Settings" };

export let api: DesktopApi;
export let capabilities: DistributionCapabilities;
let session: WebSession | undefined;
let generation = 0;
let removeListeners: (() => void)[] = [];

export function notify(message: string) {
  currentNotice.set(message);
}

export function report(error: unknown) {
  notify(errorMessage(error));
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
  currentPage.set(pages.find((candidate) => candidate === route) ?? "overview");
  currentSection.set(address.searchParams.get("section") ?? "");
}

// A sheet belongs to the page that opened it, including its filters and scroll position.
export function setPanel(panel: Panel | "") {
  if (panel === section()) return;
  if (isWeb) {
    const address = webAddress();
    if (panel) address.searchParams.set("section", panel);
    else address.searchParams.delete("section");
    UrlScheme.setUrl(address.pathname + address.search + address.hash, { history: panel ? "push" : "replace" });
  }
  currentSection.set(panel);
}

export function navigate(next: Page) {
  if (isWeb) {
    const path = next === "overview" ? "/" : "/" + next;
    UrlScheme.setUrl(path, { history: section() ? "replace" : "push" });
  }
  batch(() => {
    currentSection.set("");
    currentPage.set(next);
    currentNotice.set("");
  });
}

function receive(next: AppState) {
  appState.set(newerState(state(), next));
}

export async function refresh() {
  const started = generation;
  const next = await readState(state, api);
  if (started !== generation) return;
  receive(next);
}

function disconnect() {
  generation++;
  for (const remove of removeListeners) remove();
  removeListeners = [];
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
  removeListeners = [
    api.onStateChange(receive),
    api.onAppearanceChange(setColorScheme),
    api.onSettingsReset(() => navigate("settings")),
  ];
  await Promise.all([
    refresh().catch((error) => {
      if (generation === started && state() === LOADING_STATE) appState.set(unavailableState(error));
    }),
    api.getAppearance().then((value) => {
      if (generation === started) setColorScheme(value);
    }).catch((error) => { if (generation === started) report(error); }),
  ]);
  if (generation === started) connectionStatus.set("ready");
}

export async function signIn(password: string) {
  if (!session) return;
  const started = generation;
  await session.signIn(password);
  if (generation !== started) return;
  currentNotice.set("");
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
    const backend = isWeb ? await import("../shared/backends/http-api") : await import("./native");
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
      notify(message);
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
