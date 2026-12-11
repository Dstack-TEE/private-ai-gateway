import React, { useState } from "react";
import { useMutation } from "@tanstack/react-query";
import { Check, Copy, Eye, EyeOff, RefreshCw } from "lucide-react";
import { Button } from "../components/ui/button";
import { ListenerFields } from "../components/listen-address";
import { listenerDraft, listenerPort, localAddressKind } from "../lib/local-api-config";
import { Hint } from "../components/hint";
import { Field, FieldGroup, FieldLabel, FieldError, FieldSeparator } from "../components/ui/field";
import { Item } from "../components/ui/item";
import { InputGroup, InputGroupInput, InputGroupAddon, InputGroupButton } from "../components/ui/input-group";
import { IconButton } from "../components/controls";
import { AppDialog, AppDialogBody, type DialogControl } from "../components/app-dialog";
import { useConfirm, useReportFailure } from "../components/confirm";
import { DialogFooter } from "../components/ui/dialog";
import { DEFAULT_LOCAL_API_CONFIG } from "../../shared/contracts";
import { maskClientKey } from "../lib/format";
import { desktopApi } from "../lib/environment";
import { errorMessage } from "../lib/error-message";
import { useShell } from "../lib/shell";
import { useSetAppState } from "../lib/use-app-state";
import { useCopy } from "../hooks/use-copy";
import { cn } from "../lib/utils";

export function LocalApiPanel(): React.JSX.Element {
  const { state: { proxyUrl }, clientKey, clientKeyVisible, toggleClientKey } = useShell();
  const endpointLabel = "Local API endpoint";
  const keyLabel = "Local API token";
  const reportFailure = useReportFailure();
  const { copy, isCopied, status } = useCopy((error, label) => reportFailure(`Could not copy the ${label}`, error));
  return (
    <div className="relative grid auto-rows-auto gap-3">
      <CopyRow title="Endpoint" copyLabel={endpointLabel} value={proxyUrl} copied={isCopied(proxyUrl)} onCopy={copy} />
      <CopyRow
        title="API token"
        copyLabel={keyLabel}
        value={clientKey || undefined}
        displayValue={clientKey ? (clientKeyVisible ? clientKey : maskClientKey(clientKey)) : undefined}
        ariaValue={clientKey ? (clientKeyVisible ? clientKey : "hidden") : undefined}
        copied={isCopied(clientKey)}
        onCopy={(label, value) => copy(label, value, true)}
      >
        <IconButton className="relative z-2 col-start-2 row-start-1 mr-3" label={clientKeyVisible ? "Hide Local API token" : "Show Local API token"} disabled={!clientKey} onClick={toggleClientKey}>{clientKeyVisible ? <EyeOff size={16} /> : <Eye size={16} />}</IconButton>
      </CopyRow>
      {status}
    </div>
  );
}

function CopyRow({
  title,
  copyLabel,
  value,
  displayValue = value,
  ariaValue = displayValue,
  copied,
  onCopy,
  children,
}: React.PropsWithChildren<{
  title: string;
  copyLabel: string;
  value?: string;
  displayValue?: string;
  ariaValue?: string;
  copied: boolean;
  onCopy(label: string, value: string): void;
}>): React.JSX.Element {
  // The row is one button that wraps its value, so a long endpoint stays
  // readable at narrow widths (WCAG 1.4.10); a control sits over its end, as
  // in the profile list. Its text is its name (WCAG 2.5.3 Label in Name); a
  // masked value is read as `ariaValue` instead.
  const masked = ariaValue !== displayValue;
  return (
    <Item variant="muted" size="xs" className="relative grid min-h-14 min-w-0 grid-cols-[minmax(0,1fr)_auto] gap-0 overflow-hidden p-0">
      <Button
        variant="ghost"
        className="col-span-full row-start-1 flex h-auto min-h-14 min-w-0 flex-col items-start justify-center gap-0.5 rounded-none border-0 bg-transparent focus-visible:ring-inset py-2.25 pr-[min(100px,40%)] pl-3 text-left whitespace-normal hover:bg-muted"
        disabled={!value}
        onClick={() => { if (value) onCopy(copyLabel, value); }}
      >
        <span className="text-xs font-normal text-muted-foreground">{title}</span>
        <code className="block w-full flex-none text-sm text-foreground wrap-anywhere" aria-hidden={masked || undefined}>{displayValue ?? "Unavailable"}</code>
        {masked && <span className="sr-only">{ariaValue ?? "Unavailable"}</span>}
        <span className={cn("absolute top-1/2 right-13.5 -translate-y-1/2 text-xs font-semibold text-muted-foreground opacity-0 transition-opacity duration-150 group-[:hover]/button:opacity-100 group-focus-visible/button:opacity-100", copied && "text-success opacity-100")}>{copied ? "Copied" : "Copy"}</span>
      </Button>
      {children}
    </Item>
  );
}

