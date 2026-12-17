import React, { useRef, useState } from "react";
import { skipToken, useIsMutating, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useAccountLogin } from "../lib/use-account-login";
import { afterVerification, useSetAppState } from "../lib/use-app-state";
import { AccountTools, useAccountBalance } from "../components/account-tools";
import { accountBalanceQuery, balanceCacheKey } from "../lib/account-balance";
import { ToggleGroup, ToggleGroupItem } from "../components/ui/toggle-group";
import { AuthoredError, errorMessage } from "../lib/error-message";
import { useCopy } from "../hooks/use-copy";
import { Check, Copy, ExternalLink, LoaderCircle, Pencil, Plus, TriangleAlert, Trash2 } from "lucide-react";
import { Button, buttonVariants } from "../components/ui/button";
import { ActionItem } from "../components/action-item";
import { Tabs, TabsList, TabsTrigger, TabsContent } from "../components/ui/tabs";
import { PROFILE_TRANSFER, ProfileTransfer } from "../components/maintenance";
import { Field, FieldContent, FieldDescription, FieldError, FieldGroup, FieldLabel } from "../components/ui/field";
import { Alert, AlertDescription } from "../components/ui/alert";
import { Input } from "../components/ui/input";
import { ItemActions, ItemContent, ItemDescription, ItemGroup, ItemTitle } from "../components/ui/item";
import { IconButton, SwitchControl } from "../components/controls";
import { AppDialog, AppDialogBody, useDialog, type DialogControl } from "../components/app-dialog";
import { useConfirm, type Confirmation } from "../components/confirm";
import { DialogFooter } from "../components/ui/dialog";
import { FormField } from "../components/settings";
import { ChoiceSelect } from "../components/choice-select";
import { DEFAULT_SERVICE_PROVIDER, SERVICE_PROVIDERS, type AccountBalanceTarget, type AccountFunding, type ConfidentialProfile, type ConfidentialProfileInput, type LoginPresentation, type ServiceProvider } from "../../shared/contracts";
import { desktopApi, distributionCapabilities, web } from "../lib/environment";
import { activeProfile, profileIsAvailable } from "../lib/protection";
import { useShell } from "../lib/shell";
import { ServiceLogo } from "../components/brand";
import { serviceHost } from "../lib/format";
import { cn } from "../lib/utils";

