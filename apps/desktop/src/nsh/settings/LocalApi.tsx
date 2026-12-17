import { cleanup, signal, View } from "nsh";
import type { JSX } from "nsh";
import { api, notify, refresh, state } from "../session";
import { Button, Card } from "../ui";
import { DEFAULT_LOCAL_API_CONFIG } from "../../shared/contracts";
import { maskClientKey } from "../../renderer/lib/format";
import { listenerDraft, listenerPort, localAddressKind } from "../../renderer/lib/local-api-config";
import { Code, confirm, failure, followSaved, List, Notice, operation, Row } from "./controls";
import { ListenerFields } from "./Listener";

const LOCAL_API_MIN_PORT = 1024;

/** The endpoint and token agents and tools use, and the listener behind them. */
export function LocalApi(): JSX.Element {
  /** `""` when the backend has no token; `undefined` until read. */
  const clientKey = signal<string | undefined>(undefined);
  const visible = signal(false);
  const keyOps = operation();
  const loadKey = () => api.getClientKey().then((key) => clientKey.set(key), (error: unknown) => keyOps.error.set(failure("Could not read the Local API token.", error)));
  void loadKey();
  cleanup(api.onClientKeyChange((available) => { if (available) void loadKey(); else clientKey.set(""); }));

  const draft = signal(listenerDraft(state().localApi));
  // A change saved elsewhere (CLI, settings file, reset) replaces the form;
  // other state updates keep what the user is typing.
  followSaved(() => state().localApi, (saved) => draft.set(listenerDraft(saved)));
  const saving = operation();
  const frozen = () => state().status === "verifying";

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
    clientKey.set(await api.rotateClientKey());
    visible.set(true);
  });
  const save = () => saving.run(async () => {
    const current = draft();
    const port = listenerPort(current, LOCAL_API_MIN_PORT);
    const kind = localAddressKind(current.listenAddress);
    const networkAccess = Boolean(kind && kind !== "loopback");
    if (networkAccess && !await confirm({
      title: "Allow network access?",
      message: `Listen on ${current.listenAddress}:${port}? The local API uses unencrypted HTTP. Only use a trusted network, and never expose this port to the internet.`,
      confirmLabel: "Allow and Save",
      destructive: true,
    })) return;
    await api.saveLocalApiConfig({ ...current, port, allowNetworkAccess: networkAccess });
    await refresh();
    notify("Local API settings saved");
  });

  return <View>
    <List>
      <Row title="Endpoint" description={state().endpointError ?? (state().proxyUrl ? undefined : "Not listening")}>
        <If when={Boolean(state().proxyUrl)}><Code text={state().proxyUrl ?? ""} /></If>
        <Button label="Copy" disabled={!state().proxyUrl} onPress={() => copy("Local API endpoint", state().proxyUrl)} />
      </Row>
      <Row title="API token" description={clientKey() === "" ? "The Local API token is unavailable. Rotate it to restore access." : "Stays out of clipboard history where the platform allows."}>
        <If when={Boolean(clientKey())}><Code text={visible() ? clientKey() ?? "" : maskClientKey(clientKey() ?? "")} /></If>
        <Button label={visible() ? "Hide" : "Show"} disabled={!clientKey()} onPress={() => visible.set(!visible())} />
        <Button label="Copy" disabled={!clientKey()} onPress={() => copy("Local API token", clientKey(), true)} />
        <Button label="Rotate" variant="danger" disabled={frozen() || keyOps.busy()} onPress={() => void rotate()} />
      </Row>
    </List>
    <Notice text={keyOps.error()} />
    <View class="mt-4">
      <Card title="Listener">
        <ListenerFields value={draft()} clientHostNote="Optional host for client URLs and agent configs. Does not change the listener." onChange={(next) => draft.set(next)} />
        <Notice text={saving.error()} />
        <Notice tone="neutral" text={frozen() ? "Settings are locked while protection verifies the service." : undefined} />
        <View class="mt-3 flex-row flex-wrap justify-end gap-2">
          <Button label="Use Default" disabled={frozen() || saving.busy()} onPress={() => draft.set(listenerDraft(DEFAULT_LOCAL_API_CONFIG))} />
          <Button label="Revert" disabled={saving.busy()} onPress={() => draft.set(listenerDraft(state().localApi))} />
          <Button label={saving.busy() ? "Saving…" : "Save"} variant="primary" loading={saving.busy()} disabled={frozen() || saving.busy()} onPress={() => void save()} />
        </View>
      </Card>
    </View>
  </View>;
}
