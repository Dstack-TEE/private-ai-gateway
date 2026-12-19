import { computed, resource, signal, Text, View, type JSX } from "nsh";
import type { AccountBalance, AppState, ConfidentialProfile } from "../shared/contracts";
import { api, startBackend, startingBackend, capabilities, navigate, report, setPanel, state } from "./session";
import { Button, providerMark, Card, CardHeader, Divider, Empty, Icon, IconButton, icons, Muted, StateLabel, SURFACE, PressTarget } from "./ui";
import { clientKeyView } from "./client-key";
import { maskClientKey } from "../shared/lib/format";
import { useCopy } from "./pages/use-copy";
import { followBalance, weeklyUsage } from "./pages/account-balance";
import { agentsView } from "./pages/agents";
import { AccessNotice, AgentRow } from "./pages/agent-row";
import { LocalApiExamples } from "./pages/local-api-examples";
import { ProtectionStatus } from "./pages/protection";
import { formatMediaUsage, formatMoney, formatTokens } from "./pages/format";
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
  const receipt = receiptSheet();
  const client = clientKeyView();
  const examplesOpen = signal(false);
  const protectedNow = () => state().protection.phase === "protected";
  const backendDown = () => state().backendConnected === false;
  const available = () => protectedNow() && Boolean(state().proxyUrl);
  const sessionShown = () => protectedNow() || state().sessionActive || state().reconnecting;
  const recent = () => sessionShown() ? state().activity.slice(0, 10) : [];
  const previewAgents = () => agentsView.agents().filter((agent) => agent.installed).slice(0, 4);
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
        <Card>
          <CardHeader
            title="Local API"
            adornment={<StateLabel tone={available() ? "success" : "neutral"} text={available() ? "Available" : "Unavailable"} />}
            action={
              <View class="flex-row gap-1">
                <IconButton ghost size="sm" label="Local API examples" icon={icons.circleHelp} onPress={() => examplesOpen.set(true)} />
                <IconButton ghost size="sm" label="Local API settings" icon={icons.settings} onPress={() => setPanel("local-api")} />
              </View>
            }
          />
          <LocalApiPanel visible={client.visible()} onToggle={client.toggle} token={client.key() || undefined} />
        </Card>
        <Card>
          <CardHeader title="Agents" action={
            <Button label="View all" accessibilityLabel="View all agents" variant="ghost" trailingIcon={icons.chevronRight} onPress={() => navigate("agents")} />
          } />
          <If when={agentsView.access() === "authorized"} else={<AccessNotice />}>
            <If when={previewAgents().length > 0} else={
              <View class="grow justify-center">
                <Empty text={agentsView.problem() ? "Agent detection unavailable" : agentsView.detecting() ? "Detecting agents…" : "No agents detected"} />
              </View>
            }>
              <View class="@container/agents">
                <Each of={previewAgents()} key={(agent) => agent.id}>
                  {(agent, index) => (
                    <View>
                      <If when={index() > 0}><Divider /></If>
                      <AgentRow compact agent={agent()} detectionLabel={agentsView.detectionLabel()} disabled={agentsView.locked() || Boolean(agentsView.detectionLabel())} />
                    </View>
                  )}
                </Each>
              </View>
            </If>
          </If>
        </Card>
      </View>
      <Card>
        <CardHeader title="Recent usage" action={
          <Button label="View all" accessibilityLabel="View all usage" variant="ghost" trailingIcon={icons.chevronRight} onPress={() => navigate("usage")} />
        } />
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
      class={`min-h-32 ${SURFACE}`}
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
      <View class="mt-auto flex-row flex-wrap items-center gap-2">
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
          <If when={value().subscriptionInactive || value().usedPercent != null}>
            <Text class="min-w-32 flex-1 text-xs text-muted-foreground">{weeklyUsage(value()) ?? ""}</Text>
          </If>
        </If>
      )}
    </If>
  );
}

/** The Local API endpoint and token, each copied with a press; the token stays masked until shown. */
function LocalApiPanel(props: { token?: string; visible: boolean; onToggle: () => void }): JSX.Element {
  const visible = () => props.visible;
  const { copy, isCopied } = useCopy();
  const token = () => props.token;
  return (
    <View class="grow gap-3">
      <CopyRow title="Endpoint" value={state().proxyUrl} shown={state().proxyUrl} copied={isCopied(state().proxyUrl)} onCopy={(value) => void copy(value)} />
      <CopyRow
        title="API token"
        value={token()}
        shown={token() ? (visible() ? token() : maskClientKey(token() ?? "")) : undefined}
        copied={isCopied(token())}
        onCopy={(value) => void copy(value, true)}
      >
        <IconButton ghost size="sm" label={visible() ? "Hide Local API token" : "Show Local API token"} icon={visible() ? icons.eyeOff : icons.eye} disabled={!token()} onPress={props.onToggle} />
      </CopyRow>
    </View>
  );
}

function CopyRow(props: { title: string; value?: string; shown?: string; copied: boolean; onCopy: (value: string) => void; children?: JSX.Element }): JSX.Element {
  return (
    <View class="min-h-14 grow flex-row items-center gap-2 rounded-xl bg-muted/70 px-3 py-2">
      <PressTarget
        accessibilityLabel={props.value ? `Copy ${props.title}` : `${props.title} unavailable`}
        disabled={!props.value}
        onPress={() => { if (props.value) props.onCopy(props.value); }}
        class="min-w-0 flex-1 gap-0.5 rounded-lg"
      >
        <View class="flex-row items-center gap-1.5">
          <Text class="text-xs text-muted-foreground">{props.title}</Text>
          <If when={props.value}>
            <Icon source={props.copied ? icons.check : icons.copy} size={12} muted />
            <If when={props.copied}><Text role="status" class="text-xs text-muted-foreground">Copied</Text></If>
          </If>
        </View>
        <Text class="font-mono text-sm text-foreground">{props.shown ?? "Unavailable"}</Text>
      </PressTarget>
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
    <Card title="Get started">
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
    </Card>
  );
}

function SessionSummary(props: { active: boolean }): JSX.Element {
  const summary = () => state().sessionUsage;
  const media = () => props.active ? formatMediaUsage(summary()) : "";
  return (
    <Card title="Current session">
      <View role="group" accessibilityLabel="Usage in this session" class="@container/session gap-2">
        <View class="flex-row gap-3 @max-[312px]/session:flex-col @max-[312px]/session:gap-2">
          <SessionFigure label="Requests" value={props.active ? summary().requests.toLocaleString() : "—"} />
          <View class="w-px bg-border @max-[312px]/session:hidden" />
          <SessionFigure label="Tokens" value={props.active ? formatTokens(summary().inputTokens + summary().outputTokens) : "—"} />
          <View class="w-px bg-border @max-[312px]/session:hidden" />
          <SessionFigure label="Cost" value={props.active ? formatMoney(summary().costUsd) : "—"} />
        </View>
        <If when={media()}>{(text) => <Text class="text-xs text-muted-foreground">{text()}</Text>}</If>
      </View>
    </Card>
  );
}

function SessionFigure(props: { label: string; value: string }) {
  return (
    <View class="min-w-0 flex-auto gap-1 @max-[312px]/session:flex-none @max-[312px]/session:flex-row @max-[312px]/session:items-center @max-[312px]/session:justify-between">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text class="shrink text-xl font-semibold text-foreground @max-[312px]/session:text-base" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
    </View>
  );
}
