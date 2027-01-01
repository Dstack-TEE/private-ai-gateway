import { cleanup, computed, effect, linkedSignal, resource, signal, Text, untracked, View } from "nsh";
import type { JSX } from "nsh";
import { Avatar } from "nsh/base";
import { api, applyState, capabilities, isWeb, notify, refresh, report, section, state } from "../session";
import { BrandMark, providerMark, Button, Icon, IconButton, icons, SheetContent, SheetFrame, Field, Label, Muted, Segmented, toneColor, Select, PressTarget } from "../ui";
import {
  DEFAULT_SERVICE_PROVIDER, SERVICE_PROVIDERS,
  type AccountBalanceTarget, type AccountFunding, type AccountLoginDetails, type AppState, type ConfidentialProfile,
  type ConfidentialProfileInput, type LoginPresentation, type ServiceProvider,
} from "../../shared/contracts";
import { AuthoredError } from "../../shared/lib/error-message";
import { countOf, formatMoney, serviceHost } from "../../shared/lib/format";
import { activeProfile, profileIsAvailable } from "../../shared/lib/protection";
import { confirmedBilling, followBalance, weeklyUsage } from "../pages/account-balance";
import { openAllowed } from "../web-links";
import { confirm, failure, List, Notice, operation, Row, Toggle } from "./controls";

const PROVIDERS = Object.values(SERVICE_PROVIDERS).map((provider) => ({ value: provider.id, label: provider.label, mark: providerMark(provider.id) }));

function connectionRequirement(profile: Pick<ConfidentialProfile, "provider">): string {
  const provider = SERVICE_PROVIDERS[profile.provider];
  return provider.accountLogin ? `Sign in to ${provider.label} or add an API key` : "Add an API key";
}

