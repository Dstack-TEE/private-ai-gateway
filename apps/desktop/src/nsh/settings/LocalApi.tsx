import { View } from "nsh";
import type { JSX } from "nsh";
import { api, applyState, notify, state } from "../session";
import { clientKeyView } from "../client-key";
import { Button, SheetContent } from "../ui";
import { DEFAULT_LOCAL_API_CONFIG } from "../../shared/contracts";
import { maskClientKey } from "../../shared/lib/format";
import { listenerDraft, listenerPort, localAddressKind } from "../../shared/lib/local-api-config";
import { Code, confirm, failure, Notice, SectionTitle, operation, Row } from "./controls";
import { ListenerFields, listenerAddress, listenerChanged, listenerForm } from "./Listener";

const LOCAL_API_MIN_PORT = 1024;

/** The endpoint and token agents and tools use, and the listener behind them. */
export function LocalApi(props: { onClose: () => void }): JSX.Element {
  const { key: clientKey, visible, toggle, unavailable, error, rotate: rotateKey } = clientKeyView();
  const keyOps = operation();
  const draft = listenerForm(() => state().localApi);
  const saving = operation();
  const disconnected = () => state().backendConnected === false;
  const frozen = () => disconnected() || state().status === "verifying";
  const tokenHint = () => disconnected() ? "The token is available when the background service is connected."
    : unavailable() ? "The Local API token is unavailable. Rotate it to restore access."
    : "Stays out of clipboard history where the platform allows.";

  const copy = (label: string, value: string | undefined, secret = false) => {
    if (!value) return;
    void api.copyText(value, secret).then(() => notify(`${label} copied`), (error: unknown) => keyOps.error.set(failure(`Could not copy the ${label.toLowerCase()}.`, error)));
  };
  const rotate = () => keyOps.run(async () => {
    if (!await confirm({
      title: "Rotate the Local API token?",
      message: "The old token stops working immediately. Update your tools with the new token. Agent credentials do not change. In-flight requests may be interrupted.",
      confirmLabel: "Rotate Token",
      destructive: true,
    })) return;
    await rotateKey();
  });
  const save = () => saving.run(async () => {
    const current = draft();
    const port = listenerPort(current, LOCAL_API_MIN_PORT);
    const kind = localAddressKind(current.listenAddress);
    const networkAccess = Boolean(kind && kind !== "loopback");
    if (networkAccess && !await confirm({
      title: "Allow network access?",
      message: `Listen on ${listenerAddress(current.listenAddress, port)}? The local API uses unencrypted HTTP. Only use a trusted network, and never expose this port to the internet.`,
      confirmLabel: "Allow and Save",
      destructive: true,
    })) return;
    await applyState(api.saveLocalApiConfig({ ...current, port, allowNetworkAccess: networkAccess }));
    draft.set(listenerDraft(state().localApi));
    notify("Local API settings saved");
  });

  const changed = () => listenerChanged(draft(), state().localApi);
  return <SheetContent footer={
    <>
      <Button label="Use Default" disabled={frozen() || saving.busy()} onPress={() => draft.set(listenerDraft(DEFAULT_LOCAL_API_CONFIG))} />
      <If when={changed() || saving.busy()} else={<Button label="Done" onPress={props.onClose} />}>
        <Button label="Revert" disabled={saving.busy()} onPress={() => { draft.set(listenerDraft(state().localApi)); saving.clear(); }} />
        <Button label={saving.busy() ? "Saving…" : "Save"} variant="primary" loading={saving.busy()} disabled={frozen() || saving.busy()} onPress={() => void save()} />
      </If>
    </>
  }>
    <View>
      <Row title="Endpoint" description={state().endpointError ?? (state().proxyUrl ? undefined : "Not listening")}>
        <If when={Boolean(state().proxyUrl)}><Code text={state().proxyUrl ?? ""} /></If>
        <Button label="Copy" disabled={!state().proxyUrl} onPress={() => copy("Local API endpoint", state().proxyUrl)} />
      </Row>
      <Row title="API token" description={tokenHint()}>
        <If when={Boolean(clientKey())}><Code text={visible() ? clientKey() ?? "" : maskClientKey(clientKey() ?? "")} /></If>
        <Button label={visible() ? "Hide" : "Show"} disabled={!clientKey()} onPress={toggle} />
        <Button label="Copy" disabled={!clientKey()} onPress={() => copy("Local API token", clientKey(), true)} />
        <Button label="Rotate" variant="danger" disabled={frozen() || keyOps.busy()} onPress={() => void rotate()} />
      </Row>
    </View>
    <Notice text={keyOps.error() ?? (error() ? failure("Could not read the Local API token.", error()) : undefined)} />
    <SectionTitle title="Listener" />
    <ListenerFields disabled={frozen() || saving.busy()} value={draft()} clientHostNote="Optional host for client URLs and agent configs. Does not change the listener." onChange={(next) => draft.set(next)} />
    <Notice text={saving.error()} />
    <Notice tone="neutral" text={state().status === "verifying" ? "Settings are locked while protection verifies the service." : undefined} />
  </SheetContent>;
}
