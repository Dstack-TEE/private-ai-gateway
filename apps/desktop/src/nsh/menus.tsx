import { cleanup, colorScheme, computed, effect, platform, signal, untracked } from "nsh";
import { currentWindow, Menu, Tray, type MenuItem } from "nsh/desktop";
import protectedIcon from "../../assets/tray/protected.png";
import idleIcon from "../../assets/tray/unprotected.png";
import protectedDarkIcon from "../../assets/tray/protected-dark.png";
import idleDarkIcon from "../../assets/tray/unprotected-dark.png";
import protectedLinuxIcon from "../../assets/tray/protected-linux.png";
import idleLinuxIcon from "../../assets/tray/unprotected-linux.png";
import type { AgentStatus, NavigationTarget } from "../shared/contracts";
import { errorMessage } from "../shared/lib/error-message";
import { api, capabilities, navigate, notify, refresh, section, state, titles, type Page } from "./session";
import { ask } from "./confirm";
import { SERVICE_AGENT, setServiceStopOffer } from "./pages/agents";
import { protectionPending, toggleProtection } from "./pages/protection";
import { checkForUpdates, checks, ready, restartable, restartToUpdate, updates } from "./settings/update-state";

const PRODUCT = "Private AI Proxy";

/** A tray or menu action that failed shows the window, which reports it. */
function fail(title: string, error: unknown) {
  currentWindow().focus();
  notify(`${title} · ${errorMessage(error)}`);
}

function run(title: string, action: () => Promise<unknown>) {
  void action().catch((error: unknown) => fail(title, error));
}

function show(target: Page, panel = "") {
  currentWindow().focus();
  // Manage Profiles also targets the open setup sheet. Keep its unsaved draft.
  if (target === "settings" && panel === "profiles" && section() === "profile-setup") return;
  navigate(target, panel);
}

// A repeated request while one asks joins it: one answer settles it.
async function confirmStopAll() {
  currentWindow().focus();
  const access = await api.getAgentAccess().catch(() => undefined);
  const confirmed = await ask({
    title: "Stop the background service and quit?",
    message: access === "authorized"
      ? "This stops protection, restores managed agent configurations, shuts down the background service, and quits the app. In-flight requests may be interrupted."
      : "This stops protection, shuts down the background service, and quits the app. In-flight requests may be interrupted.",
    confirmLabel: "Stop Background Service and Quit",
    destructive: true,
  });
  if (confirmed) run("Could not stop the background service", () => api.stopAllAndQuit());
}

/** Shows the page, dialog or confirmation the shell, the tray or the menu bar requests. */
function request(target: NavigationTarget) {
  if (target === "confirm-stop-all") void confirmStopAll();
  else if (target === "confirm-codex-service-stop") {
    setServiceStopOffer(true);
    show("agents");
  } else if (target === "profiles" || target === "profile-setup") show("settings", target);
  else show(target);
}

/** The detected agents the tray lists, following the backend's revision. */
function trayAgents() {
  const agents = signal<AgentStatus[]>([]);
  let latest = 0;
  const read = () => {
    const started = ++latest;
    api.listAgents().then((list) => { if (started === latest) agents.set(list); }, () => undefined);
  };
  const revision = computed(() => {
    const current = state();
    if (current.backendConnected === false) return undefined;
    return JSON.stringify([current.backendInstance, current.agentsRevision]);
  });
  effect(() => {
    if (revision() !== undefined) untracked(read);
  });
  cleanup(api.onAgentsChange(read));
  return { agents, read };
}

/** Connects a disconnected agent or disconnects a connected one; Codex's running service asks to stop. */
async function toggleAgent(agent: AgentStatus, reread: () => void) {
  try {
    await api.setAgentConnection(agent.id, !agent.recorded);
    if (agent.id === SERVICE_AGENT && await api.agentServiceRunning(agent.id).catch(() => false)) request("confirm-codex-service-stop");
  } finally {
    reread();
  }
}

function trayIcon(protectedNow: boolean) {
  if (platform.os === "linux") return protectedNow ? protectedLinuxIcon : idleLinuxIcon;
  // Use the application appearance for Windows tray icons.
  if (platform.os === "windows" && colorScheme() === "dark") return protectedNow ? protectedDarkIcon : idleDarkIcon;
  return protectedNow ? protectedIcon : idleIcon;
}

