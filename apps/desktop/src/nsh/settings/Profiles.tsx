import { cleanup, computed, effect, signal, Text, untracked, View } from "nsh";
import type { JSX } from "nsh";
import { Select } from "nsh/base";
import { api, capabilities, isWeb, notify, refresh, section, state } from "../session";
import { Action, Card, Field, Muted } from "../ui";
import {
  DEFAULT_SERVICE_PROVIDER, SERVICE_PROVIDERS,
  type AccountBalance, type AccountFunding, type AccountLoginDetails, type ConfidentialProfile,
  type ConfidentialProfileInput, type LoginPresentation, type ServiceProvider,
} from "../../shared/contracts";
import { AuthoredError } from "../../renderer/lib/error-message";
import { countOf, formatMoney, serviceHost } from "../../renderer/lib/format";
import { activeProfile, profileIsAvailable } from "../../renderer/lib/protection";
import { Choice, confirm, failure, List, Notice, operation, Row, Toggle } from "./controls";

const PROVIDERS = Object.values(SERVICE_PROVIDERS).map((provider) => ({ value: provider.id, label: provider.label }));

function connectionRequirement(profile: Pick<ConfidentialProfile, "provider">): string {
  const provider = SERVICE_PROVIDERS[profile.provider];
  return provider.accountLogin ? `Sign in to ${provider.label} or add an API key` : "Add an API key";
}

/** A v4 UUID from the platform; profile ids need only be unique. */
function newProfileId(): string {
  const webCrypto: { randomUUID?(): string } | undefined = Reflect.get(globalThis, "crypto");
  const uuid = webCrypto?.randomUUID?.() ?? `${Date.now().toString(16)}-${Math.random().toString(16).slice(2)}`;
  return `profile-${uuid}`;
}

/** The profile editor that is open: a new profile, or an existing one by id. */
type Editing = { profileId?: string; startAfterSave?: boolean } | null;

/**
 * The providers protection can use: choose the active one, add, edit, sign
 * in, delete, import and export.
 */
