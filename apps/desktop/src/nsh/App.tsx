import { cleanup, colorScheme, effect, Image, keymap, mount, platform, Scroll, type JSX, signal, Text, untracked, UrlScheme, View, windowSize } from "nsh";
import { Head } from "nsh/web";
import { Application, currentWindow, titleBar, Window } from "nsh/desktop";
import lightIcon from "./assets/app-icon-light.png";
import darkIcon from "./assets/app-icon-dark.png";
import { api, backendConnected, backendUnavailable, startBackend, startingBackend, initialize, isWeb, navigate, notify, page, pages, report, retryConnection, signIn, state, status, titles, type Page } from "./session";
import { Button, Card, Field, Icon, IconButton, icons, Muted, PressTarget } from "./ui";
import { errorMessage } from "../shared/lib/error-message";
import { Notifications } from "./ui/Notifications";
import { PageSheets } from "./ui/Sheet";
import { ProtectionStatus } from "./pages/protection";
import { mainWindow } from "./main-window";
import { DesktopMenus } from "./menus";
import { followAgents } from "./pages/agents";
import { cancelConfirmations } from "./confirm";
import { Overview } from "./Overview";
import { Models } from "./Models";
import { Agents } from "./Agents";
import { Usage, usageSelection, type UsageCache } from "./Usage";
import { RestartButton } from "./settings/Updates";
import { checkForUpdates, checks, startUpdates } from "./settings/update-state";
import { createMenuNavigation, Settings, WorkspaceDialog } from "./Settings";

const compact = () => windowSize().width <= 620;
const sidebarWidth = () => {
  const width = windowSize().width;
  if (width <= 440) return 56;
  if (width <= 620) return 68;
  return width <= 780 ? 172 : 196;
};

// Keep the page and its heading on the same 960-point column. Only the
// header's trailing edge needs clearance for native window controls.
function pageInset() {
  const width = windowSize().width;
  return Math.max(width < 768 ? 12 : 24, (width - sidebarWidth() - 960) / 2);
}

const navigationIcons = { overview: icons.layoutGrid, agents: icons.bot, usage: icons.chartNoAxesColumn, models: icons.boxes, settings: icons.settings };

const appIcon = () => platform.os === "macos" && colorScheme() === "dark" ? darkIcon : lightIcon;

function Brand() {
  return (
    <View class="min-h-[38px] flex-row items-center gap-2" classList={{ "justify-center": compact() }}>
      <Image src={appIcon()} class="size-9" />
      <If when={!compact()}>
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-semibold text-foreground max-[780px]:text-xs">Private AI Proxy</Text>
          <Text class="text-xs text-muted-foreground">by dstack TEE</Text>
        </View>
      </If>
    </View>
  );
}

function Login() {
  const password = signal("");
  const failure = signal("");
  const busy = signal(false);
  async function submit() {
    if (busy() || !password()) return;
    busy.set(true);
    notify("");
    failure.set("");
    try {
      await signIn(password());
    } catch (error) {
      failure.set(errorMessage(error));
    } finally {
      password.set("");
      busy.set(false);
    }
  }
  return (
    <Scroll class="flex-1" contentClass="grow items-center justify-center p-5">
      <View class="w-full max-w-sm gap-5 rounded-(--radius-card) border border-border bg-card p-6 shadow-sm">
        <View class="gap-3">
          <Image src={appIcon()} class="size-10" />
          <Text class="text-lg font-medium text-foreground">Sign in to Private AI Proxy</Text>
          <Muted text="Enter the web UI password." />
        </View>
        <View class="gap-2">
          <Field autoFocus disabled={busy()} label="Password" value={password()} onChange={password.set} onSubmit={submit} secret />
          <If when={failure()}>
            <View class="flex-row items-center gap-2">
              <Text role="alert" class="min-w-0 flex-1 text-sm text-destructive">{failure()}</Text>
              <IconButton ghost size="sm" icon={icons.x} label="Dismiss" onPress={() => failure.set("")} />
            </View>
          </If>
        </View>
        <Button label={busy() ? "Signing in…" : "Sign In"} variant="primary" loading={busy()} onPress={submit} disabled={busy() || !password()} />
        <Text class="text-sm text-muted-foreground">Find the password in the desktop app under Settings › Web UI, or run <Text class="font-mono text-xs">pap web-ui password show</Text>.</Text>
      </View>
    </Scroll>
  );
}

