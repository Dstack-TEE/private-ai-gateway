import { cleanup, colorScheme, effect, Image, mount, Scroll, signal, Text, View, windowSize } from "nsh";
import { Application, currentWindow, Tray, Window } from "nsh/desktop";
import { Button, Switch } from "nsh/base";
import overview from "./icons/overview.svg";
import agents from "./icons/agents.svg";
import usage from "./icons/usage.svg";
import models from "./icons/models.svg";
import settings from "./icons/settings.svg";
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
import { startUpdates } from "./settings/update-state";
import { Settings } from "./Settings";

const titles = { overview: "Overview", agents: "Agents", usage: "Usage", models: "Models", settings: "Settings" };
const compact = () => windowSize().width <= 620;
const sidebarWidth = () => {
  const width = windowSize().width;
  if (width <= 440) return 56;
  if (width <= 620) return 68;
  return width <= 780 ? 154 : 196;
};

const icons = { overview, agents, usage, models, settings };

function Brand() {
  return (
    <View class="h-[38px] flex-row items-center gap-2" classList={{ "justify-center": compact() }}>
      <Image src={colorScheme() === "dark" ? darkIcon : lightIcon} class="h-9 w-9" />
      <If when={!compact()}>
        <View class="flex-1 gap-0.5">
          <Text class="text-sm font-semibold text-neutral-950 dark:text-white">Private AI Proxy</Text>
          <Text class="text-xs text-neutral-600 dark:text-neutral-400">by dstack TEE</Text>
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
      <View class="w-full max-w-sm gap-7 rounded-[26px] border border-neutral-200 bg-white p-6 shadow-sm dark:border-neutral-800 dark:bg-neutral-900">
        <View class="gap-3">
          <Image src={colorScheme() === "dark" ? darkIcon : lightIcon} class="size-10" />
          <Text class="text-lg font-medium text-neutral-950 dark:text-white">Sign in to Private AI Proxy</Text>
          <Muted text="Enter the web UI password." />
        </View>
        <Field autoFocus label="Password" value={password()} onChange={password.set} onSubmit={submit} secret />
        <Action label={busy() ? "Signing in…" : "Sign In"} kind="primary" onPress={submit} disabled={busy() || !password()} />
        <Text class="text-sm text-neutral-600 dark:text-neutral-400">Find the password in the desktop app under Settings › Web UI, or run <Text class="font-mono text-xs">pap web-ui password show</Text>.</Text>
      </View>
    </View>
  );
}

function Navigation() {
  return (
    <View style={{ width: sidebarWidth() }} class="gap-0.5 border-r border-neutral-200 bg-neutral-50 px-2 py-3 dark:border-neutral-800 dark:bg-neutral-900">
      <View class="mb-5 mx-1.5"><Brand /></View>
      <Each of={pages}>{(item) => (
        <Button onPress={() => navigate(item())} selected={page() === item()} accessibilityLabel={titles[item()]}
          class="h-9 flex-row items-center gap-2 rounded-[14px] px-3 hover:bg-neutral-100 dark:hover:bg-neutral-800"
          classList={{ "bg-neutral-100 dark:bg-neutral-800": page() === item(), "justify-center": compact() }}>
          <Image src={icons[item()]} style={{ width: 16, height: 16, tintColor: colorScheme() === "dark" ? "#fafafa" : "#171717" }} />
          <If when={!compact()}><Text class="text-sm text-neutral-950 dark:text-neutral-50">{titles[item()]}</Text></If>
        </Button>
      )}</Each>
    </View>
  );
}

const pending = signal(false);
async function toggle() {
  if (pending()) return;
  pending.set(true);
  try {
    const { operation } = state().protection.action;
    if (operation === "setUpProfile") {
      if (!isWeb) Window.get("main")?.focus();
      navigate("settings", "profile-setup");
      return;
    }
    if (operation === "stop") await api.stop();
    else await api.start(state().config);
    await refresh();
  } catch (error) {
    report(error);
  } finally {
    pending.set(false);
  }
}

function ProtectionHeader() {
  return (
    <View class="flex-row items-center gap-2">
      <Text class="text-xs font-semibold text-neutral-600 dark:text-neutral-400">{state().protection.title}</Text>
      <Switch checked={state().protection.action.operation === "stop"} accessibilityLabel="Protection"
        disabled={pending() || !state().protection.action.enabled} onChange={toggle} />
    </View>
  );
}

function Desktop() {
  const win = currentWindow();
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
        { label: protection.action.label, disabled: pending() || !protection.action.enabled, onSelect: toggle },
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
      <View class="flex-1">
        <View class="h-14 flex-row items-center justify-between gap-2 px-3 pt-2 md:px-6">
          <Text class="text-xl font-semibold text-neutral-950 dark:text-white">{titles[page()]}</Text>
          <If when={page() !== "overview"}><ProtectionHeader /></If>
        </View>
        <Scroll class="flex-1">
          <View class="gap-4 px-3 py-4 md:px-6">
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
            <If when={isWeb && page() === "settings"}><Action label="Sign Out" onPress={signOut} /></If>
          </View>
        </Scroll>
      </View>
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
    <View class="flex-1 bg-white dark:bg-neutral-950">
      <If when={notice()}>
        <View class="flex-row items-center gap-2 bg-neutral-50 px-4 py-2 dark:bg-neutral-900">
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
