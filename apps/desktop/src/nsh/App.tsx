import { cleanup, colorScheme, effect, Image, mount, Scroll, signal, Text, token, View, windowSize } from "nsh";
import { Application, currentWindow, Tray, Window } from "nsh/desktop";
import { Button as NavigationButton } from "nsh/base";
import lightIcon from "../renderer/brand/app-icon-light.png";
import darkIcon from "../renderer/brand/app-icon-dark.png";
import protectedIcon from "../../assets/tray/protected.png";
import idleIcon from "../../assets/tray/unprotected.png";
import { api, initialize, isWeb, navigate, notice, notify, page, pages, refresh, report, signIn, state, status, type Page } from "./session";
import { Button, Card, Field, Icon, icons, Muted } from "./ui";
import { applyPlatformTheme, currentPlatform } from "./ui/platform-theme";
import { ProtectionStatus, protectionPending, toggleProtection } from "./pages/protection";
import { Overview } from "./Overview";
import { Models } from "./Models";
import { Agents } from "./Agents";
import { Usage } from "./Usage";
import { startUpdates } from "./settings/update-state";
import { Settings } from "./Settings";

const titles = { overview: "Overview", agents: "Agents", usage: "Usage", models: "Models", settings: "Settings" };
const mac = currentPlatform === "macos";
const windows = currentPlatform === "windows";
const linux = currentPlatform === "linux";
const toolbarHeight = 48;
const compact = () => windowSize().width <= 620;
const sidebarWidth = () => {
  const width = windowSize().width;
  if (width <= 440) return 56;
  if (width <= 620) return 68;
  return width <= 780 ? 164 : 200;
};

const navigationIcons = { overview: icons.layoutGrid, agents: icons.bot, usage: icons.chartNoAxesColumn, models: icons.boxes, settings: icons.settings };

function Brand() {
  return (
    <View class="h-[38px] flex-row items-center gap-2" classList={{ "justify-center": compact() }}>
      <Image src={colorScheme() === "dark" ? darkIcon : lightIcon} class="size-8" />
      <If when={!compact()}>
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-semibold text-foreground">Private AI Proxy</Text>
          <Text class="text-xs text-muted-foreground">by dstack TEE</Text>
        </View>
      </If>
    </View>
  );
}

function Login() {
  const password = signal("");
  const busy = signal(false);
  async function submit() {
    if (busy() || !password()) return;
    busy.set(true);
    try {
      await signIn(password());
    } catch (error) {
      report(error);
    } finally {
      password.set("");
      busy.set(false);
    }
  }
  return (
    <View class="flex-1 items-center justify-center px-5">
      <View class="w-full max-w-sm gap-7 rounded-(--radius-card) border border-border bg-card p-6 shadow-sm">
        <View class="gap-3">
          <Image src={colorScheme() === "dark" ? darkIcon : lightIcon} class="size-10" />
          <Text class="text-lg font-medium text-foreground">Sign in to Private AI Proxy</Text>
          <Muted text="Enter the web UI password." />
        </View>
        <Field autoFocus label="Password" value={password()} onChange={password.set} onSubmit={submit} secret />
        <Button label={busy() ? "Signing in…" : "Sign In"} variant="primary" loading={busy()} onPress={submit} disabled={busy() || !password()} />
        <Text class="text-sm text-muted-foreground">Find the password in the desktop app under Settings › Web UI, or run <Text class="font-mono text-xs">pap web-ui password show</Text>.</Text>
      </View>
    </View>
  );
}

function Navigation() {
  return (
    <View style={{ width: sidebarWidth() }} class="gap-0.5 border-r border-sidebar-border px-2" classList={{ "bg-sidebar pt-3": !mac && !windows, "bg-sidebar/30": mac, "bg-sidebar/60 pt-3": windows }}>
      <If when={mac}><View desktop={{ windowDrag: true }} style={{ height: toolbarHeight }} /></If>
      <View class="mb-3 mx-1.5"><Brand /></View>
      <Each of={pages}>{(item) => (
        <NavigationButton onPress={() => navigate(item())} selected={page() === item()} accessibilityLabel={titles[item()]}
          class="h-(--height-nav) flex-row items-center gap-2.5 rounded-(--radius-nav) px-2.5 hover:bg-sidebar-accent focus-visible:ring-2 focus-visible:ring-ring"
          classList={{ "bg-sidebar-accent": page() === item(), "justify-center": compact() }}>
          <If when={windows && page() === item()}><View class="absolute left-0 h-4 w-[3px] rounded-full bg-primary" /></If>
          <Icon source={navigationIcons[item()]} color={token("sidebar-icon")} />
          <If when={!compact()}><Text class="text-sm text-foreground" classList={{ "font-semibold": page() === item() }}>{titles[item()]}</Text></If>
        </NavigationButton>
      )}</Each>
    </View>
  );
}

