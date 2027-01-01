import { computed, resource, Scroll, signal, Text, View, type JSX } from "nsh";
import type { AccountBalance, AppState, ConfidentialProfile } from "../shared/contracts";
import { api, startBackend, startingBackend, capabilities, navigate, report, setPanel, state } from "./session";
import { Button, providerMark, CardHeader, Divider, Empty, Icon, IconButton, icons, Muted, StateLabel, SURFACE, PressTarget } from "./ui";
import { clientKeyView } from "./client-key";
import { maskClientKey } from "../shared/lib/format";
import { useCopy } from "./pages/use-copy";
import { confirmedBilling, followBalance, weeklyUsage } from "./pages/account-balance";
import { agentsView } from "./pages/agents";
import { AccessNotice, AgentRow } from "./pages/agent-row";
import { LocalApiExamples } from "./pages/local-api-examples";
import { ProtectionStatus, SessionTime } from "./pages/protection";
import { formatMediaUsage, formatMoney, formatTokens } from "./pages/format";
import { receiptSheet, UsageList } from "./pages/receipt";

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

// Reserve the space for a wrapping balance and media totals before they arrive.
const SUMMARY_CARD = `${SURFACE} min-h-[200px]`;

/** Protection, the current session, the Local API, agents and the latest requests at a glance. */
export function Overview(): JSX.Element {
  const receipt = receiptSheet();
  const client = clientKeyView();
  const examplesOpen = signal(false);
  const protectedNow = () => state().protection.phase === "protected";
  const backendDown = () => state().backendConnected === false;
  const available = () => protectedNow() && Boolean(state().proxyUrl);
  const sessionShown = () => protectedNow() || state().sessionActive || state().reconnecting;
  const recent = () => sessionShown() ? state().activity.slice(0, 10) : [];
  const previewAgents = () => agentsView.agents().filter((agent) => agent.installed).slice(0, 3);
  const recentEmpty = () => backendDown()
    ? "Requests appear here once the background service is running."
    : state().protection.action.operation === "stop" || state().sessionActive ? "No requests in this session yet." : "Start protection to begin a new session.";
  return (
    <View class="@container/overview gap-4">
      <View class="grid grid-cols-2 gap-4 @max-[600px]/overview:grid-cols-1">
        <StatusCard />
        <If when={state().profiles.length === 0 && !backendDown()} else={<SessionSummary active={sessionShown()} />}>
          <GettingStarted />
        </If>
        <View class={`@container/local ${SURFACE}`}>
          <CardHeader
            title="Local API"
            adornment={
              <View class="min-w-24">
                <StateLabel tone={available() ? "success" : "neutral"} text={available() ? "Available" : "Unavailable"} />
              </View>
            }
            action={<IconButton ghost size="sm" label="Local API settings" icon={icons.settings} onPress={() => setPanel("local-api")} />}
          />
          <LocalApiPanel visible={client.visible()} onToggle={client.toggle} token={client.key() || undefined} onExamples={() => examplesOpen.set(true)} />
        </View>
        <View class={`@container/agents ${SURFACE}`}>
          <CardHeader title="Agents" action={
            <Button label="View all" accessibilityLabel="View all agents" variant="ghost" trailingIcon={icons.chevronRight} onPress={() => navigate("agents")} />
          } />
          <View class="min-h-40 grow @max-[340px]/agents:min-h-52">
            <If when={agentsView.access() === "authorized"} else={<AccessNotice />}>
              <If when={previewAgents().length > 0} else={
                <View class="grow justify-center">
                  <Empty text={agentsView.problem() ? "Agent detection unavailable" : agentsView.detecting() ? "Detecting agents…" : "No agents detected"} />
                </View>
              }>
                <Each of={previewAgents()} key={(agent) => agent.id}>
                  {(agent, index) => (
                    <View class="grow max-h-20">
                      <If when={index() > 0}><Divider /></If>
                      <AgentRow compact agent={agent()} detectionLabel={agentsView.detectionLabel()} disabled={agentsView.locked() || Boolean(agentsView.detectionLabel())} />
                    </View>
                  )}
                </Each>
              </If>
            </If>
          </View>
        </View>
      </View>
      <View class={`@container/history ${SURFACE} gap-1.5`}>
        <CardHeader title="Recent usage" action={
          <Button label="View all" accessibilityLabel="View all usage" variant="ghost" trailingIcon={icons.chevronRight} onPress={() => navigate("usage")} />
        } />
        {/* Keep the card steady as records arrive. Compact rows need more lines. */}
        <Scroll class="h-[212px] @max-[720px]/history:h-[252px] @max-[480px]/history:h-[284px]" contentClass="grow">
          <If when={recent().length > 0} else={
            <View class="grow justify-center"><Empty text={recentEmpty()} /></View>
          }>
            <UsageList items={recent()} onOpen={receipt.open} />
          </If>
        </Scroll>
      </View>
      {receipt.view()}
      <If when={examplesOpen()}>
        <LocalApiExamples token={client.key() || undefined} visible={client.visible()} onClose={() => examplesOpen.set(false)} />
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
  const relaunch = () => {
    const restart = api.relaunch;
    if (restart) void restart().catch(report);
  };
  return (
    <View
      role="region"
      accessibilityLabel="Protection status"
      class={SUMMARY_CARD}
    >
      <ProtectionStatus card />
      <If when={failedCheck()}>
        {(check) => (
          <View class="gap-0.5">
            <Text class="text-xs font-medium text-foreground">{`Check did not pass: ${CHECK_SUBJECTS[check().id] ?? check().title}`}</Text>
            <Text class="select-text text-xs text-muted-foreground">{check().detail}</Text>
          </View>
        )}
      </If>
      <If when={warning()}>
        <Text class="text-xs text-warning">{`Warning: ${warning() ?? ""}`}</Text>
      </If>
      {/* The problem is the title; the cause and the way out follow it. */}
      <If when={backendDown() && state().error}>
        <If when={appUpdated()} else={
          <View class="gap-0.5">
            <Text class="select-text text-xs text-muted-foreground">{`Details: ${state().error ?? ""}`}</Text>
            <Muted text="Start the background service to continue. If it keeps stopping, export diagnostics from Settings and report the problem." />
          </View>
        }>
          <View class="gap-0.5">
            <Text class="text-xs font-medium text-foreground">The app was updated.</Text>
            <Muted text="Restart the app to use the new version. The background service keeps running." />
          </View>
        </If>
      </If>
      <View class="mt-auto flex-row flex-wrap items-center justify-between gap-2">
        <If when={appUpdated() && api.relaunch} else={
          <If when={backendDown()} else={
            <>
              <View class="max-w-full flex-row items-center gap-2">
                <View class="shrink">
                  <Button
                    variant={profile() ? "outline" : "primary"}
                    label={profile()?.name ?? "Add Profile…"}
                    accessibilityLabel={profile() ? `Profiles: ${profile()?.name ?? ""}` : "Add Profile…"}
                    mark={providerMark(profile()?.provider)}
                    icon={profile() ? undefined : icons.plus}
                    trailingIcon={profile() ? icons.chevronDown : undefined}
                    onPress={() => setPanel(profile() ? "profiles" : "profile-setup")}
                  />
                </View>
                <IconButton ghost size="sm" label="Privacy verification" icon={icons.info} onPress={() => setPanel("privacy")} />
              </View>
              <If when={balanceProfile()}>
                {(shown) => <AccountBalanceValue profile={shown()} enabled={protectedNow()} />}
              </If>
            </>
          }>
            <If when={protection().phase !== "starting"}>
              <Button icon={icons.refreshCw} label={startingBackend() ? "Starting…" : "Start Background Service"} loading={startingBackend()} onPress={() => void startBackend()} />
            </If>
          </If>
        }>
          <Button icon={icons.rotateCw} label="Restart App" onPress={relaunch} />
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
  const identity = computed(() => {
    const profile = props.profile;
    return props.enabled ? JSON.stringify([profile.id, profile.credentialRef, profile.remoteUrl, profile.auth]) : false;
  });
  const balances = resource(identity, async (key) => ({
    key, value: await api.getAccountBalance({ kind: "profile", profileId: props.profile.id }),
  }));
  const balance = () => balances()?.key === identity() ? balances()?.value : undefined;
  followBalance(() => props.enabled, balances);
  // What the account reports now wins over the billing method saved with the profile.
  const confirmed = confirmedBilling(identity, balance);
  const funding = () => confirmed()?.funding ?? (props.profile.auth.kind === "oauth" ? props.profile.auth.funding : undefined);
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
  return (
    <If when={balance()}>
      {(value) => (
        <If when={value().subscriptionInactive || funding() === "subscription" || value().balanceUsd == null} else={
          <View tooltip={value().grantedUsd != null && Number(value().grantedUsd) > 0 ? `${formatMoney(Number(value().grantedUsd))} promo credits` : undefined}>
            <If when={capabilities.accountPortalLinks && value().canTopUp && scopeSlug(value())} else={
              <Text class="text-sm text-muted-foreground">{`Balance ${formatMoney(Number(value().balanceUsd))}`}</Text>
            }>
              <Button label={formatMoney(Number(value().balanceUsd))} onPress={() => void openBilling(value())} />
            </If>
          </View>
        }>
          <If when={props.profile.provider === "phala" || value().subscriptionInactive || value().usedPercent != null ? weeklyUsage(value(), props.profile.provider) : undefined}>
            {(usage) => <Text class="min-w-32 flex-1 text-xs text-muted-foreground">{usage()}</Text>}
          </If>
        </If>
      )}
    </If>
  );
}

const LOCAL_ROW = "-mx-2 my-1 min-h-11 flex-row items-center rounded-lg px-2 hover:bg-accent/60 active:bg-accent";
const LOCAL_FIELDS = "min-w-0 flex-1 flex-row items-center gap-2 @max-[340px]/local:flex-col @max-[340px]/local:items-stretch @max-[340px]/local:gap-1";
const LOCAL_LABEL = "w-20 text-sm text-muted-foreground @max-[340px]/local:text-xs";

/** Keep the labels and trailing copy actions aligned with the examples link. */
function LocalApiPanel(props: { token?: string; visible: boolean; onToggle: () => void; onExamples: () => void }): JSX.Element {
  const { copy, isCopied } = useCopy();
  return (
    <View class="grow min-h-40 @max-[340px]/local:min-h-52">
      <CopyRow title="Endpoint" value={state().proxyUrl} copied={isCopied(state().proxyUrl)} onCopy={(value) => void copy(value)} />
      <Divider />
      <CopyRow
        title="API token"
        value={props.token}
        masked={!props.visible}
        copied={isCopied(props.token)}
        onCopy={(value) => void copy(value, true)}
      >
        <IconButton ghost size="sm" label={props.visible ? "Hide Local API token" : "Show Local API token"} icon={props.visible ? icons.eyeOff : icons.eye} disabled={!props.token} onPress={props.onToggle} />
      </CopyRow>
      <Divider />
      <View class="min-h-12 flex-1">
        <PressTarget class={`grow ${LOCAL_ROW}`} accessibilityLabel="Local API examples" onPress={props.onExamples}>
          <View class={LOCAL_FIELDS}>
            <Text class={LOCAL_LABEL}>Examples</Text>
            <Text class="min-w-0 shrink text-sm text-foreground">JavaScript · Python · cURL</Text>
          </View>
          <View class="size-8 items-center justify-center"><Icon source={icons.chevronRight} size={16} muted /></View>
        </PressTarget>
      </View>
    </View>
  );
}

function CopyRow(props: { title: string; value?: string; masked?: boolean; copied: boolean; onCopy: (value: string) => void; children?: JSX.Element }): JSX.Element {
  const shown = () => props.masked && props.value ? maskClientKey(props.value) : props.value;
  return (
    <View class="min-h-12 flex-1 justify-center" classList={{ "@max-[256px]/local:min-h-[88px]": props.masked !== undefined }}>
      <PressTarget
        accessibilityLabel={props.value ? `Copy ${props.title}` : `${props.title} unavailable`}
        disabled={!props.value}
        onPress={() => { if (props.value) props.onCopy(props.value); }}
        class={`grow ${LOCAL_ROW}`}
      >
        <View class={LOCAL_FIELDS} classList={{ "pr-9": props.masked !== undefined }}>
          <If when={props.copied} else={<Text class={LOCAL_LABEL}>{props.title}</Text>}>
            <Text role="status" class="w-20 text-sm text-success @max-[340px]/local:text-xs">Copied</Text>
          </If>
          <Text class={`min-w-0 shrink font-mono text-foreground ${props.masked === false ? "text-xs leading-[14px]" : "text-sm"}`}>{shown() ?? "Unavailable"}</Text>
        </View>
        <View class="size-8 items-center justify-center">
          <If when={props.value}>
            <Icon source={props.copied ? icons.check : icons.copy} size={16} muted />
          </If>
        </View>
      </PressTarget>
      {/* The eye has its own focus target in the space reserved before Copy. */}
      <If when={props.masked !== undefined}>
        <View class="absolute right-9">{props.children}</View>
      </If>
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
    <View class={`${SUMMARY_CARD} gap-2`}>
      <CardHeader title="Get started" />
      <View class="gap-2">
        <Each of={steps} key="index">
          {(step, index) => (
            <View class="flex-row gap-1.5">
              <Text class="w-5 text-sm font-semibold text-muted-foreground">{`${index() + 1}.`}</Text>
              <Text class="min-w-0 flex-1 text-sm text-muted-foreground">
                <Text class="font-medium text-foreground">{`${step()[0]}. `}</Text>
                {step()[1]}
              </Text>
            </View>
          )}
        </Each>
      </View>
    </View>
  );
}

function SessionSummary(props: { active: boolean }): JSX.Element {
  const summary = () => state().sessionUsage;
  const media = () => props.active ? formatMediaUsage(summary()) : "";
  return (
    <View class={`@container/session ${SUMMARY_CARD}`}>
      <View class="gap-3 @max-[340px]/session:flex-row @max-[340px]/session:items-center @max-[340px]/session:justify-between">
        <View class="min-h-8 shrink flex-row items-center gap-2">
          <View class="@max-[256px]/session:hidden"><Icon source={icons.chartNoAxesColumn} size={18} muted /></View>
          <Text class="shrink text-base font-semibold text-foreground">Current session</Text>
        </View>
        <If when={state().protection.phase === "protected" ? state().protectedSince : undefined}>
          {(since) => <SessionTime since={since()} prominent />}
        </If>
      </View>
      <View role="group" accessibilityLabel="Usage in this session" class="mt-auto gap-2">
        <If when={media()}>{(text) => <Text class="text-xs text-muted-foreground">{text()}</Text>}</If>
        <View class="grid grid-cols-[1fr_1px_1fr_1px_1.65fr] gap-2 @max-[340px]/session:grid-cols-1 @max-[340px]/session:gap-1">
          <SessionFigure label="Requests" value={props.active ? summary().requests.toLocaleString() : "—"} />
          <View class="w-px bg-border @max-[340px]/session:hidden" />
          <SessionFigure label="Tokens" value={props.active ? formatTokens(summary().inputTokens + summary().outputTokens) : "—"} />
          <View class="w-px bg-border @max-[340px]/session:hidden" />
          <SessionFigure label="Cost" value={props.active ? formatMoney(summary().costUsd) : "—"} />
        </View>
      </View>
    </View>
  );
}

function SessionFigure(props: { label: string; value: string }) {
  return (
    <View class="min-w-0 justify-end gap-1 @max-[340px]/session:flex-row @max-[340px]/session:items-center @max-[340px]/session:justify-between">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text class="shrink text-2xl font-semibold text-foreground @max-[388px]/session:text-xl @max-[340px]/session:text-base" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
    </View>
  );
}
