import { UrlScheme, batch, platform, setColorScheme, signal } from "nsh";
import { LOADING_STATE, type AppState, type DesktopApi, type DistributionCapabilities } from "../shared/contracts";
import type { WebSession } from "../shared/backends/create-api";
import { errorMessage } from "../shared/lib/error-message";
import { newerState, readState } from "../shared/lib/app-state";
import { returnPath } from "../shared/lib/return-path";
import { unavailableState } from "../shared/lib/protection";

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
  let address = webAddress();
  if (address.pathname === "/sign-in") {
    const target = returnPath(address.searchParams.get("redirect"), address.origin) ?? "/";
    UrlScheme.setUrl(target, { history: "replace" });
    address = new URL(target, address);
  }
  const route = address.pathname.slice(1);
  page.set(pages.find((candidate) => candidate === route) ?? "overview");
  section.set(address.searchParams.get("section") ?? "");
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
  state.set(newerState(state(), next));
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
    const backend = isWeb ? await import("../shared/backends/http-api") : await import("./native");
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
