import { cleanup, computed, resource, signal, Text, View, type JSX } from "nsh";
import type { AccountBalance, AppState, ConfidentialProfile } from "../shared/contracts";
import { api, capabilities, navigate, refresh, report, state } from "./session";
import { Action, Card, Muted } from "./ui";
import { agentsView, followAgents } from "./pages/agents";
import { AccessNotice, AgentRow } from "./pages/agent-row";
import { CardHeader, Divider, Empty, Icon, IconButton, OutlineButton, Stat, StateLabel, SURFACE, Toggle, TONE_TEXT, useCopy } from "./pages/kit";
import { icons } from "./pages/icons";
import { LocalApiExamples } from "./pages/local-api-examples";
import { elapsed, formatMediaUsage, formatMoney, formatTokens } from "./pages/format";
import { receiptSheet, UsageRow } from "./pages/receipt";

function activeProfile(current: AppState): ConfidentialProfile | undefined {
  return current.profiles.find((profile) => profile.id === current.activeProfileId);
}

const CHECK_SUBJECTS: Record<string, string> = {
  "id-1": "Hardware attestation",
  "id-2": "Session binding",
  "id-3": "Service keys",
  "id-4": "Service configuration",
  "id-5": "Key custody",
  "id-6": "Attested connection",
};

/** Protection, the current session, the Local API, agents and the latest requests at a glance. */
export function Overview(): JSX.Element {
  followAgents();
  const receipt = receiptSheet();
  const clientKey = resource(() => `${state().clientKeyRevision}:${state().clientKeyAvailable ?? ""}`, () => api.getClientKey());
  cleanup(api.onClientKeyChange(() => clientKey.refetch()));
  const tokenVisible = signal(false);
  const examplesOpen = signal(false);
  const protectedNow = () => state().protection.phase === "protected";
  const backendDown = () => state().backendConnected === false;
  const sessionShown = () => protectedNow() || state().sessionActive || state().reconnecting;
  const recent = () => sessionShown() ? state().activity.slice(0, 10) : [];
  const previewAgents = () => agentsView.agents().filter((agent) => agent.installed).slice(0, 4);
  const recentEmpty = () => backendDown()
    ? "Requests appear here once the background service is running."
    : state().protection.action.operation === "stop" || state().sessionActive ? "No requests in this session yet." : "Start protection to begin a new session.";
  return (
    <View class="@container/overview w-full max-w-[960px] self-center gap-4">
      <View class="flex-row gap-4 @max-[600px]/overview:flex-col">
        <View class="min-w-0 flex-1"><StatusCard /></View>
        <View class="min-w-0 flex-1">
          <If when={state().profiles.length === 0 && !backendDown()} else={<SessionSummary active={sessionShown()} />}>
            <GettingStarted />
          </If>
        </View>
      </View>
      <View class="flex-row items-stretch gap-4 @max-[600px]/overview:flex-col">
        <View class="min-w-0 flex-1 gap-4">
          <Card>
            <CardHeader
              title="Local API"
              description="Use private AI in your tools."
              adornment={
                <View class="flex-row items-center gap-2">
                  <IconButton ghost size="xs" label="Local API examples" icon={icons.circleHelp} onPress={() => examplesOpen.set(true)} />
                  <StateLabel tone={protectedNow() && state().proxyUrl ? "success" : "neutral"} text={protectedNow() && state().proxyUrl ? "Available" : "Unavailable"} />
                </View>
              }
              action={<IconButton label="Local API settings" icon={icons.settings} onPress={() => navigate("settings", "local-api")} />}
            />
            <LocalApiPanel visible={tokenVisible()} onToggle={() => tokenVisible.update((v) => !v)} token={clientKey() || undefined} />
          </Card>
          <Card>
            <CardHeader title="Agents" description="Use private AI in your agents." action={<Action label="View All" onPress={() => navigate("agents")} />} />
            <View class="min-h-[252px] justify-center">
            <If when={agentsView.access() === "authorized"} else={<AccessNotice />}>
              <If when={previewAgents().length > 0} else={<Empty text={agentsView.problem() ? "Agent detection unavailable" : agentsView.detecting() ? "Detecting agents…" : "No agents detected"} />}>
                <View class="gap-3">
                  <Each of={previewAgents()} key={(agent) => agent.id}>
                    {(agent) => <AgentRow compact agent={agent()} detectionLabel={agentsView.detectionLabel()} disabled={agentsView.locked() || Boolean(agentsView.detectionLabel())} />}
                  </Each>
                </View>
              </If>
            </If>
            </View>
          </Card>
        </View>
        <View class="min-w-0 flex-1">
          <Card stretch>
            <CardHeader title="Recent usage" description="Latest requests in this session." action={<Action label="View All" onPress={() => navigate("usage")} />} />
            <If when={recent().length > 0} else={<Empty text={recentEmpty()} />}>
              <View>
                <Each of={recent()} key={(item) => item.id}>
                  {(item, index) => (
                    <View>
                      <If when={index() > 0}><Divider /></If>
                      <UsageRow activity={item()} onOpen={() => receipt.open(item())} />
                    </View>
                  )}
                </Each>
              </View>
            </If>
          </Card>
        </View>
      </View>
      {receipt.view()}
      <If when={examplesOpen()}>
        <LocalApiExamples token={clientKey() || undefined} visible={tokenVisible()} onClose={() => examplesOpen.set(false)} />
      </If>
    </View>
  );
}

