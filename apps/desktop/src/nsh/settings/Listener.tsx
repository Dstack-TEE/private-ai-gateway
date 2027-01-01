import { computed, linkedSignal, resource, Text, View } from "nsh";
import type { JSX } from "nsh";
import { Select } from "nsh/base";
import { api } from "../session";
import { Field, Muted } from "../ui";
import type { ListenConfig } from "../../shared/contracts";
import { listenerDraft, localAddressKind, type ListenerDraft } from "../../shared/lib/local-api-config";
import { Notice } from "./controls";

/** Bracket IPv6 literals so the port is unambiguous. */
export function listenerAddress(address: string, port: number): string {
  const host = address.includes(":") ? "[" + address + "]" : address;
  return host + ":" + port;
}

/** Keep edits until the saved listener itself changes, including changes from the CLI. */
export function listenerForm<T extends ListenConfig>(saved: () => T) {
  const config = computed(saved, { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) });
  return linkedSignal(() => listenerDraft(config()));
}

export function listenerChanged(draft: ListenerDraft, saved: ListenConfig): boolean {
  return draft.listenAddress !== saved.listenAddress || draft.port !== String(saved.port)
    || (draft.clientHost ?? "") !== (saved.clientHost ?? "");
}

/**
 * Listen address, port and client host shared by the Local API and the web
 * UI; `listenerPort` checks them on save.
 */
export function ListenerFields<Draft extends ListenerDraft>(props: {
  value: Draft;
  disabled: boolean;
  /** Completes the network warning: "Requests use unencrypted HTTP and …". */
  access?: string;
  clientHostNote: string;
  onChange: (value: Draft) => void;
}): JSX.Element {
  const addresses = resource(() => api.listListenAddresses());
  const update = <Key extends keyof Draft>(key: Key, next: Draft[Key]) => props.onChange({ ...props.value, [key]: next });
  const kind = () => localAddressKind(props.value.listenAddress);
  const suggestions = () => [...new Set(["127.0.0.1", "::1", ...(addresses() ?? []).map((item) => item.address), "0.0.0.0", "::"])];
  const nameOf = (address: string) => address === "0.0.0.0" || address === "::" ? "All interfaces" : addresses()?.find((item) => item.address === address)?.name;
  return <View class="@container/listener gap-3">
    <View class="flex-row flex-wrap items-end gap-3">
      <View class="min-w-36 flex-1">
        <Field disabled={props.disabled} label="Listen address" value={props.value.listenAddress} placeholder="127.0.0.1" onChange={(next) => update("listenAddress", next.trim())} />
      </View>
      {/* Typed addresses stay free-form; the menu offers this device's interfaces, as the original combobox did. */}
      <Select
        accessibilityLabel="Choose listen address"
        disabled={props.disabled}
        searchable
        searchPlaceholder="Filter addresses"
        empty={<Text class="p-2 text-sm text-muted-foreground">No matching address. You can enter an IP address.</Text>}
        items={suggestions().map((address) => ({ value: address, title: nameOf(address) ? `${address} · ${nameOf(address)}` : address }))}
        value={suggestions().includes(props.value.listenAddress) ? props.value.listenAddress : null}
        onChange={({ value }) => { if (value) update("listenAddress", value); }}
        trigger={<View class="h-9 flex-row items-center rounded-(--radius-control) border border-input bg-muted px-3 hover:bg-accent"><Text class="text-sm text-foreground">Choose…</Text></View>}
        popupClass="min-w-64 rounded-lg border border-border bg-popover shadow-lg"
        searchClass="h-9 px-3 text-sm text-popover-foreground"
        itemClass="px-3 py-1.5 text-sm text-popover-foreground hover:bg-accent focus:bg-accent"
      />
      <View class="w-28 @max-[440px]/listener:grow">
        <Field disabled={props.disabled} label="Port" value={props.value.port} placeholder="4180" onChange={(next) => update("port", next)} />
      </View>
    </View>
    <If when={Boolean(addresses.error())}><Muted text="Network interfaces unavailable. Enter an IP address manually." /></If>
    <If when={Boolean(kind()) && kind() !== "loopback"}>
      <Notice tone="warning" text={`Other devices can connect. Requests use unencrypted HTTP and ${props.access ?? "need the Local API token"}. Only use a trusted network, and never expose this port to the internet.`} />
    </If>
    <Field disabled={props.disabled} label="Client host" value={props.value.clientHost ?? ""} placeholder="Same as listen address" onChange={(next) => update("clientHost", (next.trim() || undefined) as Draft["clientHost"])} />
    <Muted text={kind() === "unspecified" ? "Required for all-interface listeners. Use an address reachable by your clients." : props.clientHostNote} />
  </View>;
}
