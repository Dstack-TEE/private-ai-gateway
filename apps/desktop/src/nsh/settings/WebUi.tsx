import { signal, View } from "nsh";
import type { JSX } from "nsh";
import { api, applyState, isWeb, notify, state } from "../session";
import { Button, SheetContent, Field } from "../ui";
import { DEFAULT_WEB_UI_CONFIG, WEB_UI_PASSWORD_MIN_LENGTH, type WebUiConfig, type WebUiStatus } from "../../shared/contracts";
import { AuthoredError } from "../../shared/lib/error-message";
import { listenerDraft, listenerPort, localAddressKind } from "../../shared/lib/local-api-config";
import { Code, confirm, failure, Notice, SectionTitle, operation, Row, Toggle } from "./controls";
import { ListenerFields, listenerAddress, listenerChanged, listenerForm } from "./Listener";

const WEB_UI_MIN_PORT = 1;

/** The saved settings behind a status, without listener results. */
function webUiConfig({ enabled, listenAddress, allowNetworkAccess, port, clientHost }: WebUiStatus): WebUiConfig {
  return { enabled, listenAddress, allowNetworkAccess, port, clientHost };
}

function sameConfig(left: WebUiConfig, right: WebUiConfig): boolean {
  return left.enabled === right.enabled && left.listenAddress === right.listenAddress
    && left.port === right.port && (left.clientHost ?? "") === (right.clientHost ?? "");
}

/** One scannable line for the listener, as the original Settings row. */
export function webUiSummary(status: WebUiStatus): string {
  if (!status.enabled) return "Off";
  if (!status.url) return status.error ?? "Starting…";
  const network = localAddressKind(status.listenAddress) !== "loopback";
  return `${listenerAddress(status.listenAddress, status.port)} · ${network ? "Network access over unencrypted HTTP" : "This device only"}`;
}

/**
 * The service-hosted browser UI. Browsers never see the password; the
 * desktop app and the CLI manage it.
 */