/**
 * Protection's state and switch, why verification failed or the service is
 * down and the way out, the active profile and its account balance.
 */
function StatusCard(): JSX.Element {
  const protection = () => state().protection;
  const protectedNow = () => protection().phase === "protected";
  const profile = () => activeProfile(state());
  // A signed-in account always has a balance; an API key's only while it is in use.
  const balanceProfile = () => {
    const current = profile();
    return current && (current.auth.kind === "oauth" || (protectedNow() && current.credentialSaved)) ? current : undefined;
  };
  const failedCheck = () => protection().phase === "verificationFailed" ? state().checks.find((check) => check.status === "fail") : undefined;
  // A check can pass with a caveat, such as a TCB status that needs attention.
  const warning = () => protectedNow() ? state().checks.find((check) => check.status === "pass" && check.warning)?.warning : undefined;
  const backendDown = () => state().backendConnected === false;
  const appUpdated = () => state().appOutdated === true;
  const verifying = () => protection().phase === "verifying" || protection().phase === "verifyingConfiguration";
  const retrying = () => protection().phase === "verificationFailed" && state().reconnecting;
  const pending = signal(false);
  const startingBackend = signal(false);
  const now = signal(Date.now());
  const timer = setInterval(() => now.set(Date.now()), 1_000);
  cleanup(() => clearInterval(timer));
  const sessionTime = () => {
    const since = protectedNow() ? state().protectedSince : undefined;
    return since === undefined ? undefined : elapsed(Math.max(0, Math.floor(now() / 1_000) - since));
  };
  const toggle = async () => {
    const { action } = protection();
    if (!action.enabled || pending() || protection().phase === "starting") return;
    if (action.operation === "setUpProfile") {
      navigate("settings", "profiles");
      return;
    }
    pending.set(true);
    try {
      if (action.operation === "stop") await api.stop();
      else await api.start(state().config);
      await refresh();
    } catch (error) {
      report(error);
    } finally {
      pending.set(false);
    }
  };
  const startBackend = async () => {
    if (startingBackend()) return;
    startingBackend.set(true);
    try {
      await api.startBackendService();
      await refresh();
    } catch (error) {
      report(error);
    } finally {
      startingBackend.set(false);
    }
  };
  const relaunch = () => {
    const restart = api.relaunch;
    if (restart) void restart().catch(report);
  };
  // Work under way spins; only an outcome shows a shield.
  const statusIcon = () => protectedNow() ? icons.shieldCheck
    : protection().phase === "reconnecting" ? icons.refreshCw
    : verifying() ? icons.loaderCircle
    : icons.shieldX;
  const toneColor = () => ({ success: "#4d7c0f", warning: "#92400e", danger: "#b91c1c", neutral: undefined })[protection().tone];
  // Protection needing a profile first has nothing to switch: the profile button sets one up.
  const switchShown = () => !backendDown() && !(protection().action.operation === "setUpProfile" && protection().action.enabled);
  return (
    <View
      role="region"
      accessibilityLabel="Protection status"
      class={`min-h-36 flex-1 ${SURFACE} ${protectedNow() ? "ring-[#8BC34A] shadow-lime-500/10 dark:ring-[#A5D66D]" : ""}`}
    >
      <View class="flex-row items-start justify-between gap-3">
        <View class="min-w-0 flex-1 gap-1">
          <View class="flex-row items-center gap-1.5">
            <Icon source={statusIcon()} size={24} muted={protection().tone === "neutral"} color={toneColor()} />
            <Text accessibilityLiveRegion="polite" class={`min-w-0 flex-1 text-2xl font-semibold ${TONE_TEXT[protection().tone]}`}>{protection().title}</Text>
          </View>
          <If when={retrying()}><Muted text="Retrying…" /></If>
          <If when={verifying() && state().progress}><Muted text={`${state().progress ?? ""}…`} /></If>
          <If when={sessionTime()}>
            <Text class="font-mono text-xs text-neutral-500 dark:text-neutral-400" accessibilityLabel={`Session elapsed ${sessionTime() ?? ""}`}>{sessionTime()}</Text>
          </If>
        </View>
        <If when={switchShown()}>
          <View class="min-h-8 justify-center">
            <Toggle
              label="Protection"
              checked={protection().action.operation === "stop"}
              disabled={!protection().action.enabled || pending()}
              busy={pending()}
              onToggle={() => void toggle()}
            />
          </View>
        </If>
      </View>
      <If when={failedCheck()}>
        {(check) => (
          <View class="gap-0.5">
            <Text class="text-xs font-medium text-neutral-900 dark:text-neutral-100">{`Check did not pass: ${CHECK_SUBJECTS[check().id] ?? check().title}`}</Text>
            <Text class="select-text text-xs text-neutral-500 dark:text-neutral-400">{check().detail}</Text>
          </View>
        )}
      </If>
      <If when={warning()}>
        <Text class="text-xs text-amber-800 dark:text-amber-400">{`Warning: ${warning() ?? ""}`}</Text>
      </If>
      {/* The problem is the title; the cause and the way out follow it. */}
      <If when={backendDown() && state().error}>
        <If when={appUpdated()} else={
          <View class="gap-0.5">
            <Text class="select-text text-xs text-neutral-500 dark:text-neutral-400">{`Details: ${state().error ?? ""}`}</Text>
            <Muted text="Start the background service to continue. If it keeps stopping, export diagnostics from Settings and report the problem." />
          </View>
        }>
          <View class="gap-0.5">
            <Text class="text-xs font-medium text-neutral-900 dark:text-neutral-100">The app was updated.</Text>
            <Muted text="Restart the app to use the new version. The background service keeps running." />
          </View>
        </If>
      </If>
      <View class="mt-auto flex-row flex-wrap items-center gap-2">
        <If when={appUpdated() && api.relaunch} else={
          <If when={backendDown()} else={
            <>
              <View class="w-[140px] min-w-0">
                <OutlineButton
                  label={profile()?.name ?? "Add Profile…"}
                  accessibilityLabel={profile() ? `Profiles: ${profile()?.name ?? ""}` : "Add Profile…"}
                  icon={profile() ? undefined : icons.plus}
                  trailingIcon={profile() ? icons.chevronDown : undefined}
                  onPress={() => navigate("settings", "profiles")}
                />
              </View>
              <If when={balanceProfile()}>
                {(shown) => <AccountBalanceValue profile={shown()} enabled={protectedNow()} />}
              </If>
              <IconButton size="sm" label="Privacy verification" icon={icons.info} onPress={() => navigate("settings", "privacy")} />
            </>
          }>
            <OutlineButton icon={icons.refreshCw} label={startingBackend() ? "Starting…" : "Start Background Service"} disabled={startingBackend()} onPress={() => void startBackend()} />
          </If>
        }>
          <OutlineButton icon={icons.rotateCw} label="Restart App" onPress={relaunch} />
        </If>
      </View>
    </View>
  );
}

