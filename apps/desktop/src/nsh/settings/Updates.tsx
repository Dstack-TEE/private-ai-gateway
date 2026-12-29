import { signal, Text, View } from "nsh";
import type { JSX } from "nsh";
import { Collapsible } from "nsh/base";
import { api, backendConnected, capabilities, isWeb, notify, protectionPending, report, resetSettings, resettingSettings, state } from "../session";
import { agentsView } from "../pages/agents";
import { Button, Icon, IconButton, icons, Segmented, PressTarget } from "../ui";
import type { AboutLink, CliRegistration } from "../../shared/contracts";
import { parentDirectory } from "../../shared/lib/format";
import { afterReset, changeChannel, checkForUpdates, checks, ready, restartable, restartToUpdate, statusLabel, updates } from "./update-state";
import { Code, confirm, failure, Link, List, Notice, operation, Row, SectionTitle } from "./controls";

const PRODUCT_NAME = "Private AI Proxy";
const confirmingRestart = signal(false);
/** The app restarts into a release it already downloaded; the web UI has the service install one. */
const UPDATE_LABEL = isWeb ? "Install Update" : "Restart to Update";

export function RestartButton(props: { sidebar?: boolean; compact?: boolean }): JSX.Element {
  async function restart() {
    const version = updates.info()?.version;
    if (confirmingRestart() || !restartable() || !version) return;
    confirmingRestart.set(true);
    try {
      if (await confirm({
        title: isWeb ? "Install update?" : "Restart to update?",
        message: `Version ${version} is ${isWeb ? "available" : "ready"}. Protection will pause during the restart and resume only after fresh verification. In-flight requests may be interrupted.`,
        confirmLabel: UPDATE_LABEL,
      })) await restartToUpdate(version);
    } finally {
      confirmingRestart.set(false);
    }
  }
  const onPress = () => void restart().catch(report);
  return <If when={restartable()}>
    <If when={props.compact} else={
      <Button label={UPDATE_LABEL} variant={props.sidebar ? "outline" : "primary"} icon={props.sidebar ? icons.rotateCw : undefined} disabled={confirmingRestart()} onPress={onPress} />
    }>
      <IconButton label={UPDATE_LABEL} icon={icons.rotateCw} disabled={confirmingRestart()} onPress={onPress} />
    </If>
  </If>;
}

/** About: the installed version with Check for Updates or the update button, and the project links. */
export function About(): JSX.Element {
  const ops = operation();
  const manual = () => {
    const info = updates.info();
    // The web UI keeps the command beside its button.
    return !updates.activity() && (isWeb || !ready()) && info?.version ? info : undefined;
  };
  const instructions = () => {
    const info = manual();
    if (!info || info.packageUrl) return undefined;
    return info.upgradeCommands.length ? info.upgradeCommands.join("\n") : info.downloadUrl ?? undefined;
  };
  const linkError = signal<string | undefined>(undefined);
  return <View>
    <SectionTitle title="About" />
    <List>
      <Row title={PRODUCT_NAME}>
        <Text class="text-sm font-medium tabular-nums text-card-foreground">{updates.installedVersion() ?? updates.info()?.currentVersion ? `v${updates.installedVersion() ?? updates.info()?.currentVersion}` : "Version unavailable"}</Text>
        <If when={isWeb || !restartable() || Boolean(updates.activity())}>
          <Text class="max-w-full select-text text-sm text-muted-foreground" role="status">{statusLabel()}</Text>
        </If>
        <RestartButton />
        <If when={!ready() && checks()}>
          <Button label="Check for Updates" disabled={Boolean(updates.activity())} onPress={() => void checkForUpdates()} />
        </If>
      </Row>
      <If when={ready() ? updates.info()?.releaseUrl : undefined}>
        {(url) => <Row title={`What’s new in ${updates.info()?.version ?? ""}`} description={url()} />}
      </If>
      <If when={manual()?.packageUrl}>
        {(url) => <Row title="Update with your AUR helper" description={url()} />}
      </If>
      <If when={instructions()}>
        {(text) => <Row title={manual()?.upgradeCommands.length ? (isWeb ? ready() ? "Or run:" : "Run:" : `Quit ${PRODUCT_NAME}, then run:`) : "Extract this archive into a new directory:"}>
          <Code text={text()} />
          <Button label="Copy" onPress={() => void api.copyText(text()).then(() => notify("Copied"), (error: unknown) => ops.error.set(failure("Could not copy.", error)))} />
        </Row>}
      </If>
      <Each of={ABOUT} key={(link) => link.target}>
        {(link) => <Link title={link().label} external onPress={() => void api.openAboutLink(link().target).catch((failed: unknown) => linkError.set(failure("Could not open the link.", failed)))} />}
      </Each>
    </List>
    <Notice text={ops.error()} />
    <Notice text={linkError()} />
  </View>;
}