/** Install the desktop tray and macOS application menus for this workspace. */
export function DesktopMenus() {
  const { agents, read } = trayAgents();
  const openAtLogin = signal<boolean | undefined>(undefined);
  if (capabilities.launchAtLogin) {
    api.getLaunchPreferences().then((preferences) => openAtLogin.set(preferences.openAtLogin), () => undefined);
    cleanup(api.onLaunchPreferencesChange((preferences) => openAtLogin.set(preferences.openAtLogin)));
  }
  // The newer backend keeps protecting while this client waits for a restart: keep the last known icon.
  let protectedShown = false;

  // Informational, so it shows inline instead of in an alert (HIG Alerts).
  if (capabilities.backgroundAtLogin) {
    void api.takeSupervisionNotice().then((message) => { if (message) notify(message); }, () => undefined);
  }

  const protectionItem = (): MenuItem => {
    const { action } = state().protection;
    return {
      label: action.label,
      disabled: protectionPending() || !action.enabled,
      onSelect: () => {
        if (action.operation === "setUpProfile") request("profile-setup");
        else void toggleProtection();
      },
    };
  };
  const copyEndpoint = (): MenuItem => ({
    label: "Copy Local API Endpoint",
    disabled: !state().proxyUrl,
    onSelect: () => run("Could not copy the Local API endpoint", async () => {
      const endpoint = state().proxyUrl;
      if (!endpoint) throw new Error("The Local API is unavailable.");
      await api.copyText(endpoint);
    }),
  });
  const copyToken: MenuItem = {
    label: "Copy Local API Token",
    onSelect: () => run("Could not copy the Local API token", async () => api.copyText(await api.getClientKey(), true)),
  };
  const restart = (): MenuItem | false => {
    const version = updates.info()?.version;
    return ready() && restartable() && !!version && {
      label: "Restart to Update",
      onSelect: () => run("Could not restart to update", () => restartToUpdate(version)),
    };
  };
  const stopAll: MenuItem = { label: "Stop Background Service and Quit…", onSelect: () => void confirmStopAll() };

  effect(() => {
    const current = state();
    const protection = current.protection;
    protectedShown = protection.phase === "protected" || (protection.phase === "appUpdated" && protectedShown);
    const profiles = current.profiles;
    const listedAgents = agents().filter((agent) => agent.installed || agent.recorded);
    const update = restart();
    Tray.set({
      icon: trayIcon(protectedShown),
      tooltip: `${PRODUCT} – ${protection.title}`,
      // Windows opens a notification area app's window on a left click; macOS and Linux show the menu.
      ...(platform.os === "windows" ? { onClick: () => currentWindow().focus() } : {}),
      menu: [
        update,
        update && { type: "separator" },
        { label: protection.title, disabled: true },
        protectionItem(),
        { type: "separator" },
        { label: `Open ${PRODUCT}`, onSelect: () => currentWindow().focus() },
        { label: "Settings…", onSelect: () => show("settings") },
        { type: "separator" },
        copyEndpoint(),
        copyToken,
        { type: "separator" },
        {
          label: "Profiles",
          disabled: protection.phase === "starting",
          submenu: [
            ...profiles.map((profile): MenuItem => ({
              label: profile.name,
              checked: profile.id === current.activeProfileId,
              disabled: current.status === "verifying" || !profile.credentialSaved,
              onSelect: () => run("Could not switch profiles", async () => {
                await api.activateProfile(profile.id);
                await refresh();
              }),
            })),
            profiles.length > 0 && { type: "separator" },
            { label: profiles.length ? "Manage Profiles…" : "Add Profile…", onSelect: () => request("profiles") },
          ],
        },
        {
          label: "Agents",
          // Only detected agents, and connected ones whose folder is gone; Manage Agents… shows all.
          submenu: [
            ...listedAgents.map((agent): MenuItem => ({
              label: agent.name + (agent.attention || agent.error ? " – Needs Attention" : ""),
              checked: agent.recorded,
              disabled: !agent.recorded && !!agent.error,
              onSelect: () => run("Could not change the agent connection", () => toggleAgent(agent, read)),
            })),
            listedAgents.length > 0 && { type: "separator" },
            { label: "Manage Agents…", onSelect: () => show("agents") },
          ],
        },
        openAtLogin() !== undefined && { type: "separator" },
        openAtLogin() !== undefined && {
          label: "Open at Login",
          checked: openAtLogin(),
          onSelect: () => run("Could not change Open at Login", async () => {
            const next = !openAtLogin();
            openAtLogin.set((await api.setLaunchPreference("openAtLogin", next)).openAtLogin);
          }),
        },
        { type: "separator" },
        { label: `Quit ${PRODUCT}`, onSelect: () => run("Could not quit", async () => api.quit?.()) },
        stopAll,
      ],
    });
  });
  cleanup(() => Tray.set(null));

  // macOS has a menu bar; Windows and Linux are tray-only, as before.
  if (platform.os !== "macos") return;
  const page = (target: Page, key: number): MenuItem => ({ label: titles[target], shortcut: `mod+${key}`, onSelect: () => show(target) });
  effect(() => {
    Menu.setApplicationMenu([
      {
        label: PRODUCT,
        submenu: [
          { role: "about" },
          checks() && { label: "Check for Updates…", onSelect: () => { show("settings", "updates"); void checkForUpdates(); } },
          { type: "separator" },
          { label: "Settings…", shortcut: "mod+,", onSelect: () => show("settings") },
          { type: "separator" },
          { role: "hide" },
          { role: "hideOthers" },
          { role: "showAll" },
          { type: "separator" },
          stopAll,
          { role: "quit" },
        ],
      },
      {
        label: "View",
        submenu: [page("overview", 1), page("agents", 2), page("usage", 3), page("models", 4), page("settings", 5), { type: "separator" }, { role: "toggleFullScreen" }],
      },
      {
        label: "Protection",
        submenu: [
          protectionItem(),
          { type: "separator" },
          { label: "Profiles…", onSelect: () => request("profiles") },
          { type: "separator" },
          copyEndpoint(),
          copyToken,
        ],
      },
      { label: "Window", submenu: [{ role: "minimize" }, { role: "zoom" }, { type: "separator" }, { role: "close" }] },
      {
        label: "Help",
        submenu: [
          { label: `${PRODUCT} Help`, onSelect: () => run("Could not open the link", () => api.openAboutLink("documentation")) },
          { label: "GitHub", onSelect: () => run("Could not open the link", () => api.openAboutLink("github")) },
        ],
      },
    ]);
  });
  cleanup(() => Menu.setApplicationMenu(null));
}