/**
 * The active profile's balance or subscription usage, read again each minute
 * while protection is on. Pressing a balance opens billing where the
 * distribution allows account portal links.
 */
function AccountBalanceValue(props: { profile: ConfidentialProfile; enabled: boolean }): JSX.Element {
  const tick = signal(0);
  const timer = setInterval(() => tick.update((n) => n + 1), 60_000);
  cleanup(() => clearInterval(timer));
  const key = computed(() => props.enabled ? `${props.profile.id}:${tick()}` : false);
  const balance = resource(key, () => api.getAccountBalance({ kind: "profile", profileId: props.profile.id }));
  const funding = () => props.profile.auth.kind === "oauth" ? props.profile.auth.funding : undefined;
  const scopeSlug = (value: AccountBalance) => props.profile.provider === "phala" ? value.scope.workspaceSlug : value.scope.organizationSlug;
  const openBilling = async (value: AccountBalance) => {
    const slug = scopeSlug(value);
    if (!slug || !value.canTopUp) return;
    try {
      await api.openTopUp(props.profile.provider, slug);
    } catch (error) {
      report(error);
    }
  };
  const weekly = (value: AccountBalance) => value.subscriptionInactive
    ? "Subscription inactive"
    : `${value.planName ? `${value.planName} · ` : ""}Weekly usage · ${value.usedPercent ?? 0}% used`;
  return (
    <If when={balance()}>
      {(value) => (
        <If when={value().subscriptionInactive || funding() === "subscription" || value().balanceUsd == null} else={
          <View tooltip={value().grantedUsd != null && Number(value().grantedUsd) > 0 ? `${formatMoney(Number(value().grantedUsd))} promo credits` : undefined}>
            <Action
              label={formatMoney(Number(value().balanceUsd))}
              disabled={!capabilities.accountPortalLinks || !value().canTopUp || !scopeSlug(value())}
              onPress={() => void openBilling(value())}
            />
          </View>
        }>
          <If when={value().subscriptionInactive || value().usedPercent != null}>
            <Text class="min-w-0 flex-1 text-xs text-neutral-600 dark:text-neutral-300">{weekly(value())}</Text>
          </If>
        </If>
      )}
    </If>
  );
}