export function WebUi(props: { onClose: () => void }): JSX.Element {
  const draft = listenerForm(() => webUiConfig(state().webUi));
  /** The saved password; `null` while only an earlier version's hash is kept. */
  const savedPassword = signal<string | null | undefined>(undefined);
  /** What the user typed; `undefined` until they edit the password. */
  const passwordDraft = signal<string | undefined>(undefined);
  const passwordShown = signal(false);
  const saving = operation();
  const passwordOps = operation();
  const busy = () => saving.busy() || passwordOps.busy();
  if (!isWeb) void api.getWebUiPassword().then((value) => savedPassword.update((current) => current === undefined ? value : current), (error: unknown) => passwordOps.error.set(failure("Could not read the web UI password.", error)));
  const password = () => passwordDraft() ?? savedPassword() ?? "";

  const generate = () => passwordOps.run(async () => {
    if (!await confirm({ title: "Generate a new web UI password?", message: "Every browser is signed out.", confirmLabel: "Generate New Password", destructive: true })) return;
    savedPassword.set(await api.rotateWebUiPassword());
    passwordDraft.set(undefined);
    passwordShown.set(true);
  });
  const copyPassword = () => passwordOps.run(async () => {
    await api.copyText(password(), true);
    notify("Web UI password copied");
  });
  const save = () => saving.run(async () => {
    const current = draft();
    const typed = passwordDraft();
    const port = listenerPort(current, WEB_UI_MIN_PORT);
    const passwordChanged = typed !== undefined && typed !== (savedPassword() ?? "");
    if (passwordChanged && [...typed].length < WEB_UI_PASSWORD_MIN_LENGTH) {
      throw new AuthoredError(`Use a password of at least ${WEB_UI_PASSWORD_MIN_LENGTH} characters.`);
    }
    const kind = localAddressKind(current.listenAddress);
    const networkAccess = Boolean(kind && kind !== "loopback");
    const config: WebUiConfig = { ...current, port, allowNetworkAccess: networkAccess };
    const status = state().webUi;
    const configChanged = !sameConfig(config, webUiConfig(status));
    if (configChanged && networkAccess && !await confirm({
      title: "Allow network access?",
      message: `Listen on ${listenerAddress(current.listenAddress, port)}? The web UI uses unencrypted HTTP, and a signed-in browser can change every setting and read the client key. Only use a trusted network, and never expose this port to the internet. An SSH tunnel or Tailscale is safer.`,
      confirmLabel: "Allow and Save",
      destructive: true,
    })) return;
    if (isWeb && status.enabled && !config.enabled && !await confirm({
      title: "Turn off the web UI?",
      message: "This browser session ends now. Turn the web UI on again from the desktop app or with pap settings set web-ui.enabled true.",
      confirmLabel: "Turn Off",
    })) return;
    if (passwordChanged) {
      await applyState(api.setWebUiPassword(typed));
      savedPassword.set(typed);
      passwordDraft.set(undefined);
    }
    if (configChanged) await applyState(api.saveWebUi(config));
    draft.set(listenerDraft(webUiConfig(state().webUi)));
    notify("Web UI settings saved");
  });

  const changed = () => listenerChanged(draft(), state().webUi) || draft().enabled !== state().webUi.enabled
    || (passwordDraft() !== undefined && passwordDraft() !== (savedPassword() ?? ""));
  return <SheetContent footer={
    <>
      <Button label="Use Default" disabled={saving.busy()} onPress={() => draft.set({ ...listenerDraft(DEFAULT_WEB_UI_CONFIG), enabled: draft().enabled })} />
      <If when={changed() || saving.busy()} else={<Button label="Done" onPress={props.onClose} />}>
        <Button label="Revert" disabled={busy()} onPress={() => { draft.set(listenerDraft(webUiConfig(state().webUi))); passwordDraft.set(undefined); saving.clear(); }} />
        <Button label={saving.busy() ? "Saving…" : "Save"} variant="primary" loading={saving.busy()} disabled={busy()} onPress={() => void save()} />
      </If>
    </>
  }>
    <View>
      <Row title="Status" description={webUiSummary(state().webUi)}>
        <If when={!isWeb && Boolean(state().webUi.url)}>
          <Code text={state().webUi.url ?? ""} />
          <Button label="Open in Browser" onPress={() => void api.openWebUi().catch((error: unknown) => saving.error.set(failure("Could not open the web UI.", error)))} />
        </If>
      </Row>
      <Toggle title="Web UI" description="Takes effect when you save." checked={draft().enabled} disabled={saving.busy()} onToggle={() => draft.set({ ...draft(), enabled: !draft().enabled })} />
    </View>
    <SectionTitle title="Listener" />
    <ListenerFields disabled={saving.busy()} value={draft()} access="are protected only by the web UI password" clientHostNote="Optional host shown in the web UI address. Does not change the listener." onChange={(next) => draft.set(next)} />
    <If when={!isWeb}>
      <View class="mt-5">
        <Field disabled={busy()} label="Password" secret={!passwordShown()} value={password()} placeholder={savedPassword() === null ? "Hidden" : `At least ${WEB_UI_PASSWORD_MIN_LENGTH} characters`} onChange={(next) => passwordDraft.set(next)} />
        <View class="mt-2 flex-row flex-wrap justify-end gap-2">
          <Button label={passwordShown() ? "Hide" : "Show"} disabled={!password()} onPress={() => passwordShown.set(!passwordShown())} />
          <Button label="Copy" disabled={!password() || passwordOps.busy()} onPress={() => void copyPassword()} />
          <Button label="Generate New Password" variant="danger" disabled={busy()} onPress={() => void generate()} />
        </View>
        <Notice text={passwordOps.error()} />
      </View>
    </If>
    <Notice text={saving.error()} />
  </SheetContent>;
}
