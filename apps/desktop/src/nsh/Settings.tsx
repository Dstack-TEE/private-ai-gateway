import { View } from "nsh";
import type { JSX } from "nsh";
import { capabilities, isWeb, navigate, page, section, setPanel, signOut, state, status, type Destination } from "./session";
import { Button, providerMarks, SheetContent, SheetFrame } from "./ui";
import { serviceHost } from "../shared/lib/format";
import { activeProfile, profileIsAvailable } from "../shared/lib/protection";
import { Link, List, Notice, Row, SectionTitle } from "./settings/controls";
import { General } from "./settings/General";
import { Profiles } from "./settings/Profiles";
import { LocalApi } from "./settings/LocalApi";
import { WebUi, webUiSummary } from "./settings/WebUi";
import { Privacy } from "./settings/Privacy";
import { Permissions } from "./settings/Permissions";
import { About, Advanced } from "./settings/Updates";

const SETTINGS_DIALOGS = [
  { id: "profiles", title: "Profiles" },
  { id: "local-api", title: "Local API settings" },
  { id: "web-ui", title: "Web UI settings" },
  { id: "notifications", title: "Notifications" },
  { id: "privacy", title: "Privacy verification" },
] as const;

function activeDialog() {
  const id = section() === "profile-setup" ? "profiles" : section();
  if (id === "web-ui" && !capabilities.webUi) return;
  if (id === "notifications" && !capabilities.notifications) return;
  return SETTINGS_DIALOGS.find((entry) => entry.id === id);
}

/** Defer navigation until the editor closes. Both profile commands share one sheet. */
export function createMenuNavigation() {
  let pending: Destination | undefined;
  let pageSheetOpen = false;
  function registerPageSheet() {
    const origin = page();
    pageSheetOpen = true;
    return () => {
      pageSheetOpen = false;
      if (status() === "ready" && page() === origin) resume();
      else pending = undefined;
    };
  }
  function request(target: Destination) {
    const dialog = activeDialog();
    const profiles = target === "profiles" || target === "profile-setup";
    if (dialog || pageSheetOpen) pending = profiles && dialog?.id === "profiles" ? undefined : target;
    else if (profiles) setPanel(target);
    else navigate(target);
  }
  function resume() {
    if (activeDialog() || pageSheetOpen || !pending) return;
    const target = pending;
    pending = undefined;
    request(target);
  }
  return { request, resume, registerPageSheet };
}

function profileSummary(): string {
  const current = state();
  const profile = activeProfile(current);
  if (!profile) return "No provider configured";
  const status = current.protection.phase === "protected" ? "Protected" : profileIsAvailable(profile, current) ? "Ready" : "Sign in or add an API key";
  return `${profile.name} · ${serviceHost(profile.remoteUrl)} · ${status}`;
}

export function Settings(): JSX.Element {
  return <View class="mx-auto w-full max-w-230">
    <Notice text={state().configFiles.error && `Settings file not applied\n${state().configFiles.error}\nThe previous settings stay in effect until the file is fixed.`} />
    <Notice tone="warning" text={state().configFiles.warnings.length ? `Check your settings\n${state().configFiles.warnings.join("\n")}` : undefined} />

    <General />

    <SectionTitle title="Connections" />
    <List>
      <Link title="Profiles" mark={providerMarks[activeProfile(state())?.provider ?? "custom"]} description={profileSummary()} disabled={state().protection.phase === "starting"} onPress={() => setPanel("profiles")} />
      <Link title="Local API" description="Listener and client access" onPress={() => setPanel("local-api")} />
      <If when={capabilities.webUi}>
        <Link title="Web UI" description={webUiSummary(state().webUi)} onPress={() => setPanel("web-ui")} />
      </If>
      <If when={isWeb}>
        <Row title="This browser" description="Signing out ends this browser session. Sign in again with the web UI password."><Button label="Sign Out" onPress={signOut} /></Row>
      </If>
    </List>

    <Advanced />

    <View class="mt-5"><About /></View>
  </View>;
}

export function WorkspaceDialog(): JSX.Element {
  const close = () => setPanel("");
  return <If when={activeDialog()}>
    {(dialog) => <If when={dialog().id === "profiles"} else={
      <SheetFrame open title={dialog().title} onClose={close}>
        <If when={dialog().id === "local-api"}><LocalApi onClose={close} /></If>
        <If when={dialog().id === "web-ui"}><WebUi onClose={close} /></If>
        <If when={dialog().id === "notifications" || dialog().id === "privacy"}>
          <SheetContent footer={<Button label="Done" onPress={close} />}>
            <If when={dialog().id === "notifications"} else={<Privacy />}><Permissions /></If>
          </SheetContent>
        </If>
      </SheetFrame>
    }>
      <Profiles onClose={close} />
    </If>}
  </If>;
}