/** The update channel, unless a package manager owns it. */
function ChannelRow(): JSX.Element {
  const ops = operation();
  const channelManaged = () => Boolean(updates.info()?.packageManagerChannel || updates.info()?.packageUrl);
  return <>
    <Row title="Update channel" description={channelManaged()
      ? updates.info()?.packageUrl ? "Stable releases from the Arch User Repository" : "Managed by your package repositories"
      : updates.info()?.channel === "beta" ? "Beta and stable releases" : "Stable releases"}>
      <If when={!channelManaged()}>
        <Segmented label="Update channel" value={updates.info()?.channel} options={[{ value: "stable", label: "Stable" }, { value: "beta", label: "Beta" }]}
          disabled={!updates.info()?.channel || Boolean(updates.activity())}
          onChange={(next) => { void ops.run(() => changeChannel(next)); }} />
      </If>
    </Row>
    <Notice text={ops.error()} />
  </>;
}

const ABOUT: ReadonlyArray<{ target: AboutLink; label: string }> = [
  { target: "documentation", label: "Documentation" },
  { target: "github", label: "GitHub" },
];

/** The pap command, the settings file, diagnostics and reset. */
export function Advanced(): JSX.Element {
  const ops = operation();
  const locked = () => !backendConnected() || protectionPending() || state().status === "verifying" || agentsView.changing();
  const confirmReset = async () => {
    const kept = [
      "Profiles and their credentials", "the Local API token", "usage history",
      ...capabilities.notifications ? ["system notification permission"] : [],
      ...capabilities.cliRegistration ? ["the pap command"] : [],
    ];
    const web = capabilities.webUi ? " The web UI turns off and its password is removed." : "";
    const confirmed = await confirm({
      title: "Reset settings?",
      message: `Protection stops, managed agents disconnect and settings return to their defaults.${web} ${kept.slice(0, -1).join(", ")}, and ${kept.at(-1)} are kept.`,
      confirmLabel: "Reset Settings",
      destructive: true,
    });
    if (confirmed && !locked()) await resetSettings(afterReset);
  };
  const open = signal(false);
  return <View class="mt-5">
    <Collapsible open={open()} content={
      <List>
        <If when={capabilities.nativeUpdates}><ChannelRow /></If>
        <If when={capabilities.cliRegistration}><CliCommand /></If>
        <If when={state().configFiles.configPath}>
          {(path) => <Row title="Settings file" description={`${path()}. API keys and the web UI password are in credentials.toml beside it.`}>
            <Button label="Copy Path" onPress={() => void api.copyText(path()).then(() => notify("Path copied"), (error: unknown) => ops.error.set(failure("Could not copy the path.", error)))} />
            <If when={!isWeb}>
              <Button label="Show in Folder" onPress={() => void api.revealSettingsFile().catch((error: unknown) => ops.error.set(failure("Could not show the settings file.", error)))} />
            </If>
          </Row>}
        </If>
        <Link action title={ops.busy() ? "Exporting diagnostics" : "Export diagnostics"} disabled={ops.busy() || resettingSettings()} onPress={() => void ops.run(() => api.saveDiagnosticsExport())} />
        <Link action title={resettingSettings() ? "Resetting settings…" : "Reset settings"} disabled={locked() || ops.busy()} onPress={() => void confirmReset()} />
      </List>
    }>
      <PressTarget expanded={open()} onPress={() => open.set(!open())}
        class="mb-2 h-9 flex-row items-center gap-1.5 self-start rounded-4xl px-2.5 hover:bg-muted">
        <View class={open() ? "rotate-90" : ""}><Icon source={icons.chevronRight} size={15} /></View>
        <Text class="text-sm font-medium text-foreground">Advanced</Text>
      </PressTarget>
    </Collapsible>
    <Notice text={ops.error()} />
  </View>;
}

function CliCommand(): JSX.Element {
  const registration = signal<CliRegistration | undefined>(undefined);
  const ops = operation();
  void api.getCliRegistration().then((next) => registration.set(next), report);
  const description = () => {
    const current = registration();
    if (!current) return "Command registration is unavailable.";
    const directory = parentDirectory(current.commandPath);
    if (current.systemManaged) return `Managed by the system package at ${directory}.`;
    if (!current.installed) return `Default location: ${directory}`;
    return current.onPath ? `Installed at ${directory}. This app can run pap; your terminal’s PATH may differ.` : `Installed at ${directory}. Add this directory to your terminal’s PATH.`;
  };
  return <>
    <Row title="pap command" description={description()}>
      <If when={registration() && !registration()?.systemManaged}>
        <Button label={ops.busy() ? "Working…" : registration()?.installed ? "Remove" : "Install"} loading={ops.busy()} onPress={() => void ops.run(async () => {
          const current = registration();
          if (current) registration.set(await api.setCliRegistration(!current.installed));
        })} />
      </If>
    </Row>
    <If when={registration()?.startupError}>{(error) => <Notice tone="warning" text={error()} />}</If>
    <Notice text={ops.error()} />
  </>;
}