export function ProfilesDialog({ repair, onClose, ...control }: {
  /** Opens the active profile's editor on top, for protection that needs its credential. */
  repair: boolean;
} & DialogControl): React.JSX.Element {
  const { state } = useShell();
  const setState = useSetAppState();
  const active = activeProfile(state);
  const editor = useDialog<{ profile?: ConfidentialProfile }>(repair && active ? { profile: active } : undefined);
  const openedProfile = editor.payload?.profile;
  const liveProfile = openedProfile && state.profiles.find((profile) => profile.id === openedProfile.id);
  // Deleting the profile, in the editor or elsewhere, closes its editor, which
  // shows the profile as it was opened until it has closed.
  if (openedProfile && !liveProfile && editor.control.open) editor.control.onClose();
  const editingProfile = liveProfile ?? openedProfile;
  const newProfileButton = useRef<HTMLButtonElement>(null);
  const transferBusy = useIsMutating({ mutationKey: PROFILE_TRANSFER }) > 0;
  const [transfer, setTransfer] = useState<{ message: string; failed: boolean }>();
  const busy = state.status === "verifying";
  const frozen = busy || transferBusy;
  const activate = useMutation({
    mutationFn: async (profileId: string) => setState(await desktopApi.activateProfile(profileId)),
    onMutate: () => setTransfer(undefined),
    onSuccess: onClose,
  });
  const workingProfileId = activate.isPending ? activate.variables : undefined;
  const error = activate.error ? errorMessage(activate.error) : transfer?.failed ? transfer.message : undefined;
  const activeProfileAvailable = profileIsAvailable(active, state);
  const activeConnection = active && connectionRequirement(active);

  const select = (profile: ConfidentialProfile) => {
    if (profile.id === state.activeProfileId) onClose();
    // Protection restarts on the profile it switches to, which needs a
    // credential first: the backend refuses the switch, so set it up instead.
    else if (state.sessionActive && !profile.credentialSaved) editor.show({ profile });
    else activate.mutate(profile.id);
  };
  return (
    <AppDialog {...control} title="Profiles" className="h-[min(calc(100%-2rem),34rem)] sm:max-w-xl" dismissible={!workingProfileId && !transferBusy} onClose={onClose}>
      <p className="text-sm">Choose the provider used when protection starts.</p>
      {!activeProfileAvailable && (
        <p className="flex items-start gap-1.75 rounded-lg bg-warning/10 px-3 py-2.25 text-warning wrap-anywhere">
          <TriangleAlert size={15} aria-hidden="true" />
          {active ? `${activeConnection} for “${active.name}” to start protection.` : "Add a profile to start protection."}
        </p>
      )}
      {state.profiles.length > 0 && <ItemGroup className="min-h-0 flex-auto gap-0 overflow-auto rounded-2xl border bg-card" aria-label="Profiles">
        {state.profiles.map((profile) => {
          const selected = profile.id === state.activeProfileId;
          const working = profile.id === workingProfileId;
          const status = profileIsAvailable(profile, state) ? "Ready" : connectionRequirement(profile);
          // The edit button sits over the end of the row, which is one button.
          return (
            <div role="listitem" key={profile.id} className={cn("grid min-w-0 grid-cols-[minmax(0,1fr)_52px] items-center border-b last:border-b-0", selected && "bg-muted")}>
              <ActionItem
                className={cn("col-span-full row-start-1 min-w-0 flex-nowrap pr-17", selected && "hover:bg-transparent")}
                aria-current={selected || undefined}
                disabled={frozen || Boolean(workingProfileId)}
                onClick={() => select(profile)}
              >
                <ServiceLogo provider={profile.provider} size="large" />
                <ItemContent className="min-w-0 flex-1 basis-0 gap-0.5">
                  <ItemTitle className="w-full line-clamp-none truncate leading-5 font-semibold">{profile.name}</ItemTitle>
                  <ItemDescription className="line-clamp-none truncate text-xs">{serviceHost(profile.remoteUrl)} · {status}</ItemDescription>
                </ItemContent>
                {(working || selected) && <ItemActions>
                  {working ? <LoaderCircle className="animate-control-spin" size={16} aria-hidden="true" /> : <Check size={16} aria-hidden="true" />}
                </ItemActions>}
              </ActionItem>
              <IconButton size="icon-sm" className="col-start-2 row-start-1 justify-self-center" aria-haspopup="dialog" label={`Edit ${profile.name}`} disabled={frozen || Boolean(workingProfileId)} onClick={() => editor.show({ profile })}><Pencil /></IconButton>
            </div>
          );
        })}
      </ItemGroup>}
      {transfer && !transfer.failed && <p role="status" className="text-sm text-muted-foreground">{transfer.message}</p>}
      {error && <Alert variant="destructive"><AlertDescription>{error}</AlertDescription></Alert>}
      <DialogFooter>
        <div className="flex items-center gap-2 sm:mr-auto">
          <Button ref={newProfileButton} type="button" variant="outline" aria-haspopup="dialog" disabled={frozen || Boolean(workingProfileId)} onClick={() => editor.show({})}><Plus size={15} />Add Profile…</Button>
          <ProfileTransfer disabled={busy || Boolean(workingProfileId)} onResult={(message, failed) => { activate.reset(); setTransfer({ message, failed }); }} />
        </div>
        <Button type="button" variant="outline" disabled={Boolean(workingProfileId) || transferBusy} onClick={onClose}>Done</Button>
      </DialogFooter>
      {editor.payload && <ProfileEditorDialog
        key={editor.key} profile={editingProfile} {...editor.control} finalFocus={liveProfile || !openedProfile ? undefined : newProfileButton}
      />}
    </AppDialog>
  );
}

function connectionRequirement(profile: Pick<ConfidentialProfile, "provider">): string {
  const provider = SERVICE_PROVIDERS[profile.provider];
  return provider.accountLogin ? `Sign in to ${provider.label} or add an API key` : "Add an API key";
}

