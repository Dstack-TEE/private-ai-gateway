import { UrlScheme, batch, platform, setColorScheme, signal } from "nsh";
import { LOADING_STATE, type AppState, type DesktopApi, type DistributionCapabilities } from "../shared/contracts";
import type { WebSession } from "../renderer/backends/create-api";
import { errorMessage } from "../renderer/lib/error-message";
import { unavailableState } from "../renderer/lib/protection";

export const isWeb = platform.os === "web";
export const pages = ["overview", "agents", "usage", "models", "settings"] as const;
export type Page = typeof pages[number];
export const page = signal<Page>("overview");
export const section = signal("");
export const state = signal<AppState>(LOADING_STATE);
export const notice = signal("");
export const status = signal<"loading" | "signIn" | "ready" | "failed">("loading");
export let api: DesktopApi;
export let capabilities: DistributionCapabilities;
let session: WebSession | undefined;
let generation = 0;
let removeListeners: (() => void)[] = [];

export function notify(message: string) {
  notice.set(message);
}

export function report(error: unknown) {
  notify(errorMessage(error));
}

export function webAddress() {
  return new URL(UrlScheme.url() ?? "/", document.baseURI);
}

function readLocation() {
  const route = webAddress().pathname.slice(1);
  page.set(pages.find((candidate) => candidate === route) ?? "overview");
  section.set(webAddress().searchParams.get("section") ?? "");
}

export function navigate(next: Page, panel = "") {
  if (isWeb) {
    const path = next === "overview" ? "/" : "/" + next;
    const query = panel ? "?section=" + encodeURIComponent(panel) : "";
    UrlScheme.setUrl(path + query, { history: "push" });
  }
  batch(() => {
    section.set(panel);
    page.set(next);
    notice.set("");
  });
}

function receive(next: AppState) {
  const current = state();
  if (next.backendConnected !== false && next.backendInstance === current.backendInstance && current.sequence > next.sequence) return;
  state.set(next);
}

export async function refresh() {
  const before = state();
  const started = generation;
  const next = await api.getState();
  if (started !== generation) return;
  if (state() !== before && state().backendInstance !== next.backendInstance) return;
  receive(next);
}

function disconnect() {
  generation++;
  for (const remove of removeListeners) remove();
  removeListeners = [];
  state.set(LOADING_STATE);
}

async function connect() {
  disconnect();
  const started = generation;
  if (session && !await session.check()) {
    status.set("signIn");
    return;
  }
  if (generation !== started) return;
  removeListeners = [
    api.onStateChange(receive),
    api.onAppearanceChange(setColorScheme),
    api.onSettingsReset(() => navigate("settings")),
    api.onCheckForUpdates(() => navigate("settings", "updates")),
    api.onActionFailure((failure) => notify(failure.title + " · " + failure.message)),
    api.onNavigate((target) => {
      if (target === "profiles" || target === "profile-setup") navigate("settings", target);
      else if (target === "confirm-codex-service-stop") navigate("agents");
      else if (target === "confirm-stop-all") navigate("settings", "about");
      else navigate(target);
    }),
  ];
  await Promise.all([
    refresh().catch((error) => {
      if (generation === started && state() === LOADING_STATE) state.set(unavailableState(error));
    }),
    api.getAppearance().then((value) => {
      if (generation === started) setColorScheme(value);
    }).catch(report),
  ]);
  if (generation === started) status.set("ready");
}

export async function signIn(password: string) {
  if (!session) return;
  await session.signIn(password);
  notice.set("");
  await connect();
}

export function signOut() {
  void session?.signOut().catch(report);
}

export function initialize() {
  let end: (() => void) | undefined;
  let disposed = false;
  let removeHistory: (() => void) | undefined;
  if (isWeb) {
    readLocation();
    removeHistory = UrlScheme.on("change", readLocation);
  }
  async function load() {
    const backend = isWeb ? await import("../renderer/backends/http-api") : await import("./native");
    if (disposed) return;
    const instance = await backend.createBackend();
    if (disposed) return;
    api = instance.desktopApi;
    capabilities = instance.distributionCapabilities;
    session = instance.session;
    end = session?.onEnded((message) => {
      status.set("signIn");
      disconnect();
      notify(message);
    });
    await connect();
  }
  void load().catch((error) => {
    if (disposed) return;
    report(error);
    status.set("failed");
  });
  return () => {
    disposed = true;
    removeHistory?.();
    end?.();
    disconnect();
  };
}
