import { cleanup, computed, effect, keymap, platform, signal, untracked } from "nsh";
import { Menu, Tray, type MenuItem, type WindowRef } from "nsh/desktop";
import protectedIcon from "../../assets/tray/protected.svg";
import idleIcon from "../../assets/tray/unprotected.svg";
import protectedLinuxIcon from "../../assets/tray/protected-linux.png";
import idleLinuxIcon from "../../assets/tray/unprotected-linux.png";
import type { AgentStatus } from "../shared/contracts";
import { AuthoredError, errorMessage } from "../shared/lib/error-message";
import { api, applyState, capabilities, notify, pages, state, titles, type Destination, type Page } from "./session";
import { ask } from "./confirm";
import { SERVICE_AGENT, setServiceStopOffer } from "./pages/agents";
import { protectionPending, toggleProtection } from "./pages/protection";
import { checkForUpdates, checks, ready, restartable, restartToUpdate, updates } from "./settings/update-state";

const PRODUCT = "Private AI Proxy";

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

function trayIcon(protectedNow: boolean) {
  if (platform.os === "linux") return protectedNow ? protectedLinuxIcon : idleLinuxIcon;
  // NSH tints SVG templates with the menu bar or taskbar text color.
  return protectedNow ? protectedIcon : idleIcon;
}

/** Install the desktop tray and macOS application menus for this workspace. */
export function DesktopMenus(win: WindowRef, request: (target: Destination) => void) {
  const { agents, read } = trayAgents();
  /** A tray or menu action that failed shows the window, which reports it. */
  function fail(title: string, error: unknown) {
    win.focus();
    notify(`${title} · ${errorMessage(error)}`);
  }

  function run(title: string, action: () => Promise<unknown>) {
    void action().catch((error: unknown) => fail(title, error));
  }

  // A repeated request while one asks joins it: one answer settles it.
  async function confirmStopAll() {
    win.focus();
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

  function show(target: Destination) {
    win.focus();
    request(target);
  }
  async function toggleAgent(agent: AgentStatus) {
    try {
      await api.setAgentConnection(agent.id, !agent.recorded);
      if (agent.id === SERVICE_AGENT && await api.agentServiceRunning(agent.id).catch(() => false)) {
        setServiceStopOffer(true);
        show("agents");
      }
    } finally {
      read();
    }
  }
  const openAtLogin = signal<boolean | undefined>(undefined);
  if (capabilities.launchAtLogin) {
    api.getLaunchPreferences().then((preferences) => openAtLogin.update((current) => current ?? preferences.openAtLogin), () => undefined);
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
        if (action.operation === "setUpProfile") show("profile-setup");
        else void toggleProtection();
      },
    };
  };
  const copyEndpoint = (): MenuItem => ({
    label: "Copy Local API Endpoint",
    disabled: !state().proxyUrl,
    onSelect: () => run("Could not copy the Local API endpoint", async () => {
      const endpoint = state().proxyUrl;
      if (!endpoint) throw new AuthoredError("The Local API is unavailable.");
      await api.copyText(endpoint);
    }),
  });
  const copyToken = (): MenuItem => ({
    label: "Copy Local API Token",
    disabled: state().clientKeyAvailable === false || state().backendConnected === false,
    onSelect: () => run("Could not copy the Local API token", async () => {
      const key = await api.getClientKey();
      if (!key) throw new AuthoredError("The Local API token is unavailable.");
      await api.copyText(key, true);
    }),
  });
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
      ...(platform.os === "windows" ? { onClick: () => win.focus() } : {}),
      menu: [
        update,
        update && { type: "separator" },
        { label: protection.title, disabled: true },
        protectionItem(),
        { type: "separator" },
        { label: `Open ${PRODUCT}`, onSelect: () => win.focus() },
        { label: "Settings…", onSelect: () => show("settings") },
        { type: "separator" },
        copyEndpoint(),
        copyToken(),
        { type: "separator" },
        {
          label: "Profiles",
          disabled: protection.phase === "starting",
          submenu: [
            ...profiles.map((profile): MenuItem => ({
              label: profile.name,
              checked: profile.id === current.activeProfileId,
              disabled: current.status === "verifying" || !profile.credentialSaved,
              onSelect: () => run("Could not switch profiles", () => applyState(api.activateProfile(profile.id))),
            })),
            profiles.length > 0 && { type: "separator" },
            { label: profiles.length ? "Manage Profiles…" : "Add Profile…", onSelect: () => show(profiles.length ? "profiles" : "profile-setup") },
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
              onSelect: () => run("Could not change the agent connection", () => toggleAgent(agent)),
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

  // macOS registers these shortcuts through its menu bar.
  if (platform.os !== "macos") {
    keymap.bind("mod+,", () => show("settings"));
    pages.forEach((target, index) => keymap.bind(`mod+${index + 1}`, () => show(target)));
    return;
  }
  const page = (target: Page, key: number): MenuItem => ({ label: titles[target], shortcut: `mod+${key}`, onSelect: () => show(target) });
  effect(() => {
    Menu.setApplicationMenu([
      {
        label: PRODUCT,
        submenu: [
          { role: "about" },
          checks() && { label: "Check for Updates…", onSelect: () => { show("settings"); void checkForUpdates(); } },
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
          { label: "Profiles…", onSelect: () => show(state().profiles.length ? "profiles" : "profile-setup") },
          { type: "separator" },
          copyEndpoint(),
          copyToken(),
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