/** A v4 UUID; `crypto.randomUUID` is missing outside secure contexts, such as a web UI on a LAN address. */
function randomUuid(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x40;
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/**
 * Saves `profile`, or a new one, and closes. Its owner closes it when the
 * profile is deleted, as the profile leaves the window's state.
 */
export function ProfileEditorDialog({ profile, startAfterSave = false, onClose, ...control }: {
  profile?: ConfidentialProfile;
  startAfterSave?: boolean;
} & DialogControl): React.JSX.Element {
  const { state } = useShell();
  const frozen = state.status === "verifying";
  // Saving or connecting an account restarts protection that is on.
  const running = state.protection.action.operation === "stop";
  const isNew = !profile;
  const [draft, setDraft] = useState<ConfidentialProfileInput>(() => {
    const provider = SERVICE_PROVIDERS[profile?.provider ?? DEFAULT_SERVICE_PROVIDER];
    return {
      id: profile?.id ?? `profile-${randomUuid()}`,
      name: profile?.name ?? provider.label,
      provider: provider.id,
      remoteUrl: profile?.remoteUrl ?? provider.presetUrl ?? "",
    };
  });
  const [apiKeyDraft, setApiKeyDraft] = useState("");
  const [authMethod, setAuthMethod] = useState<"account" | "apiKey">(profile?.auth.kind === "apiKey" ? "apiKey" : "account");
  const [error, setError] = useState<string>();
  const reportError = (failure: unknown) => setError(errorMessage(failure));
  const confirm = useConfirm();
  const client = useQueryClient();
  const setState = useSetAppState();
  const account = useAccountLogin(reportError);
  const { copy, isCopied, status: copyStatus } = useCopy(reportError);
  const { session: login, auth: authorized } = account;
  const [selectedWorkspaceId, setSelectedWorkspaceId] = useState<number>();
  const [selectedFunding, setSelectedFunding] = useState<AccountFunding>();
  const [selectedOverflow, setSelectedOverflow] = useState<boolean>();

  const provider = SERVICE_PROVIDERS[draft.provider];
  const keyLabel = provider.keyLabel;
  const draftUrl = draft.remoteUrl.trim().replace(/\/$/, "");
  const profileChanged = !profile
    || profile.provider !== draft.provider
    || profile.remoteUrl.replace(/\/$/, "") !== draftUrl;
  const savedCredentialApplies = !isNew
    && profile.credentialSaved
    && !profileChanged
    && profile.auth.kind === (authMethod === "account" ? "oauth" : "apiKey");
  const detailsEnabled = savedCredentialApplies && provider.workspaces && authMethod === "account" && Boolean(profile?.id);
  const { data: currentDetails, error: detailsError } = useQuery({
    queryKey: ["account-details", profile?.id, profile?.credentialRef],
    queryFn: detailsEnabled && profile ? () => desktopApi.getAccountDetails(profile.id) : skipToken,
    staleTime: 30_000,
  });
  const workspaceError = detailsError ? errorMessage(detailsError) : undefined;
  const workspaces = account.details?.workspaces ?? currentDetails?.workspaces;
  const savedScope = profile?.auth.kind === "oauth" ? profile.auth.scope : undefined;
  const workspaceId = selectedWorkspaceId ?? (authorized
    ? workspaces?.length === 1 ? workspaces[0]?.id : undefined
    : savedScope?.workspaceId ?? undefined);
  const needsWorkspace = Boolean(authorized && provider.workspaces && workspaces?.length && workspaceId === undefined);

  const savedAccount = currentDetails?.auth.kind === "oauth" ? {
    ...currentDetails.auth,
    scope: { organizationId: currentDetails.auth.scope?.organizationId ?? null, organizationSlug: currentDetails.auth.scope?.organizationSlug ?? null, organization: currentDetails.auth.scope?.organization ?? null,
      workspace: savedScope?.workspace ?? null, workspaceId: savedScope?.workspaceId ?? null },
  } : profile?.auth.kind === "oauth" ? profile.auth : undefined;
  const selectedAccount = authorized?.kind === "oauth" ? authorized
    : !account.busy && savedCredentialApplies ? savedAccount : undefined;
  const accountScope = selectedAccount?.scope;
  const balanceTarget: AccountBalanceTarget = authorized && login
    ? { kind: "login", id: login.id }
    : { kind: "profile", profileId: draft.id };
  const balanceIdentity = { provider: draft.provider, target: balanceTarget, credentialRef: profile?.credentialRef };
  const balance = useAccountBalance({ ...balanceIdentity, enabled: Boolean(selectedAccount) });
  const redpillLogin = draft.provider === "redpill" && Boolean(authorized);
  const checkingFunding = redpillLogin && balance.isPending;
  const savedFunding = profile?.auth.kind === "oauth" ? profile.auth.funding : undefined;
  // Phala's approval page chooses the key's billing, which its account reports;
  // the saved value describes the key until then.
  const issuedAccount = authorized?.kind === "oauth" ? authorized : !authorized ? profile?.auth : undefined;
  const issuedFunding = balance.data?.funding ?? (issuedAccount?.kind === "oauth" ? issuedAccount.funding : undefined);
  const funding = redpillLogin
    ? selectedFunding ?? savedFunding ?? (balance.data?.usedPercent != null ? "subscription" : undefined)
    : draft.provider === "phala" ? issuedFunding : !authorized ? savedFunding : undefined;
  // Balance use applies only to Subscription billing and is off by default.
  const savedOverflow = profile?.auth.kind === "oauth" && savedFunding === "subscription" ? profile.auth.overflowToCredits : undefined;
  const issuedOverflow = balance.data?.funding ? balance.data.overflowToCredits ?? undefined
    : issuedAccount?.kind === "oauth" ? issuedAccount.overflowToCredits : undefined;
  const overflowToCredits = funding !== "subscription" ? undefined
    : draft.provider === "phala" ? issuedOverflow : selectedOverflow ?? savedOverflow ?? false;
  const needsAccountLogin = provider.accountLogin && authMethod === "account"
    && !authorized && (!savedCredentialApplies || profile?.auth.kind !== "oauth");

  const chooseService = async (next: ServiceProvider) => {
    if (!await account.cancel()) return;
    setSelectedWorkspaceId(undefined);
    setSelectedFunding(undefined);
    setSelectedOverflow(undefined);
    const nextProvider = SERVICE_PROVIDERS[next];
    setDraft((current) => {
      const currentProvider = SERVICE_PROVIDERS[current.provider];
      return {
        ...current,
        provider: next,
        name: current.name === currentProvider.label ? nextProvider.label : current.name,
        remoteUrl: nextProvider.presetUrl ?? (currentProvider.presetUrl ? "" : current.remoteUrl),
      };
    });
    setAuthMethod(nextProvider.accountLogin ? "account" : "apiKey");
    setApiKeyDraft("");
  };
  const chooseAuthMethod = async (next: "account" | "apiKey") => {
    if (await account.cancel()) setAuthMethod(next);
  };
  const remove = useMutation({
    mutationFn: async () => {
      const current = await desktopApi.getState();
      const needsStop = !current.configurationVerification && ["verified", "verifying"].includes(current.status);
      const confirmed = await confirm({
        title: `Delete “${draft.name}”?`,
        message: needsStop ? "Protection will stop and connected agent configurations will be restored. This profile will be deleted and its account credential revoked." : "The profile will be deleted. An account credential will also be revoked at its provider.",
        confirmLabel: needsStop ? "Stop and Delete" : "Delete Profile",
        destructive: true,
      });
      if (!confirmed) return;
      if (needsStop) setState(await desktopApi.stop());
      setState(await desktopApi.deleteProfile(draft.id));
      await account.cancel();
    },
    onMutate: () => setError(undefined),
    onError: reportError,
  });
  const saveLogin = useMutation({
    mutationFn: async ({ login: authorization, workspace, funding, overflowToCredits }: { login: LoginPresentation; workspace?: number; funding?: AccountFunding; overflowToCredits?: boolean }) => {
      const saved = await desktopApi.saveAccountLogin(authorization.id, draft, workspace, funding, overflowToCredits);
      setState(saved);
      account.consume();
      if (startAfterSave) setState(await desktopApi.start(saved.config));
    },
    onMutate: () => setError(undefined),
    onSuccess: onClose,
    onError: reportError,
  });
  // Save automatically when the workspace is known and the user has no
  // billing method to choose.
  const connect = useMutation({
    mutationFn: async ({ workspace, question }: { workspace: number | undefined; question?: Confirmation }) => {
      if (question && !await confirm(question)) return;
      setSelectedFunding(undefined);
      setSelectedOverflow(undefined);
      const signedIn = await account.authorize(draft);
      if (!signedIn || (provider.workspaces && workspace === undefined)) return;
      const offered = signedIn.details.workspaces;
      if (workspace !== undefined && !offered.some((item) => item.id === workspace)) {
        setSelectedWorkspaceId(undefined);
        throw new AuthoredError("The selected workspace is no longer available. Choose a workspace and save again.");
      }
      if (draft.provider === "redpill") {
        const signedInBalance = await client.fetchQuery(accountBalanceQuery({
          ...balanceIdentity, target: { kind: "login", id: signedIn.login.id },
        }, desktopApi.getAccountBalance)).catch(() => undefined);
        if (signedInBalance?.usedPercent != null) return;
      }
      // As the form does, saving waits while protection verifies.
      await afterVerification(client);
      await saveLogin.mutateAsync({
        login: signedIn.login,
        workspace: workspace ?? (offered.length === 1 ? offered[0]?.id : undefined),
        funding: draft.provider === "redpill" ? savedFunding : undefined,
        overflowToCredits: draft.provider === "redpill" && savedFunding === "subscription" ? savedOverflow ?? false : undefined,
      });
    },
    onMutate: () => setError(undefined),
    onError: reportError,
  });
  const signIn = () => {
    setSelectedWorkspaceId(undefined);
    connect.mutate({ workspace: undefined, question: running ? { title: "Sign in and restart protection?", message: "Signing in to this account restarts protection. In-flight requests may be interrupted.", confirmLabel: "Continue" } : undefined });
  };
  const reconnectQuestion = { title: "Save and restart protection?", message: "Saving this active profile restarts protection. In-flight requests may be interrupted.", confirmLabel: "Save and Restart" };
  const save = useMutation({
    mutationFn: async () => {
      if (running && profile?.id === state.activeProfileId && !await confirm(reconnectQuestion)) return;
      const key = authMethod === "apiKey" || !provider.accountLogin ? apiKeyDraft.trim() || undefined : undefined;
      const saved = await desktopApi.saveConfiguration(draft, key);
      setState(startAfterSave ? await desktopApi.start(saved.config) : saved);
      onClose();
    },
    onMutate: () => setError(undefined),
    onError: reportError,
  });
  const saving = save.isPending || saveLogin.isPending || remove.isPending;
  const working = saving || account.busy;
  const closeEditor = async () => {
    if (!saving && await account.cancel()) onClose();
  };
  const submit = () => {
    if (working || frozen || needsAccountLogin || needsWorkspace || checkingFunding) return;
    if (authorized && login && authMethod === "account") saveLogin.mutate({ login, workspace: workspaceId, funding, overflowToCredits });
    // Another workspace needs a new sign-in.
    else if (authMethod === "account" && provider.workspaces && workspaceId !== undefined && workspaceId !== savedScope?.workspaceId) {
      connect.mutate({ workspace: workspaceId, question: running && profile?.id === state.activeProfileId ? reconnectQuestion : undefined });
    } else save.mutate();
  };

  return (
    <AppDialog {...control} title={isNew ? "New profile" : "Edit profile"} className="sm:max-w-lg" dismissible={!saving && !account.working} onClose={() => void closeEditor()}>
      <form className="flex min-h-0 flex-col gap-4" noValidate onSubmit={(event) => { event.preventDefault(); submit(); }}>
        <AppDialogBody className="py-1">
        <FieldGroup className="gap-4">
        <Field className="gap-2">
        <FieldLabel id="profile-provider-label">Provider</FieldLabel>
        <ToggleGroup variant="outline" className="w-full grid grid-cols-3 gap-2 max-[440px]:grid-cols-1" value={[draft.provider]} disabled={frozen || working} aria-labelledby="profile-provider-label" onValueChange={([value]) => { const next = Object.values(SERVICE_PROVIDERS).find((service) => service.id === value); if (next) void chooseService(next.id); }}>
          {Object.values(SERVICE_PROVIDERS).map((service) => (
            <ToggleGroupItem key={service.id} value={service.id} className="min-w-0 text-left" aria-label={service.label}>
              <ServiceLogo provider={service.id} className="size-4.5" />
              <strong className="min-w-0 flex-auto truncate">{service.label}</strong>
              {draft.provider === service.id && <Check className="flex-none text-foreground" size={15} aria-hidden="true" />}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        </Field>
          <FormField id="profile-name" className="gap-2" label="Profile name"><Input id="profile-name" value={draft.name} onChange={(event) => setDraft((current) => ({ ...current, name: event.target.value }))} disabled={frozen || working} autoComplete="off" /></FormField>
          {!provider.presetUrl && <FormField id="profile-endpoint" className="gap-2" label="Endpoint URL" description={<>Requires ACI support. <Button type="button" variant="link" className="h-auto p-0 text-xs align-baseline" onClick={() => { void desktopApi.openAboutLink("aci").catch(reportError); }}>About ACI<ExternalLink size={12} aria-hidden="true" /></Button></>}><Input id="profile-endpoint" aria-describedby="profile-endpoint-note" value={draft.remoteUrl} onChange={(event) => setDraft((current) => ({ ...current, remoteUrl: event.target.value }))} disabled={frozen || working} spellCheck={false} autoComplete="off" /></FormField>}
          <Tabs value={provider.accountLogin ? authMethod : "apiKey"} className="gap-4"
            onValueChange={(next) => { if (next === "account" || next === "apiKey") void chooseAuthMethod(next); }}>
            {provider.accountLogin && <TabsList aria-label="Authentication method" className="w-full">
              <TabsTrigger value="account" disabled={working || frozen}>Account</TabsTrigger>
              <TabsTrigger value="apiKey" disabled={working || frozen}>API key</TabsTrigger>
            </TabsList>}
            <TabsContent value="account">
              <FieldGroup className="gap-4">
                {login && !authorized ? <div className="space-y-3">
                  <div className="flex items-center justify-between gap-3" role="status" aria-live="polite">
                  <div className="space-y-1 text-sm"><p className="flex items-center gap-1.5"><LoaderCircle className="animate-control-spin" size={14} aria-hidden="true" />Continue in your browser</p>{login.userCode && <p className="font-mono text-muted-foreground">{login.userCode}</p>}</div>
                  <div className="flex items-center gap-1">
                    <IconButton size="icon-sm" label="Copy sign-in link" onClick={() => copy("Sign-in link", login.url)}>{isCopied(login.url) ? <Check aria-hidden /> : <Copy aria-hidden />}</IconButton>
                    {/* A browser may block the tab the web UI opens once the sign-in starts; only secure links open. */}
                    {web && login.url.startsWith("https://") && <a href={login.url} target="_blank" rel="noopener noreferrer" className={buttonVariants({ variant: "ghost", size: "sm" })}>Open Sign-In Page<ExternalLink aria-hidden="true" /></a>}
                    <Button type="button" variant="ghost" size="sm" disabled={account.working} onClick={() => void account.cancel()}>Cancel Sign-In</Button>
                  </div>
                  </div>
                </div> : selectedAccount ? <>
                  <AccountTools key={balanceCacheKey(balanceIdentity)} provider={draft.provider}
                    balance={balance.data} busy={balance.isFetching} funding={funding}
                    scope={accountScope} images={selectedAccount.images} onSignIn={signIn}
                    onError={reportError} disabled={working || frozen} />
                  {provider.workspaces && Boolean(workspaces?.length || accountScope?.workspace) && <FormField id="profile-workspace" className="gap-2" label="Workspace">
                    <ChoiceSelect id="profile-workspace" label="Workspace" className="w-full" value={workspaceId === undefined ? "" : String(workspaceId)} options={[
                      { value: "", label: "Select workspace", disabled: true },
                      ...(workspaces ?? []).map((workspace) => ({ value: String(workspace.id), label: workspace.name })),
                      ...(!authorized && savedScope?.workspaceId != null && !workspaces?.some((item) => item.id === savedScope.workspaceId)
                        ? [{ value: String(savedScope.workspaceId), label: savedScope.workspace ?? "Current workspace", disabled: true }] : []),
                    ]} disabled={working || frozen || !workspaces?.length} onChange={(value) => setSelectedWorkspaceId(Number(value))} />
                    {!authorized && <FieldError>{workspaceError && `Could not load account workspaces. ${workspaceError}`}</FieldError>}
                  </FormField>}
                  {checkingFunding && <p role="status" className="text-sm text-muted-foreground">Checking billing method…</p>}
                  {redpillLogin && funding && <FormField id="profile-funding" className="gap-2" label="Billing method">
                    <ChoiceSelect id="profile-funding" label="Billing method" className="w-full" value={funding} options={[
                      { value: "subscription", label: "Subscription" },
                      { value: "credits", label: "Balance" },
                    ]} disabled={working || frozen} onChange={(value) => {
                      if (value === "subscription" || value === "credits") setSelectedFunding(value);
                    }} />
                  </FormField>}
                  {redpillLogin && funding === "subscription" && <Field orientation="horizontal">
                    <FieldContent>
                      <FieldLabel htmlFor="profile-balance-use">Use balance beyond the plan</FieldLabel>
                      <FieldDescription id="profile-balance-use-note">Other models, and use after the weekly limit, bill your credits up to an optional spending limit.</FieldDescription>
                    </FieldContent>
                    <SwitchControl id="profile-balance-use" label="Use balance beyond the plan" aria-describedby="profile-balance-use-note"
                      checked={overflowToCredits ?? false} disabled={working || frozen} onToggle={() => setSelectedOverflow(!overflowToCredits)} />
                  </Field>}
                  {!redpillLogin && funding && <div className="space-y-1 text-sm">
                    <p>Billing method · {funding === "subscription" ? `Subscription${overflowToCredits ? " · Balance use on" : ""}` : "Balance"}</p>
                    {draft.provider === "phala" && <p className="text-xs text-muted-foreground">Chosen when you approved this device in Phala Cloud. Sign in again to change it.</p>}
                  </div>}
                </> : <Button type="button" variant="default" size="lg" className="w-full" disabled={working || frozen || !draft.name.trim()} onClick={signIn}><ServiceLogo provider={draft.provider} className="size-4" />Sign In to {provider.label}</Button>}
              </FieldGroup>
            </TabsContent>
            <TabsContent value="apiKey">
              <FormField id="profile-key" className="gap-2" label={keyLabel} description={savedCredentialApplies ? "Leave blank to keep the saved key." : "Stored securely on this device."}>
                <Input id="profile-key" type="password" value={apiKeyDraft} onChange={(event) => setApiKeyDraft(event.target.value)} placeholder={savedCredentialApplies ? "Replace the saved key" : `Paste your ${keyLabel}`} disabled={frozen || working} autoComplete="off" spellCheck={false} aria-describedby="profile-key-note" />
                {distributionCapabilities.accountPortalLinks && provider.accountLogin && <Button type="button" variant="link" size="sm" className="h-auto justify-start self-start p-0" disabled={working || frozen} onClick={() => {
                  void desktopApi.openApiKeyPage(draft.provider).catch(reportError);
                }}>Get API key<ExternalLink size={14} aria-hidden="true" /></Button>}
              </FormField>
            </TabsContent>
          </Tabs>
        </FieldGroup>
        </AppDialogBody>
        <FieldError>{error}</FieldError>
        {copyStatus}
        <DialogFooter>
          {!isNew && <Button type="button" variant="destructive" className="sm:mr-auto" disabled={working || frozen} onClick={() => remove.mutate()}><Trash2 size={14} />Delete Profile</Button>}
          <Button type="button" variant="outline" onClick={() => void closeEditor()} disabled={saving || account.working}>Cancel</Button>
          {!needsAccountLogin && <Button type="submit" variant="default" disabled={working || frozen || !draft.name.trim() || !draft.remoteUrl.trim() || needsWorkspace || checkingFunding || (!authorized && !savedCredentialApplies && !apiKeyDraft.trim())}>{saving || frozen ? "Saving…" : authorized && !provider.workspaces ? "Retry" : "Save"}</Button>}
        </DialogFooter>
      </form>
    </AppDialog>
  );
}