/** The Local API endpoint and token, each copied with a press; the token stays masked until shown. */
function LocalApiPanel(props: { token?: string; visible: boolean; onToggle: () => void }): JSX.Element {
  const visible = () => props.visible;
  const { copy, isCopied } = useCopy((text, secret) => api.copyText(text, secret));
  const token = () => props.token;
  const masked = (value: string) => `${value.startsWith("sk-pap-") ? "sk-pap-" : ""}${"•".repeat(12)}`;
  return (
    <View class="gap-3">
      <CopyRow title="Endpoint" value={state().proxyUrl} shown={state().proxyUrl} copied={isCopied(state().proxyUrl)} onCopy={(value) => void copy(value)} />
      <CopyRow
        title="API token"
        value={token()}
        shown={token() ? (visible() ? token() : masked(token() ?? "")) : undefined}
        copied={isCopied(token())}
        onCopy={(value) => void copy(value, true)}
      >
        <IconButton label={visible() ? "Hide Local API token" : "Show Local API token"} icon={visible() ? icons.eyeOff : icons.eye} disabled={!token()} onPress={props.onToggle} />
      </CopyRow>
    </View>
  );
}

function CopyRow(props: { title: string; value?: string; shown?: string; copied: boolean; onCopy: (value: string) => void; children?: JSX.Element }): JSX.Element {
  return (
    <View class="min-h-14 flex-row items-center gap-2 rounded-2xl bg-neutral-100/70 px-3 py-2 dark:bg-white/5">
      <View
        role="button"
        accessibilityLabel={props.value ? `Copy ${props.title}` : `${props.title} unavailable`}
        accessibilityState={{ disabled: !props.value }}
        onPress={() => { if (props.value) props.onCopy(props.value); }}
        class="min-w-0 flex-1 gap-0.5"
      >
        <Text class="text-xs text-neutral-500 dark:text-neutral-400">{props.copied ? `${props.title} · Copied` : props.title}</Text>
        <Text class="font-mono text-sm text-neutral-900 dark:text-neutral-100">{props.shown ?? "Unavailable"}</Text>
      </View>
      {props.children}
    </View>
  );
}

/**
 * First-run steps in place of the empty session summary: what to do, in
 * order, beside the status card's Add Profile… button.
 */
function GettingStarted(): JSX.Element {
  const steps = [
    ["Add a profile", "Choose RedPill, Phala or a custom endpoint, then sign in or add an API key."],
    ["Start protection", "The app verifies the provider's hardware and opens a protected session."],
    ["Connect an agent", "Route your coding agents or tools through the Local API."],
  ];
  return (
    <Card stretch title="Get started">
      <View class="gap-2">
        <Each of={steps} key="index">
          {(step, index) => (
            <View class="flex-row gap-1.5">
              <Text class="w-5 text-xs font-semibold text-neutral-500 dark:text-neutral-400">{`${index() + 1}.`}</Text>
              <Text class="min-w-0 flex-1 text-xs text-neutral-500 dark:text-neutral-400">
                <Text class="font-medium text-neutral-900 dark:text-neutral-100">{`${step()[0]}. `}</Text>
                {step()[1]}
              </Text>
            </View>
          )}
        </Each>
      </View>
    </Card>
  );
}

function SessionSummary(props: { active: boolean }): JSX.Element {
  const summary = () => state().sessionUsage;
  return (
    <Card stretch title="Current session">
      <View role="group" accessibilityLabel="Usage in this session" class="flex-row items-stretch gap-3">
        <Stat label="Requests" value={props.active ? summary().requests.toLocaleString() : "—"} detail={props.active ? formatMediaUsage(summary()) || undefined : undefined} />
        <View class="w-px bg-neutral-200 dark:bg-neutral-800" />
        <Stat label="Tokens" value={props.active ? formatTokens(summary().inputTokens + summary().outputTokens) : "—"} />
        <View class="w-px bg-neutral-200 dark:bg-neutral-800" />
        <Stat label="Cost" value={props.active ? formatMoney(summary().costUsd) : "—"} />
      </View>
    </Card>
  );
}