export function Profiles(): JSX.Element {
  const editing = signal<Editing>(null);
  // A tray request for profile setup opens the editor directly, whenever it arrives.
  effect(() => {
    if (section() !== "profile-setup") return;
    untracked(() => {
      const active = activeProfile(state());
      editing.set(active && !profileIsAvailable(active, state()) ? { profileId: active.id } : { startAfterSave: state().profiles.length === 0 });
    });
  });
  // Deleting the profile, in its editor or elsewhere, closes the editor.
  effect(() => {
    const open = editing();
    if (open?.profileId && !state().profiles.some((profile) => profile.id === open.profileId)) untracked(() => editing.set(null));
  });
  const ops = operation();
  const message = signal<string | undefined>(undefined);
  const busy = () => state().status === "verifying" || ops.busy();

  const select = (profile: ConfidentialProfile) => {
    if (profile.id === state().activeProfileId) return;
    // Protection restarts on the profile it switches to, which needs a credential first.
    if (state().sessionActive && !profile.credentialSaved) {
      editing.set({ profileId: profile.id });
      return;
    }
    void ops.run(async () => {
      await api.activateProfile(profile.id);
      await refresh();
      notify(`Using ${profile.name}`);
    });
  };
  const importProfiles = () => ops.run(async () => {
    message.set(undefined);
    const backup = await api.selectProfileBackup();
    if (!backup) return;
    const names = backup.profiles.slice(0, 5).map((profile) => profile.name).join(", ");
    if (!await confirm({
      title: `Import ${countOf(backup.profiles.length, "profile configuration", "profile configurations")}?`,
      message: `${names}${backup.profiles.length > 5 ? ", …" : ""}\nExisting profiles will not be overwritten. Imported profiles need credentials and verification before use.`,
      confirmLabel: "Import",
    })) return;
    const result = await api.importProfiles(backup);
    await refresh();
    message.set(`${result.imported} imported, ${countOf(result.skipped, "duplicate", "duplicates")} skipped.`);
  });

  return <View>
    <Text class="mb-3 text-sm text-neutral-950 dark:text-neutral-50">Choose the provider used when protection starts.</Text>
    <If when={editing()} else={<View>
      <If when={!profileIsAvailable(activeProfile(state()), state())}>
        <Notice tone="warning" text={activeProfile(state()) ? `${connectionRequirement(activeProfile(state()) ?? { provider: DEFAULT_SERVICE_PROVIDER })} for “${activeProfile(state())?.name ?? ""}” to start protection.` : "Add a profile to start protection."} />
      </If>
      <If when={state().profiles.length > 0}>
        <List>
          <Each of={state().profiles} key={(profile) => profile.id}>
            {(profile) => <View class={`flex-row flex-wrap items-center gap-3 border-b border-neutral-200 px-4 py-3 last:border-b-0 dark:border-neutral-700 ${profile().id === state().activeProfileId ? "bg-neutral-100 dark:bg-neutral-800" : ""}`}>
              <View
                class="min-w-[12rem] flex-1 gap-0.5"
                role="button"
                focusable={!busy()}
                accessibilityLabel={`Use ${profile().name}`}
                accessibilityState={{ selected: profile().id === state().activeProfileId, disabled: busy() }}
                onPress={() => { if (!busy()) select(profile()); }}
              >
                <Text class="text-sm font-semibold text-neutral-900 dark:text-neutral-100">{`${profile().id === state().activeProfileId ? "● " : ""}${profile().name}`}</Text>
                <Text class="text-xs text-neutral-500 dark:text-neutral-400">{`${SERVICE_PROVIDERS[profile().provider].label} · ${serviceHost(profile().remoteUrl)} · ${profileIsAvailable(profile(), state()) ? "Ready" : connectionRequirement(profile())}`}</Text>
              </View>
              <Action label="Edit" disabled={busy()} onPress={() => editing.set({ profileId: profile().id })} />
            </View>}
          </Each>
        </List>
      </If>
      <Notice text={ops.error()} />
      <Notice tone="neutral" text={message()} />
      <View class="mt-3 flex-row flex-wrap justify-between gap-2">
        <Action label="Add Profile…" kind="primary" disabled={busy()} onPress={() => editing.set({ startAfterSave: state().profiles.length === 0 })} />
        <View class="flex-row flex-wrap gap-2">
          <Action label="Import…" disabled={busy()} onPress={() => void importProfiles()} />
          <Action label="Export…" disabled={busy() || state().profiles.length === 0} onPress={() => void ops.run(() => api.saveProfileExport())} />
        </View>
      </View>
    </View>}>
      {(open) => <ProfileEditor
        profile={state().profiles.find((profile) => profile.id === open().profileId)}
        isNew={open().profileId === undefined}
        startAfterSave={open().startAfterSave ?? false}
        onClose={() => editing.set(null)}
      />}
    </If>
  </View>;
}

/**
 * A browser sign-in for a draft profile: the shell presents the page, this
 * polls until the account is authorized, and an abandoned one is discarded.
 */
function accountLogin(onError: (error: unknown) => void) {
  const login = signal<LoginPresentation | undefined>(undefined);
  const details = signal<AccountLoginDetails | undefined>(undefined);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let waiting: ((value: AccountLoginDetails | null) => void) | undefined;
  const stop = () => {
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    waiting?.(null);
    waiting = undefined;
  };
  const discard = async () => {
    stop();
    const current = login();
    login.set(undefined);
    details.set(undefined);
    if (current) await api.cancelAccountLogin(current.id);
  };
  cleanup(() => { void discard().catch(() => undefined); });
  return {
    login,
    details,
    /** Resolves with the account once signed in, or `null` when cancelled. */
    async authorize(profile: ConfidentialProfileInput): Promise<{ login: LoginPresentation; details: AccountLoginDetails } | null> {
      await discard();
      const started = await api.beginAccountLogin(profile);
      login.set(started);
      const result = await new Promise<AccountLoginDetails | null>((resolve, reject) => {
        waiting = resolve;
        const poll = () => {
          timer = setTimeout(() => {
            api.pollAccountLogin(started.id).then((next) => {
              if (login()?.id !== started.id) return;
              if (next) { waiting = undefined; resolve(next); } else poll();
            }, (error: unknown) => { waiting = undefined; reject(error); });
          }, 1_000);
        };
        poll();
      }).catch(async (error: unknown) => {
        await discard().catch(() => undefined);
        throw error;
      });
      if (!result) return null;
      details.set(result);
      return { login: started, details: result };
    },
    cancel: () => discard().catch(onError),
    /** The saved profile took the authorization. */
    consume: () => { stop(); login.set(undefined); details.set(undefined); },
  };
}