function Navigation(props: { usageCache: UsageCache }) {
  const selectTab = (next: Page) => {
    navigate(next, next === "usage" ? usageSelection(props.usageCache)?.filters : undefined);
  };
  return (
    <View style={{ width: sidebarWidth() }} class="gap-0.5 border-r border-sidebar-border bg-sidebar px-2">
      <View desktop={{ windowDrag: true }} class="mb-5" classList={{ "pl-1.5": !compact() }} style={{ paddingTop: titleBar().left > 0 ? titleBar().height : 12 }}>
        <Brand />
      </View>
      <Each of={pages}>{(item) => (
        <PressTarget onPress={() => selectTab(item())} selected={page() === item()} accessibilityLabel={titles[item()]}
          class="h-(--height-nav) flex-row items-center gap-2.5 rounded-(--radius-nav) px-2.5 hover:bg-sidebar-accent"
          classList={{ "bg-sidebar-accent": page() === item(), "justify-center": compact() }}>
          <Icon source={navigationIcons[item()]} />
          <If when={!compact()}><Text class="text-sm text-foreground" classList={{ "font-semibold": page() === item() }}>{titles[item()]}</Text></If>
        </PressTarget>
      )}</Each>
      <View class="mt-auto items-center pb-3">
        <RestartButton sidebar compact={windowSize().width <= 780} />
      </View>
    </View>
  );
}

function PageContent(props: { children: JSX.Element }) {
  return (
    <Scroll class="flex-1">
      <View class="gap-4 py-4" style={{ paddingLeft: pageInset(), paddingRight: pageInset() }}>
        <If when={page() !== "overview" && backendUnavailable()}>
          <Card title="Background service unavailable">
            <Muted text={state().error ?? "Reconnect to refresh the proxy status."} />
            <Button label="Reconnect" loading={startingBackend()} onPress={() => void startBackend()} />
          </Card>
        </If>
        {props.children}
      </View>
    </Scroll>
  );
}

function Workspace(props: { focus?: () => void }) {
  cleanup(startUpdates(api, checks()));
  effect(() => {
    if (backendConnected()) untracked(() => void checkForUpdates());
  });
  cleanup(cancelConfirmations);
  followAgents();
  const usageCache: UsageCache = {};
  const { request, resume, registerPageSheet } = createMenuNavigation();
  effect(resume);
  if (isWeb) keymap.bind("mod+,", () => request("settings"));
  if (props.focus) DesktopMenus(props.focus, request);
  return (
    <View class="flex-1 flex-row">
      <Head title={`${titles[page()]} · Private AI Proxy`} />
      <Navigation usageCache={usageCache} />
      <View class="flex-1 bg-background">
        <View desktop={{ windowDrag: true }} class="justify-center pt-2" style={{
          minHeight: Math.max(56, titleBar().height),
          paddingLeft: pageInset(),
          paddingRight: Math.max(pageInset(), titleBar().right + 12),
        }}>
          <View class="flex-row flex-wrap items-center justify-between gap-x-2 gap-y-1">
            <Text role="header" class="text-xl font-semibold text-foreground">{titles[page()]}</Text>
            <If when={page() !== "overview"}><ProtectionStatus /></If>
          </View>
        </View>
        <PageSheets.Provider value={registerPageSheet}>
          <If when={page() === "overview"}><PageContent><Overview /></PageContent></If>
          <If when={page() === "agents"}><PageContent><Agents /></PageContent></If>
          <If when={page() === "usage"}><PageContent><Usage cache={usageCache} /></PageContent></If>
          <If when={page() === "models"}><PageContent><Models /></PageContent></If>
          <If when={page() === "settings"}><PageContent><Settings /></PageContent></If>
        </PageSheets.Provider>
      </View>
      <WorkspaceDialog />
    </View>
  );
}

function setupDesktopWindow() {
  const win = currentWindow();
  const focus = () => void mainWindow.focus(win).catch(report);
  cleanup(Application.on("reopen", focus));
  cleanup(UrlScheme.on("open", ({ url }) => {
    if (url === "org.dstack.private-ai-proxy://oauth/return") focus();
  }));
  cleanup(win.on("closePress", () => {
    if (status() === "ready") void api.closeWindow?.().catch(report);
    else Application.quit();
  }));
  // A login launch may already have hidden the window before startup failed.
  effect(() => { if (status() === "failed") focus(); });
  return focus;
}

function App() {
  const focus = isWeb ? undefined : setupDesktopWindow();
  let dispose = initialize();
  cleanup(() => dispose());
  const retry = () => {
    dispose();
    dispose = retryConnection();
  };
  return (
    <View class="flex-1 bg-background">
      <If when={status() !== "ready" && !isWeb}><View desktop={{ windowDrag: true }} style={{ height: titleBar().height }} /></If>
      <If when={status() === "loading"}><View class="m-auto"><Brand /></View></If>
      <If when={status() === "failed"}><View class="m-auto"><Button label="Try again" onPress={retry} /></View></If>
      <If when={status() === "signIn"}><Login /></If>
      <If when={status() === "ready"}><Workspace focus={focus} /></If>
      <Notifications />
    </View>
  );
}

mount(() => <Window id="main">{App}</Window>);
