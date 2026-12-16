import { cleanup, colorScheme, effect, Image, mount, platform, Scroll, signal, Text, View, windowSize } from "nsh";
import { Application, currentWindow, Tray, Window } from "nsh/desktop";
import { Button } from "nsh/base";
import lightIcon from "../renderer/brand/app-icon-light.png";
import darkIcon from "../renderer/brand/app-icon-dark.png";
import protectedIcon from "../../assets/tray/protected.png";
import idleIcon from "../../assets/tray/unprotected.png";
import { api, initialize, isWeb, navigate, notice, notify, page, pages, refresh, report, signIn, signOut, state, status, type Page } from "./session";
import { Action, Card, Field, Muted } from "./ui";
import { Overview } from "./Overview";
import { Models } from "./Models";
import { Agents } from "./Agents";
import { Usage } from "./Usage";
import { startUpdates } from "./settings/updates";
import { Settings } from "./Settings";

const titles = { overview: "Overview", agents: "Agents", usage: "Usage", models: "Models", settings: "Settings" };
const compact = () => windowSize().width < 720;

function Brand() {
  return (
    <View class="flex-row items-center gap-2">
      <Image src={colorScheme() === "dark" ? darkIcon : lightIcon} class="h-9 w-9" />
      <Text class="text-base font-semibold text-slate-950 dark:text-white">Private AI Proxy</Text>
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
      <View class="w-full max-w-sm">
        <Card>
          <Brand />
          <Field label="Web UI password" value={password()} onChange={password.set} onSubmit={submit} secret />
          <Action label={busy() ? "Signing in…" : "Sign in"} kind="primary" onPress={submit} disabled={busy() || !password()} />
        </Card>
      </View>
    </View>
  );
}

function Navigation() {
  return (
    <View class="gap-1 border-slate-200 bg-white p-3 dark:border-slate-800 dark:bg-slate-900"
      classList={{ "flex-row flex-wrap border-b": compact(), "w-56 border-r": !compact() }}>
      <If when={!compact()}><View class="px-2 py-4"><Brand /></View></If>
      <Each of={pages}>{(item) => (
        <Button onPress={() => navigate(item())} selected={page() === item()}
          class="rounded-lg px-3 py-2 hover:bg-slate-100 dark:hover:bg-slate-800"
          classList={{ "bg-indigo-50 dark:bg-indigo-950": page() === item() }}>
          <Text class="font-medium text-sm" classList={{
            "text-indigo-700 dark:text-indigo-300": page() === item(),
            "text-slate-700 dark:text-slate-300": page() !== item(),
          }}>{titles[item()]}</Text>
        </Button>
      )}</Each>
      <If when={!compact()}><View class="flex-1" /></If>
      <If when={isWeb}><Action label="Sign out" onPress={signOut} /></If>
    </View>
  );
}

function Desktop() {
  const win = currentWindow();
  function show(target: Page) {
    win.focus();
    navigate(target);
  }
  async function toggle() {
    try {
      const { operation } = state().protection.action;
      if (operation === "setUpProfile") {
        win.focus();
        navigate("settings", "profiles");
        return;
      }
      if (operation === "stop") await api.stop();
      else await api.start(state().config);
      await refresh();
    } catch (error) {
      win.focus();
      report(error);
    }
  }
  cleanup(Application.on("reopen", () => win.focus()));
  cleanup(win.on("closePress", () => {
    // Linux panels may have no StatusNotifier host to restore the window.
    if (platform.os === "linux") Application.quit();
    else win.hide();
  }));
  effect(() => {
    const protection = state().protection;
    Tray.set({
      icon: protection.phase === "protected" ? protectedIcon : idleIcon,
      tooltip: "Private AI Proxy · " + protection.title,
      onClick: () => win.focus(),
      menu: [
        { label: "Show Private AI Proxy", onSelect: () => win.focus() },
        { label: protection.action.label, disabled: !protection.action.enabled, onSelect: toggle },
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
    <View class="flex-1" classList={{ "flex-row": !compact() }}>
      <Navigation />
      <Scroll class="flex-1">
        <View class="mx-auto w-full max-w-5xl gap-5 p-4 md:p-8">
          <Text class="text-2xl font-semibold text-slate-950 dark:text-white">{titles[page()]}</Text>
          <If when={state().backendConnected === false}>
            <Card title="Background service unavailable">
              <Muted text={state().error ?? "Reconnect to refresh the proxy status."} />
              <Action label="Reconnect" onPress={() => void api.startBackendService().then(refresh).catch(report)} />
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
  );
}

function App() {
  let dispose = initialize();
  cleanup(() => dispose());
  const retry = () => {
    dispose();
    notify("");
    status.set("loading");
    dispose = initialize();
  };
  return (
    <View class="flex-1 bg-slate-50 dark:bg-slate-950">
      <If when={notice()}>
        <View class="flex-row items-center gap-2 bg-indigo-50 px-4 py-2 dark:bg-indigo-950">
          <View class="flex-1"><Muted text={notice()} /></View>
          <Action label="Dismiss" onPress={() => notify("")} />
        </View>
      </If>
      <If when={status() === "loading"}><View class="m-auto"><Brand /></View></If>
      <If when={status() === "failed"}><Action label="Try again" onPress={retry} /></If>
      <If when={status() === "signIn"}><Login /></If>
      <If when={status() === "ready"}><Workspace /></If>
    </View>
  );
}

mount(() => <Window id="main">{App}</Window>);