function profileScope(profile: ConfidentialProfile): string {
  if (profile.auth.kind !== "oauth") return "";
  const scope = profile.auth.scope;
  return [scope?.organization, scope?.workspace].filter(Boolean).join(" / ");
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
export function Profiles(props: { onClose: () => void }): JSX.Element {
  const editing = linkedSignal<Editing>(() => {
    if (section() !== "profile-setup") return null;
    const current = untracked(state);
    const active = activeProfile(current);
    return active && !profileIsAvailable(active, current) ? { profileId: active.id } : { startAfterSave: !current.profiles.length };
  });
  const editor = computed(() => {
    const open = editing();
    if (open?.profileId && !state().profiles.some((profile) => profile.id === open.profileId)) return null;
    return open;
  });
  const ops = operation();
  const message = signal<string | undefined>(undefined);
  const busy = () => state().status === "verifying" || ops.busy();

  // A delayed activation or save must not dismiss a sheet opened afterwards.
  let disposed = false;
  cleanup(() => { disposed = true; });
  const close = () => { if (!disposed) props.onClose(); };
  const select = (profile: ConfidentialProfile) => {
    if (profile.id === state().activeProfileId) return close();
    // Protection restarts on the profile it switches to, which needs a credential first.
    if (state().sessionActive && !profile.credentialSaved) {
      editing.set({ profileId: profile.id });
      return;
    }
    void ops.run(async () => {
      await applyState(api.activateProfile(profile.id));
      notify(`Using ${profile.name}`);
      close();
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

  const title = () => {
    const current = editor();
    if (!current) return "Profiles";
    return current.profileId ? "Edit profile" : "New profile";
  };
  return <SheetFrame open title={title()} onClose={props.onClose}>
    <If when={editor()} else={<SheetContent footer={
      <>
        <Button label="Import…" disabled={busy()} onPress={() => void importProfiles()} />
        <Button label="Export…" disabled={busy() || state().profiles.length === 0} onPress={() => void ops.run(() => api.saveProfileExport())} />
        <Button label="Add Profile…" variant="primary" disabled={busy()} onPress={() => editing.set({ startAfterSave: state().profiles.length === 0 })} />
      </>
    }>
      <View class="min-h-40 gap-4">
        <Muted text="Choose a profile to use when protection starts." />
        <If when={!profileIsAvailable(activeProfile(state()), state())}>
          <Notice tone="warning" text={activeProfile(state()) ? `${connectionRequirement(activeProfile(state()) ?? { provider: DEFAULT_SERVICE_PROVIDER })} for “${activeProfile(state())?.name ?? ""}” to start protection.` : "Add a profile to start protection."} />
        </If>
        <If when={state().profiles.length > 0}>
          <List>
            <Each of={state().profiles} key={(profile) => profile.id}>
              {(profile) => <View class={`min-h-20 flex-row items-center gap-3 border-b border-border px-4 last:border-b-0 ${profile().id === state().activeProfileId ? "bg-muted" : "hover:bg-muted/50"}`}>
                <PressTarget
                  class="min-w-0 flex-1 flex-row items-center gap-3 rounded-md py-4"
                  accessibilityLabel={`Use ${profile().name}`}
                  selected={profile().id === state().activeProfileId}
                  disabled={busy()}
                  onPress={() => select(profile())}
                >
                  <If when={providerMark(profile().provider)}>{(mark) => <BrandMark large source={mark()} />}</If>
                  <View class="min-w-0 flex-1 gap-0.5">
                    <Text class="text-sm font-semibold text-card-foreground">{profile().name}</Text>
                    <If when={profileScope(profile())}>{(scope) => <Text class="text-sm text-card-foreground">{scope()}</Text>}</If>
                    <Text class="text-xs text-muted-foreground">{`${serviceHost(profile().remoteUrl)} · ${profileIsAvailable(profile(), state()) ? "Ready" : connectionRequirement(profile())}`}</Text>
                  </View>
                  <If when={profile().id === state().activeProfileId}><Icon source={icons.check} color={toneColor("success")} /></If>
                </PressTarget>
                <IconButton ghost size="sm" icon={icons.pencil} label={`Edit ${profile().name}`} disabled={busy()} onPress={() => editing.set({ profileId: profile().id })} />
              </View>}
            </Each>
          </List>
        </If>
        <Notice text={ops.error()} />
        <Notice tone="neutral" text={message()} />
      </View>
    </SheetContent>}>
      {(open) => <ProfileEditor
        profile={state().profiles.find((profile) => profile.id === open().profileId)}
        isNew={open().profileId === undefined}
        startAfterSave={open().startAfterSave ?? false}
        onClose={() => {
          if (section() === "profile-setup" && open().startAfterSave) close();
          else editing.set(null);
        }}
      />}
    </If>
  </SheetFrame>;
}

/**
 * A browser sign-in for a draft profile: the shell presents the page, this
 * polls until the account is authorized, and an abandoned one is discarded.
 */
function accountLogin(onError: (error: unknown) => void) {
  const login = signal<LoginPresentation | undefined>(undefined);
  const details = signal<AccountLoginDetails | undefined>(undefined);
  let timer: ReturnType<typeof setTimeout> | undefined;
  let generation = 0;
  let disposed = false;
  let waiting: ((value: AccountLoginDetails | null) => void) | undefined;
  const stop = () => {
    generation++;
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
  cleanup(() => {
    disposed = true;
    void discard().catch(() => undefined);
  });
  return {
    login,
    details,
    /** Resolves with the account once signed in, or `null` when cancelled. */
    async authorize(profile: ConfidentialProfileInput): Promise<{ login: LoginPresentation; details: AccountLoginDetails } | null> {
      if (disposed) return null;
      const previous = discard();
      const attempt = generation;
      await previous;
      if (attempt !== generation) return null;
      const started = await api.beginAccountLogin(profile);
      if (attempt !== generation) {
        await api.cancelAccountLogin(started.id);
        return null;
      }
      login.set(started);
      const result = await new Promise<AccountLoginDetails | null>((resolve, reject) => {
        waiting = resolve;
        const poll = () => {
          timer = setTimeout(() => {
            api.pollAccountLogin(started.id).then((next) => {
              if (attempt !== generation) return;
              if (next) { waiting = undefined; resolve(next); } else poll();
            }, (error: unknown) => {
              if (attempt !== generation) return;
              waiting = undefined;
              reject(error);
            });
          }, 1_000);
        };
        poll();
      }).catch(async (error: unknown) => {
        if (attempt !== generation) return null;
        await discard().catch(() => undefined);
        throw error;
      });
      if (!result || attempt !== generation) return null;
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
  const saving = signal(false);
  const apiKey = signal("");
  const method = signal<"account" | "apiKey">(original?.auth.kind === "apiKey" || !initialProvider.accountLogin ? "apiKey" : "account");
  const workspaceId = signal<number | undefined>(undefined);
  const funding = signal<AccountFunding | undefined>(undefined);
  const overflow = signal<boolean | undefined>(undefined);
  const ops = operation();
  const account = accountLogin((error) => ops.error.set(failure("Could not cancel the sign-in.", error)));
  /** A Phala sign-in still waiting after 30 seconds: it may be approved, with Phala Cloud not done yet. */
  const slowLogin = signal(false);
  effect(() => {
    slowLogin.set(false);
    if (!account.login() || account.details() || draft().provider !== "phala") return;
    const timer = setTimeout(() => slowLogin.set(true), 30_000);
    return () => clearTimeout(timer);
  });

  const provider = () => SERVICE_PROVIDERS[draft().provider];
  const running = () => state().protection.action.operation === "stop";
  const frozen = () => state().status === "verifying";
  const working = () => ops.busy() || Boolean(account.login() && !account.details());
  // The live profile: another window or the CLI can replace its credential while this is open.
  const savedCredentialApplies = () => {
    const profile = props.profile;
    if (!profile?.credentialSaved) return false;
    const unchanged = profile.provider === draft().provider && profile.remoteUrl.replace(/\/$/, "") === draft().remoteUrl.trim().replace(/\/$/, "");
    return unchanged && profile.auth.kind === (method() === "account" ? "oauth" : "apiKey");
  };
  const savedAuth = () => props.profile?.auth.kind === "oauth" ? props.profile.auth : undefined;
  const authorized = () => account.details()?.auth.kind === "oauth" ? account.details() : undefined;
  const hasCredential = () => Boolean(authorized() || savedCredentialApplies() || (method() === "apiKey" && apiKey().trim()));
  const redpillLogin = () => draft().provider === "redpill" && Boolean(authorized());
  /** The saved account's workspaces, to choose another one, which needs a new sign-in. */
  const detailsTarget = computed(() => {
    const profile = props.profile;
    return profile && savedAuth() && profile.credentialSaved && initialProvider.workspaces ? JSON.stringify([profile.id, profile.credentialRef]) : undefined;
  });
  const loadedDetails = resource(detailsTarget, async (target) => ({ target, details: await api.getAccountDetails(draft().id) }));
  const savedDetails = () => loadedDetails()?.target === detailsTarget() ? loadedDetails()?.details : undefined;
  const savedDetailsError = () => loadedDetails.error() ? failure("Could not load account workspaces.", loadedDetails.error()) : undefined;
  const savedWorkspaceId = () => savedAuth()?.scope?.workspaceId ?? undefined;
  const workspaces = () => account.details()?.workspaces ?? (savedCredentialApplies() ? savedDetails()?.workspaces : undefined) ?? [];
  const chosenWorkspace = () => workspaceId() ?? (authorized()
    ? workspaces().length === 1 ? workspaces()[0]?.id : undefined
    : savedWorkspaceId());
  const needsWorkspace = () => Boolean(authorized() && provider().workspaces && workspaces().length && chosenWorkspace() === undefined);

  /** What to read a balance for, and the saved credential it belongs to. */
  const balanceTarget = computed((): { account: AccountBalanceTarget; credentialRef?: string } | undefined => {
    const login = account.login();
    if (authorized() && login) return { account: { kind: "login", id: login.id } };
    const profile = props.profile;
    if (profile && savedAuth() && savedCredentialApplies()) return { account: { kind: "profile", profileId: profile.id }, credentialRef: profile.credentialRef };
    return undefined;
  }, { equals: (a, b) => JSON.stringify(a) === JSON.stringify(b) });
  const balances = resource(balanceTarget, async (target) => ({
    target, result: await api.getAccountBalance(target.account),
  }));
  const balance = () => {
    if (balances.error()) return null;
    return balances()?.target === balanceTarget() ? balances()?.result : undefined;
  };
  const confirmed = confirmedBilling(balanceTarget, balance);
  const checkingBilling = () => redpillLogin() && (balance() === undefined || balances.loading());
  // Only active personal plans return weekly usage, including 0% at the start of a week.
  const eligible = () => redpillLogin() && balance()?.usedPercent != null;
  const previousBilling = () => {
    const current = authorized()?.auth;
    const saved = savedAuth();
    if (current?.kind !== "oauth" || !current.scope?.organizationId) return undefined;
    return saved?.accountId === current.accountId && saved.scope?.organizationId === current.scope.organizationId ? saved : undefined;
  };
  const chosenFunding = () => {
    // What the account reports now wins over the billing method saved with the profile.
    if (!redpillLogin()) return confirmed()?.funding ?? accountAuth()?.funding;
    return eligible() ? funding() ?? previousBilling()?.funding ?? "subscription" : "credits";
  };
  const balanceUnavailable = () => {
    const current = balance();
    if (!current) return current === null;
    return current.balanceUsd == null && chosenFunding() !== "subscription";
  };
  const useOverflow = () => overflow() ?? previousBilling()?.overflowToCredits ?? false;
  followBalance(() => Boolean(balanceTarget()), balances);

  const chooseProvider = async (next: ServiceProvider) => {
    ops.clear();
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
  };

  const finish = async (save: Promise<AppState>) => {
    const id = draft().id;
    const start = props.startAfterSave;
    saving.set(true);
    const saved = await applyState(save).finally(() => saving.set(false));
    notify(props.isNew ? "Profile added" : "Profile saved");
    props.onClose();
    // A failed start must not leave a successfully saved profile looking unsaved.
    if (start && saved.activeProfileId === id) await applyState(api.start(saved.config)).catch(report);
  };
  const saveLogin = (login: LoginPresentation) => finish((async () => {
    const workspace = chosenWorkspace();
    if (checkingBilling()) throw new AuthoredError("Wait for the billing method to load.");
    const billing = redpillLogin() ? chosenFunding() : undefined;
    const saved = await api.saveAccountLogin(login.id, draft(), workspace, billing, billing === "subscription" ? useOverflow() : undefined);
    account.consume();
    return saved;
  })());

  /** Review RedPill billing and workspace before Save. Phala selects its workspace in the browser. */
  const signInFlow = async (workspace?: number): Promise<void> => {
    if (running() && draft().provider === "phala" && !await confirm({
      title: "Sign in and restart protection?",
      message: "Signing in to this account restarts protection. In-flight requests may be interrupted.",
      confirmLabel: "Continue",
    })) return;
    if (workspace === undefined) workspaceId.set(undefined);
    funding.set(undefined);
    overflow.set(undefined);
    const signedIn = await account.authorize(draft());
    if (!signedIn || account.login()?.id !== signedIn.login.id) return;
    if (workspace !== undefined && !signedIn.details.workspaces.some((item) => item.id === workspace)) {
      workspaceId.set(undefined);
      throw new AuthoredError("The selected workspace is no longer available. Choose a workspace and save again.");
    }
    if (draft().provider !== "redpill") await saveLogin(signedIn.login);
  };
  const signIn = () => ops.run(() => signInFlow());

  const save = () => ops.run(async () => {
    // Another workspace of the saved account needs a new sign-in.
    const workspace = workspaceId();
    if (!authorized() && method() === "account" && provider().workspaces && savedCredentialApplies() && workspace !== undefined && workspace !== savedWorkspaceId()) {
      await signInFlow(workspace);
      return;
    }
    const billing = chosenFunding();
    if (running() && !await confirm({
      title: "Save and restart protection?",
      message: "Saving makes this profile active and restarts protection. In-flight requests may be interrupted.",
      confirmLabel: "Save and Restart",
    })) return;
    const login = account.login();
    if (authorized() && login && method() === "account") {
      if (needsWorkspace()) throw new AuthoredError("Choose a workspace.");
      if (billing !== chosenFunding()) throw new AuthoredError("Billing changed. Review the billing method before saving.");
      await saveLogin(login);
      return;
    }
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
    if (needsStop) await applyState(api.stop());
    await applyState(api.deleteProfile(draft().id));
    await account.cancel();
    notify("Profile deleted");
    props.onClose();
  });

  const close = async () => {
    await account.cancel();
    props.onClose();
  };
  const accountAuth = () => {
    const auth = authorized()?.auth ?? (savedCredentialApplies() ? savedAuth() : undefined);
    return auth?.kind === "oauth" ? auth : undefined;
  };
  const accountName = () => {
    const auth = accountAuth();
    if (!auth) return undefined;
    return balance()?.scope.organization ?? auth.scope?.organization ?? balance()?.scope.workspace ?? auth.scope?.workspace ?? auth.accountName ?? "Account";
  };

  return <SheetContent footer={
    <View class="w-full flex-row flex-wrap items-center justify-between gap-2">
      <If when={!props.isNew}>
        <Button label="Delete Profile" variant="danger" disabled={working() || frozen()} onPress={() => void remove()} />
      </If>
      <View class="ml-auto flex-row flex-wrap gap-2">
        <Button label="Cancel" disabled={ops.busy()} onPress={() => void close()} />
        <If when={method() === "apiKey" || Boolean(authorized()) || (savedCredentialApplies() && !account.login())}>
          <Button label={saving() ? "Saving…" : redpillLogin() && balanceUnavailable() ? "Save with Balance" : "Save"} loading={saving()} variant="primary"
            disabled={working() || frozen() || !draft().name.trim() || !draft().remoteUrl.trim() || needsWorkspace() || checkingBilling() || !hasCredential()}
            onPress={() => void save()} />
        </If>
      </View>
    </View>
  }>
    <View class="gap-4">
      <View class="gap-2">
        <Label text="Provider" />
        <Segmented fullWidth label="Provider" value={draft().provider} options={PROVIDERS} disabled={frozen() || working()} onChange={(next) => { void chooseProvider(next); }} />
      </View>
      <View class="flex-row flex-wrap gap-4">
        <View class="min-w-48 flex-1">
          <Field disabled={working() || frozen()} label="Profile name" value={draft().name} onChange={(name) => draft.set({ ...draft(), name })} />
        </View>
        <If when={provider().accountLogin}>
          <View class="min-w-48 flex-1 gap-2">
            <Label text="Authentication method" />
            <Segmented fullWidth label="Authentication method" value={method()} options={[{ value: "account", label: "Account" }, { value: "apiKey", label: "API key" }]} disabled={frozen() || working()}
              onChange={(next) => { ops.clear(); void account.cancel().then(() => method.set(next)); }} />
          </View>
        </If>
      </View>
      <If when={!provider().presetUrl}>
        <Field disabled={working() || frozen()} label="Endpoint URL" value={draft().remoteUrl} placeholder="https://" onChange={(remoteUrl) => draft.set({ ...draft(), remoteUrl })} />
        <View class="flex-row flex-wrap items-center gap-1">
          <Muted text="Requires ACI support." />
          <Button label="About ACI" variant="link" size="sm" trailingIcon={icons.externalLink} onPress={() => void ops.run(() => api.openAboutLink("aci"))} />
        </View>
      </If>
      <If when={method() === "account" && provider().accountLogin} else={<View class="gap-1.5">
        <Field disabled={working() || frozen()} label={provider().keyLabel} secret value={apiKey()} placeholder={savedCredentialApplies() ? "Leave blank to keep the saved key" : `Paste your ${provider().keyLabel}`} onChange={(next) => apiKey.set(next)} />
        <Muted text={savedCredentialApplies() ? "Leave blank to keep the saved key." : "Stored securely on this device."} />
        <If when={capabilities.accountPortalLinks && provider().accountLogin}>
          <View class="flex-row">
            <Button label="Get API Key" disabled={working()} onPress={() => void api.openApiKeyPage(draft().provider).catch((error: unknown) => ops.error.set(failure("Could not open the API key page.", error)))} />
          </View>
        </If>
      </View>}>
        <If when={account.login() && !account.details() ? account.login() : undefined} else={<AccountSummary />}>
          {(login) => <View class="gap-3 rounded-(--radius-group) bg-muted p-4" role="status">
            <Text class="text-sm text-foreground">Continue in your browser</Text>
            <If when={slowLogin()}><Muted text="Already approved? Phala Cloud can take a few minutes to finish. Keep waiting, or cancel and sign in again." /></If>
            <If when={login().userCode}>{(code) => <Text class="select-text font-mono text-sm text-muted-foreground">{code()}</Text>}</If>
            <View class="flex-row flex-wrap gap-2">
              <If when={isWeb && login().url.startsWith("https://")}>
                <Button label="Open Sign-In Page" trailingIcon={icons.externalLink} onPress={() => {
                  try {
                    openAllowed(login().url);
                  } catch (error) {
                    ops.error.set(failure("Could not open sign-in.", error));
                  }
                }} />
              </If>
              <Button label="Copy Sign-In Link" onPress={() => void api.copyText(login().url).then(() => notify("Sign-in link copied"), (error: unknown) => ops.error.set(failure("Could not copy the link.", error)))} />
              <Button label="Cancel Sign-In" onPress={() => void account.cancel()} />
            </View>
          </View>}
        </If>
      </If>
      <Notice text={ops.error()} />
    </View>
  </SheetContent>;

  /** The signed-in or saved account, with its workspace, balance and billing method; or the sign-in button. */
  function AccountSummary(): JSX.Element {
    const organization = () => draft().provider === "redpill" && capabilities.accountPortalLinks
      ? balance()?.scope.organizationSlug ?? accountAuth()?.scope?.organizationSlug : undefined;
    const billing = () => {
      const current = balance();
      if (!capabilities.accountPortalLinks || !current?.canTopUp || chosenFunding() === "subscription") return undefined;
      return draft().provider === "phala" ? current.scope.workspaceSlug : current.scope.organizationSlug;
    };
    const usage = () => {
      const current = balance();
      return current ? weeklyUsage(current, draft().provider) : undefined;
    };
    // Phala Cloud's approval page chose the key's billing; it cannot change here.
    const phalaFunding = () => draft().provider === "phala" ? chosenFunding() : undefined;
    const fixedBilling = () => {
      if (chosenFunding() !== "subscription") return "Balance";
      const balanceUse = confirmed()?.overflowToCredits ?? accountAuth()?.overflowToCredits;
      if (balanceUse) return "Subscription · Balance use on";
      return phalaFunding() && balanceUse === false ? "Subscription · Balance use off" : "Subscription";
    };
    const billingDescription = () => phalaFunding()
      ? [chosenFunding() === "subscription" ? usage() : undefined, "Chosen in Phala Cloud. Sign in again to change it."].filter(Boolean).join("\n")
      : usage();
    return <If when={accountName()} else={
      <Button label={`Sign In to ${provider().label}`} mark={providerMark(draft().provider)} variant="primary" disabled={working() || frozen() || !draft().name.trim()} onPress={() => void signIn()} />
    }>
      {(name) => <View class="gap-4">
        <View class="flex-row flex-wrap items-center gap-3">
          <View class="min-w-32 flex-1 flex-row items-center gap-3">
            <Avatar name={name()} src={accountAuth()?.images?.organization} accessibilityLabel="" class="size-8 rounded-full"
              imageClass="rounded-full" fallbackClass="items-center justify-center rounded-full bg-muted text-xs text-muted-foreground" />
            <View class="min-w-0 flex-1 gap-0.5">
              <Text class="text-xs text-muted-foreground">{provider().workspaces ? "Organization" : "Workspace"}</Text>
              <Text class="text-sm font-semibold text-foreground">{name()}</Text>
            </View>
          </View>
          <View class="flex-row gap-2">
            <If when={organization()}>
              {(slug) => <Button label="Manage" disabled={working() || frozen()} onPress={() => void ops.run(() => api.openOrganization(slug()))} />}
            </If>
            <Button label="Switch" disabled={working() || frozen()} onPress={() => void signIn()} />
          </View>
        </View>
        <If when={provider().workspaces && workspaces().length > 0}>
          <Select
            label="Workspace"
            placeholder="Select workspace"
            options={workspaces().map((workspace) => ({ value: String(workspace.id), label: workspace.name }))}
            value={chosenWorkspace() === undefined ? "" : String(chosenWorkspace())}
            disabled={working() || frozen()}
            onChange={(value) => { ops.clear(); workspaceId.set(value === "" ? undefined : Number(value)); }}
          />
        </If>
        <If when={provider().workspaces && !authorized() && workspaces().length === 0 ? savedAuth()?.scope?.workspace : undefined}>
          {(workspace) => <Muted text={`Workspace · ${workspace()}`} />}
        </If>
        <If when={provider().workspaces && !authorized() && !savedDetails() && !savedDetailsError()}>
          <Muted text="Loading workspaces…" />
        </If>
        <If when={provider().workspaces && !authorized() ? savedDetailsError() : undefined}>
          {(error) => <Notice text={error()} />}
        </If>
        <If when={balance() === undefined} else={
          <List>
            <If when={eligible() || chosenFunding() === "subscription" || phalaFunding()}>
              <Row title="Billing method" description={billingDescription()}>
                <If when={eligible()} else={
                  <Text class="text-sm text-foreground">{fixedBilling()}</Text>
                }>
                  <Segmented label="Billing method" value={chosenFunding()} options={[{ value: "subscription", label: "Subscription" }, { value: "credits", label: "Balance" }]} disabled={working() || frozen()} onChange={(next) => { ops.clear(); funding.set(next); }} />
                </If>
              </Row>
            </If>
            <If when={eligible() && chosenFunding() === "subscription"}>
              <Toggle title="Use balance beyond the plan" description="Pay for other models and usage above the weekly limit with your balance." checked={useOverflow()} disabled={working() || frozen()} onToggle={() => overflow.set(!useOverflow())} />
            </If>
            <If when={chosenFunding() !== "subscription" && balance()?.balanceUsd != null}>
              <Row title="Balance" description={eligible() ? undefined : usage()}>
                <Text class="text-sm tabular-nums text-card-foreground">{formatMoney(Number(balance()?.balanceUsd))}</Text>
                <If when={billing()}>
                  {(slug) => <Button label="Billing" disabled={working() || frozen()} onPress={() => void ops.run(() => api.openTopUp(draft().provider, slug()))} />}
                </If>
              </Row>
            </If>
            <If when={balanceUnavailable()}>
              <Row title={balances.error() ? "Could not load balance" : "Balance unavailable"}>
                <Button label="Retry" disabled={working()} loading={balances.loading()} onPress={() => balances.refetch()} />
              </Row>
            </If>
          </List>
        }>
          <Muted text="Loading billing details…" />
        </If>
      </View>}
    </If>;
  }
}