function Desktop() {
  const win = currentWindow();
  if (mac) {
    win.set({ titleBar: { style: "hidden", height: toolbarHeight }, backdrop: "sidebar" });
  } else if (windows) {
    win.set({ backdrop: "window" });
  }
  function show(target: Page) {
    win.focus();
    navigate(target);
  }
  cleanup(Application.on("reopen", () => win.focus()));
  cleanup(win.on("closePress", () => {
    void api.closeWindow?.().catch(report);
  }));
  effect(() => {
    const protection = state().protection;
    Tray.set({
      icon: protection.phase === "protected" ? protectedIcon : idleIcon,
      tooltip: "Private AI Proxy · " + protection.title,
      onClick: () => win.focus(),
      menu: [
        { label: "Show Private AI Proxy", onSelect: () => win.focus() },
        { label: protection.action.label, disabled: protectionPending() || !protection.action.enabled, onSelect: () => {
          if (protection.action.operation === "setUpProfile") win.focus();
          void toggleProtection();
        } },
        { type: "separator" },
        ...pages.map((target) => ({ label: titles[target], onSelect: () => show(target) })),
        { type: "separator" },
        { role: "quit" },
      ],
    });
  });
  cleanup(() => Tray.set(null));
}

function Workspace() {
  cleanup(startUpdates());
  if (!isWeb) Desktop();
  return (
    <View class="flex-1 flex-row">
      <Navigation />
      <View class="flex-1 bg-background">
        <View desktop={{ windowDrag: mac }} style={{ height: toolbarHeight }} class="flex-row items-center justify-between gap-2 border-b border-border px-3 md:px-5">
          <Text class="text-(length:--text-title) font-semibold text-foreground" classList={{ "flex-1 text-center": linux && page() === "overview" }}>{titles[page()]}</Text>
          <If when={page() !== "overview"}><ProtectionStatus /></If>
        </View>
        <Banner />
        <Scroll class="flex-1">
          <View class="gap-4 px-3 py-4 md:px-5">
          <If when={state().backendConnected === false}>
            <Card title="Background service unavailable">
              <Muted text={state().error ?? "Reconnect to refresh the proxy status."} />
              <Button label="Reconnect" onPress={() => void api.startBackendService().then(refresh).catch(report)} />
            </Card>
          </If>
          <If when={page() === "overview"}><Overview /></If>
          <If when={page() === "agents"}><Agents /></If>
          <If when={page() === "usage"}><Usage /></If>
          <If when={page() === "models"}><Models /></If>
          <If when={page() === "settings"}><Settings /></If>
          </View>
        </Scroll>
      </View>
    </View>
  );
}

function Banner() {
  return (
    <If when={notice()}>
      <View class="flex-row items-center gap-2 bg-sidebar px-4 py-2">
        <View class="flex-1"><Muted text={notice()} /></View>
        <Button label="Dismiss" onPress={() => notify("")} />
      </View>
    </If>
  );
}

function App() {
  applyPlatformTheme(currentPlatform);
  let dispose = initialize();
  cleanup(() => dispose());
  const retry = () => {
    dispose();
    notify("");
    status.set("loading");
    dispose = initialize();
  };
  return (
    <View class="flex-1" classList={{ "bg-background": (!mac && !windows) || status() !== "ready" }}>
      <If when={status() !== "ready"}><Banner /></If>
      <If when={status() === "loading"}><View class="m-auto"><Brand /></View></If>
      <If when={status() === "failed"}><Button label="Try again" onPress={retry} /></If>
      <If when={status() === "signIn"}><Login /></If>
      <If when={status() === "ready"}><Workspace /></If>
    </View>
  );
}

mount(() => <Window id="main">{App}</Window>);