const LOCAL_API_MIN_PORT = 1024;

/** The window reports a failed read of the key. */
export function LocalApiDialog({ onClose, ...control }: DialogControl): React.JSX.Element {
  const { state, clientKey, clientKeyVisible, toggleClientKey, rotateClientKey } = useShell();
  const setState = useSetAppState();
  const frozen = state.status === "verifying";
  const [draft, setDraft] = useState(() => listenerDraft(state.localApi));
  const addressKind = localAddressKind(draft.listenAddress);
  const networkAccess = Boolean(addressKind && addressKind !== "loopback");
  const [error, setError] = useState<string>();
  const report = (failure: unknown) => setError(errorMessage(failure));
  const confirm = useConfirm();
  const { copy, isCopied, status } = useCopy(report);
  const rotate = useMutation({
    mutationFn: async () => {
      if (await confirm({
        title: "Rotate the Local API token?",
        message: "The old token stops working immediately. Update your tools with the new token. Agent credentials do not change. In-flight requests may be interrupted.",
        confirmLabel: "Rotate Token",
        destructive: true,
      })) await rotateClientKey();
    },
    onMutate: () => setError(undefined),
    onError: report,
  });
  // Resolves whether the settings were saved.
  const save = useMutation({
    mutationFn: async () => {
      const port = listenerPort(draft, LOCAL_API_MIN_PORT);
      if (networkAccess && !await confirm({
        title: "Allow network access?",
        message: `Listen on ${draft.listenAddress}:${port}? The local API uses unencrypted HTTP. Only use a trusted network, and never expose this port to the internet.`,
        confirmLabel: "Allow and Save",
        destructive: true,
      })) return false;
      setState(await desktopApi.saveLocalApiConfig({ ...draft, port, allowNetworkAccess: networkAccess }));
      return true;
    },
    onMutate: () => setError(undefined),
    onSuccess: (saved) => { if (saved) onClose(); },
    onError: report,
  });
  const saving = rotate.isPending || save.isPending;
  const copyKey = () => {
    setError(undefined);
    if (clientKey) copy("Local API token", clientKey, true);
  };
  return (
    <AppDialog {...control} title="Local API settings" className="sm:max-w-xl" dismissible={!saving} onClose={onClose}>
      <form className="flex min-h-0 flex-col gap-4" noValidate onSubmit={(event) => { event.preventDefault(); save.mutate(); }}>
        <AppDialogBody className="py-1">
          <FieldGroup>
          <ListenerFields idPrefix="local" value={draft} minPort={LOCAL_API_MIN_PORT} clientHostNote="Optional host for client URLs and agent configs. Does not change the listener." disabled={frozen || saving} onChange={setDraft} />
          <FieldSeparator />
          <Field>
            <FieldLabel htmlFor="local-client-key">Local API token</FieldLabel>
            <InputGroup>
              <InputGroupInput id="local-client-key" className="font-mono text-xs" type={clientKeyVisible ? "text" : "password"} value={clientKey ?? ""} readOnly />
              <InputGroupAddon align="inline-end">
                <Hint content={clientKeyVisible ? "Hide Local API token" : "Show Local API token"}><InputGroupButton size="icon-xs" aria-label={clientKeyVisible ? "Hide Local API token" : "Show Local API token"} onClick={toggleClientKey}>{clientKeyVisible ? <EyeOff /> : <Eye />}</InputGroupButton></Hint>
                <Hint content="Copy Local API token"><InputGroupButton size="icon-xs" aria-label="Copy Local API token" disabled={saving || !clientKey} onClick={copyKey}>{isCopied(clientKey) ? <Check /> : <Copy />}</InputGroupButton></Hint>
                <Hint content="Rotate token"><InputGroupButton size="icon-xs" aria-label="Rotate token" disabled={frozen || saving} onClick={() => rotate.mutate()}><RefreshCw /></InputGroupButton></Hint>
              </InputGroupAddon>
            </InputGroup>
            {clientKey === "" && <FieldError>The Local API token is unavailable. Rotate it to restore access.</FieldError>}
          </Field>
          </FieldGroup>
        </AppDialogBody>
        <FieldError>{error}</FieldError>
        {status}
        <DialogFooter>
          <Button type="button" variant="outline" className="sm:mr-auto" disabled={frozen || saving} onClick={() => setDraft(listenerDraft(DEFAULT_LOCAL_API_CONFIG))}>Use Default</Button>
          <Button type="button" variant="outline" onClick={onClose} disabled={saving}>{frozen ? "Done" : "Cancel"}</Button>
          <Button type="submit" variant="default" disabled={frozen || saving}>{saving ? "Saving…" : "Save"}</Button>
        </DialogFooter>
      </form>
    </AppDialog>
  );
}