function ProfileEditor(props: { profile: ConfidentialProfile | undefined; isNew: boolean; startAfterSave: boolean; onClose: () => void }): JSX.Element {
  const original = props.profile;
  const initialProvider = SERVICE_PROVIDERS[original?.provider ?? DEFAULT_SERVICE_PROVIDER];
  const draft = signal<ConfidentialProfileInput>({
    id: original?.id ?? newProfileId(),
    name: original?.name ?? initialProvider.label,
    provider: initialProvider.id,
    remoteUrl: original?.remoteUrl ?? initialProvider.presetUrl ?? "",
  });
  const apiKey = signal("");
  const method = signal<"account" | "apiKey">(original?.auth.kind === "apiKey" || !initialProvider.accountLogin ? "apiKey" : "account");
  const workspaceId = signal<number | undefined>(undefined);
  const funding = signal<AccountFunding | undefined>(undefined);
  const overflow = signal<boolean | undefined>(undefined);
  const balance = signal<AccountBalance | null | undefined>(undefined);
  const ops = operation();
  const account = accountLogin((error) => ops.error.set(failure("Could not cancel the sign-in.", error)));

  const provider = () => SERVICE_PROVIDERS[draft().provider];
  const running = () => state().protection.action.operation === "stop";
  const frozen = () => state().status === "verifying";
  const working = () => ops.busy() || Boolean(account.login() && !account.details());
  const savedCredentialApplies = () => {
    const profile = original;
    if (!profile?.credentialSaved) return false;
    const unchanged = profile.provider === draft().provider && profile.remoteUrl.replace(/\/$/, "") === draft().remoteUrl.trim().replace(/\/$/, "");
    return unchanged && profile.auth.kind === (method() === "account" ? "oauth" : "apiKey");
  };
  const savedAuth = () => original?.auth.kind === "oauth" ? original.auth : undefined;
  const authorized = () => account.details()?.auth.kind === "oauth" ? account.details() : undefined;
  const redpillLogin = () => draft().provider === "redpill" && Boolean(authorized());
  const chosenFunding = () => funding() ?? savedAuth()?.funding ?? (balance()?.usedPercent != null ? "subscription" : "credits");
  /** The saved account's workspaces, to choose another one, which needs a new sign-in. */
  const savedDetails = signal<AccountLoginDetails | undefined>(undefined);
  const savedDetailsError = signal<string | undefined>(undefined);
  if (original && savedAuth() && original.credentialSaved && initialProvider.workspaces) {
    void api.getAccountDetails(original.id).then((next) => savedDetails.set(next), (error: unknown) => savedDetailsError.set(failure("Could not load account workspaces.", error)));
  }
  const savedWorkspaceId = () => savedAuth()?.scope?.workspaceId ?? undefined;
  const workspaces = () => account.details()?.workspaces ?? (savedCredentialApplies() ? savedDetails()?.workspaces : undefined) ?? [];
  const chosenWorkspace = () => workspaceId() ?? (authorized()
    ? workspaces().length === 1 ? workspaces()[0]?.id : undefined
    : savedWorkspaceId());
  const needsWorkspace = () => Boolean(authorized() && provider().workspaces && workspaces().length && chosenWorkspace() === undefined);

  // The balance of the saved account, or of a new sign-in.
  const loadBalance = (target: { kind: "login"; id: string } | { kind: "profile"; profileId: string }) =>
    api.getAccountBalance(target).then((next) => { balance.set(next); return next; }, () => { balance.set(null); return null; });
  /** Whose balance shows: a new sign-in's, or the saved account's; keyed so other edits keep it. */
  const balanceTarget = computed(() => {
    const login = account.login();
    if (authorized() && login) return `login:${login.id}`;
    return savedAuth() && savedCredentialApplies() && original ? `profile:${original.id}` : undefined;
  });
  // Read now and every minute while shown, as the original account tools do.
  effect(() => {
    const key = balanceTarget();
    if (!key) return;
    const [kind, id] = [key.slice(0, key.indexOf(":")), key.slice(key.indexOf(":") + 1)];
    const target = kind === "login" ? { kind: "login" as const, id } : { kind: "profile" as const, profileId: id };
    let timer: ReturnType<typeof setTimeout> | undefined;
    const poll = () => {
      void loadBalance(target).finally(() => { timer = setTimeout(poll, 60_000); });
    };
    untracked(poll);
    return () => { if (timer !== undefined) clearTimeout(timer); timer = undefined; };
  });

  const chooseProvider = async (next: ServiceProvider) => {
    await account.cancel();
    const current = draft();
    const from = SERVICE_PROVIDERS[current.provider];
    const to = SERVICE_PROVIDERS[next];
    draft.set({
      ...current,
      provider: next,
      name: current.name === from.label ? to.label : current.name,
      remoteUrl: to.presetUrl ?? (from.presetUrl ? "" : current.remoteUrl),
    });
    method.set(to.accountLogin ? "account" : "apiKey");
    apiKey.set("");
    workspaceId.set(undefined);
    funding.set(undefined);
    overflow.set(undefined);
    balance.set(undefined);
  };

  const finish = async (saved: Promise<unknown>) => {
    await saved;
    if (props.startAfterSave) await api.start(state().config);
    await refresh();
    notify(props.isNew ? "Profile added" : "Profile saved");
    props.onClose();
  };
  const saveLogin = (login: LoginPresentation) => finish((async () => {
    const workspace = chosenWorkspace();
    const billing = draft().provider === "redpill" ? chosenFunding() : undefined;
    await api.saveAccountLogin(login.id, draft(), workspace, billing, billing === "subscription" ? overflow() ?? savedAuth()?.overflowToCredits ?? false : undefined);
    account.consume();
  })());

  /**
   * Signs in, then saves unless a workspace or billing method is left to
   * choose. With `workspace`, the saved account moves to that workspace,
   * keeping its billing method.
   */
  const signInFlow = async (workspace?: number): Promise<void> => {
    if (running() && !await confirm(workspace === undefined
      ? { title: "Sign in and restart protection?", message: "Signing in to this account restarts protection. In-flight requests may be interrupted.", confirmLabel: "Continue" }
      : { title: "Save and restart protection?", message: "Saving this active profile restarts protection. In-flight requests may be interrupted.", confirmLabel: "Save and Restart" })) return;
    if (workspace === undefined) workspaceId.set(undefined);
    funding.set(undefined);
    overflow.set(undefined);
    const signedIn = await account.authorize(draft());
    if (!signedIn) return;
    const offered = signedIn.details.workspaces;
    if (workspace !== undefined) {
      if (!offered.some((item) => item.id === workspace)) {
        workspaceId.set(undefined);
        throw new AuthoredError("The selected workspace is no longer available. Choose a workspace and save again.");
      }
      await saveLogin(signedIn.login);
      return;
    }
    // Ask when there is a workspace or a billing method to choose; otherwise save.
    if (provider().workspaces && offered.length > 1) return;
    if (draft().provider === "redpill") {
      const next = await loadBalance({ kind: "login", id: signedIn.login.id });
      if (next?.usedPercent != null) return;
    }
    await saveLogin(signedIn.login);
  };
  const signIn = () => ops.run(() => signInFlow());

  const save = () => ops.run(async () => {
    const login = account.login();
    if (authorized() && login && method() === "account") {
      if (needsWorkspace()) throw new AuthoredError("Choose a workspace.");
      await saveLogin(login);
      return;
    }
    // Another workspace of the saved account needs a new sign-in.
    const workspace = workspaceId();
    if (method() === "account" && provider().workspaces && savedCredentialApplies() && workspace !== undefined && workspace !== savedWorkspaceId()) {
      await signInFlow(workspace);
      return;
    }
    if (running() && original?.id === state().activeProfileId && !await confirm({ title: "Save and restart protection?", message: "Saving this active profile restarts protection. In-flight requests may be interrupted.", confirmLabel: "Save and Restart" })) return;
    const key = method() === "apiKey" || !provider().accountLogin ? apiKey().trim() || undefined : undefined;
    if (!key && !savedCredentialApplies()) throw new AuthoredError(provider().accountLogin ? `Sign in to ${provider().label} or paste an API key.` : "Paste an API key.");
    await finish(api.saveConfiguration(draft(), key));
  });

  const remove = () => ops.run(async () => {
    const current = await api.getState();
    const needsStop = !current.configurationVerification && (current.status === "verified" || current.status === "verifying");
    if (!await confirm({
      title: `Delete “${draft().name}”?`,
      message: needsStop ? "Protection will stop and connected agent configurations will be restored. This profile will be deleted and its account credential revoked." : "The profile will be deleted. An account credential will also be revoked at its provider.",
      confirmLabel: needsStop ? "Stop and Delete" : "Delete Profile",
      destructive: true,
    })) return;
    if (needsStop) await api.stop();
    await api.deleteProfile(draft().id);
    await account.cancel();
    await refresh();
    notify("Profile deleted");
    props.onClose();
  });

  const close = async () => {
    await account.cancel();
    props.onClose();
  };
  const accountName = () => {
    const auth = authorized()?.auth ?? (savedCredentialApplies() ? original?.auth : undefined);
    if (auth?.kind !== "oauth") return undefined;
    const scope = balance()?.scope ?? auth.scope;
    return scope?.organization ?? scope?.workspace ?? auth.accountName ?? "Account";
  };

  return <Card title={props.isNew ? "New profile" : "Edit profile"}>
    <View class="gap-3">
      <View class="gap-1.5">
        <Text class="text-sm font-medium text-neutral-900 dark:text-neutral-100">Provider</Text>
        <Choice label="Provider" value={draft().provider} options={PROVIDERS} disabled={frozen() || working()} onChange={(next) => void chooseProvider(next)} />
      </View>
      <Field label="Profile name" value={draft().name} onChange={(name) => draft.set({ ...draft(), name })} />
      <If when={!provider().presetUrl}>
        <Field label="Endpoint URL" value={draft().remoteUrl} placeholder="https://" onChange={(remoteUrl) => draft.set({ ...draft(), remoteUrl })} />
        <Muted text="Requires Attested Confidential Inference (ACI) support." />
      </If>
      <If when={provider().accountLogin}>
        <Choice label="Authentication method" value={method()} options={[{ value: "account", label: "Account" }, { value: "apiKey", label: "API key" }]} disabled={frozen() || working()}
          onChange={(next) => void account.cancel().then(() => method.set(next))} />
      </If>
      <If when={method() === "account" && provider().accountLogin} else={<View class="gap-1.5">
        <Field label={provider().keyLabel} secret value={apiKey()} placeholder={savedCredentialApplies() ? "Leave blank to keep the saved key" : `Paste your ${provider().keyLabel}`} onChange={(next) => apiKey.set(next)} />
        <Muted text={savedCredentialApplies() ? "Leave blank to keep the saved key." : "Stored securely on this device."} />
        <If when={capabilities.accountPortalLinks && provider().accountLogin}>
          <View class="flex-row">
            <Action label="Get API Key" disabled={working()} onPress={() => void api.openApiKeyPage(draft().provider).catch((error: unknown) => ops.error.set(failure("Could not open the API key page.", error)))} />
          </View>
        </If>
      </View>}>
        <If when={account.login() && !account.details() ? account.login() : undefined} else={<AccountSummary />}>
          {(login) => <View class="gap-2 rounded-lg border border-neutral-200 p-3 dark:border-neutral-700" role="status">
            <Text class="text-sm text-neutral-900 dark:text-neutral-100">Continue in your browser</Text>
            <If when={login().userCode}>{(code) => <Text class="select-text font-mono text-sm text-neutral-600 dark:text-neutral-300">{code()}</Text>}</If>
            <View class="flex-row flex-wrap gap-2">
              <Action label="Copy Sign-In Link" onPress={() => void api.copyText(login().url).then(() => notify("Sign-in link copied"), (error: unknown) => ops.error.set(failure("Could not copy the link.", error)))} />
              <Action label="Cancel Sign-In" onPress={() => void account.cancel()} />
            </View>
            <If when={isWeb}><Muted text={login().url} /></If>
          </View>}
        </If>
      </If>
      <Notice text={ops.error()} />
      <View class="mt-1 flex-row flex-wrap items-center justify-between gap-2">
        <If when={!props.isNew}>
          <Action label="Delete Profile" kind="danger" disabled={working() || frozen()} onPress={() => void remove()} />
        </If>
        <View class="ml-auto flex-row flex-wrap gap-2">
          <Action label="Cancel" disabled={ops.busy()} onPress={() => void close()} />
          <If when={!(method() === "account" && provider().accountLogin && !authorized() && !(savedCredentialApplies() && savedAuth()))}>
            <Action label={ops.busy() || frozen() ? "Saving…" : "Save"} kind="primary"
              disabled={working() || frozen() || !draft().name.trim() || !draft().remoteUrl.trim() || needsWorkspace()}
              onPress={() => void save()} />
          </If>
        </View>
      </View>
    </View>
  </Card>;

  /** The signed-in or saved account, with its workspace, balance and billing method; or the sign-in button. */
  function AccountSummary(): JSX.Element {
    return <If when={accountName()} else={
      <Action label={`Sign In to ${provider().label}`} kind="primary" disabled={working() || frozen() || !draft().name.trim()} onPress={() => void signIn()} />
    }>
      {(name) => <View class="gap-2">
        <List>
          <Row title={name()} description={balance()?.planName ? `${balance()?.planName}${balance()?.usedPercent != null ? ` · ${balance()?.usedPercent}% of weekly usage` : ""}` : undefined}>
            <If when={balance()?.balanceUsd != null && chosenFunding() !== "subscription"}>
              <Text class="text-sm tabular-nums text-neutral-900 dark:text-neutral-100">{formatMoney(Number(balance()?.balanceUsd ?? 0))}</Text>
            </If>
            <If when={capabilities.accountPortalLinks && balance()?.canTopUp}>
              <Action label="Billing" onPress={() => {
                const scope = balance()?.scope;
                const slug = draft().provider === "phala" ? scope?.workspaceSlug : scope?.organizationSlug;
                if (slug) void api.openTopUp(draft().provider, slug).catch((error: unknown) => ops.error.set(failure("Could not open billing.", error)));
              }} />
            </If>
            <Action label="Switch" disabled={working() || frozen()} onPress={() => void signIn()} />
          </Row>
        </List>
        <If when={provider().workspaces && workspaces().length > 0}>
          <View class="gap-1.5">
            <Text class="text-sm font-medium text-neutral-900 dark:text-neutral-100">Workspace</Text>
            <Select
              accessibilityLabel="Workspace"
              items={workspaces().map((workspace) => ({ value: String(workspace.id), title: workspace.name }))}
              value={chosenWorkspace() === undefined ? null : String(chosenWorkspace())}
              disabled={working() || frozen()}
              onChange={({ value }) => workspaceId.set(value === null ? undefined : Number(value))}
              trigger={<View class="rounded-lg border border-neutral-300 px-3 py-2 dark:border-neutral-600"><Text class="text-sm text-neutral-900 dark:text-neutral-100">{workspaces().find((workspace) => workspace.id === chosenWorkspace())?.name ?? "Select workspace"}</Text></View>}
            />
          </View>
        </If>
        <If when={!authorized() && workspaces().length === 0 ? savedAuth()?.scope?.workspace : undefined}>
          {(workspace) => <Muted text={`Workspace · ${workspace()}`} />}
        </If>
        <If when={!authorized() ? savedDetailsError() : undefined}>
          {(error) => <Notice text={error()} />}
        </If>
        <If when={redpillLogin()}>
          <Row title="Billing method">
            <Choice label="Billing method" value={chosenFunding()} options={[{ value: "subscription", label: "Subscription" }, { value: "credits", label: "Balance" }]} disabled={working() || frozen()} onChange={(next) => funding.set(next)} />
          </Row>
          <If when={chosenFunding() === "subscription"}>
            <Toggle title="Use balance beyond the plan" description="Other models, and use after the weekly limit, bill your credits up to an optional spending limit." checked={overflow() ?? savedAuth()?.overflowToCredits ?? false} disabled={working() || frozen()} onToggle={() => overflow.set(!(overflow() ?? savedAuth()?.overflowToCredits ?? false))} />
          </If>
        </If>
        <If when={!redpillLogin() && savedAuth()?.funding}>
          {(saved) => <Muted text={`Billing method · ${saved() === "subscription" ? `Subscription${savedAuth()?.overflowToCredits ? " · Balance use on" : ""}` : "Balance"}`} />}
        </If>
      </View>}
    </If>;
  }
}
