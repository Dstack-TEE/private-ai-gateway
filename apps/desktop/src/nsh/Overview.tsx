import { cleanup, computed, resource, signal, Text, View, type JSX } from "nsh";
import type { AccountBalance, AppState, ConfidentialProfile } from "../shared/contracts";
import { api, startBackend, startingBackend, capabilities, navigate, report, setPanel, state } from "./session";
import { Button, providerMark, Card, CardHeader, Divider, Empty, Icon, IconButton, icons, Muted, Stat, StateLabel, SURFACE, PressTarget } from "./ui";
import { clientKeyView } from "./client-key";
import { maskClientKey } from "../shared/lib/format";
import { useCopy } from "./pages/use-copy";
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
  const sessionShown = () => protectedNow() || state().sessionActive || state().reconnecting;
  const recent = () => sessionShown() ? state().activity.slice(0, 10) : [];
  const previewAgents = () => agentsView.agents().filter((agent) => agent.installed).slice(0, 4);
  const recentEmpty = () => backendDown()
    ? "Requests appear here once the background service is running."
    : state().protection.action.operation === "stop" || state().sessionActive ? "No requests in this session yet." : "Start protection to begin a new session.";
  return (
    <View class="@container/overview w-full max-w-[960px] self-center gap-4">
      <View class="flex-row gap-4 @max-[600px]/overview:flex-col">
        <View class="min-w-0 flex-1 @max-[600px]/overview:flex-none"><StatusCard /></View>
        <View class="min-w-0 flex-1 @max-[600px]/overview:flex-none">
          <If when={state().profiles.length === 0 && !backendDown()} else={<SessionSummary active={sessionShown()} />}>
            <GettingStarted />
          </If>
        </View>
      </View>
      <View class="flex-row items-stretch gap-4 @max-[600px]/overview:flex-col">
        <View class="min-w-0 flex-1 gap-4 @max-[600px]/overview:flex-none">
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
              action={<IconButton label="Local API settings" icon={icons.settings} onPress={() => setPanel("local-api")} />}
            />
            <LocalApiPanel visible={client.visible()} onToggle={client.toggle} token={client.key() || undefined} />
          </Card>
          <Card>
            <CardHeader title="Agents" description="Use private AI in your agents." action={<Button label="View All" onPress={() => navigate("agents")} />} />
            <View class="min-h-[252px] justify-center @max-[600px]/overview:min-h-0">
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
        <View class="min-w-0 flex-1 @max-[600px]/overview:flex-none">
          <Card stretch>
            <CardHeader title="Recent usage" description="Latest requests in this session." action={<Button label="View All" onPress={() => navigate("usage")} />} />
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
      class={`min-h-36 flex-1 ${SURFACE} ${protectedNow() ? "ring-primary shadow-primary/10" : ""}`}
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
              <View class="w-[140px] min-w-0">
                <Button
                  label={profile()?.name ?? "Add Profile…"}
                  accessibilityLabel={profile() ? `Profiles: ${profile()?.name ?? ""}` : "Add Profile…"}
                  mark={providerMark(profile()?.provider)}
                  icon={profile() ? undefined : icons.plus}
                  trailingIcon={profile() ? icons.chevronDown : undefined}
                  onPress={() => setPanel(profile() ? "profiles" : "profile-setup")}
                />
              </View>
              <If when={balanceProfile()}>
                {(shown) => <AccountBalanceValue profile={shown()} enabled={protectedNow()} />}
              </If>
              <IconButton size="sm" label="Privacy verification" icon={icons.info} onPress={() => setPanel("privacy")} />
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
  const timer = setInterval(() => { if (props.enabled && !balances.loading()) balances.refetch(); }, 60_000);
  cleanup(() => clearInterval(timer));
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
            <Button
              label={formatMoney(Number(value().balanceUsd))}
              disabled={!capabilities.accountPortalLinks || !value().canTopUp || !scopeSlug(value())}
              onPress={() => void openBilling(value())}
            />
          </View>
        }>
          <If when={value().subscriptionInactive || value().usedPercent != null}>
            <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{weekly(value())}</Text>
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
    <View class="gap-3">
      <CopyRow title="Endpoint" value={state().proxyUrl} shown={state().proxyUrl} copied={isCopied(state().proxyUrl)} onCopy={(value) => void copy(value)} />
      <CopyRow
        title="API token"
        value={token()}
        shown={token() ? (visible() ? token() : maskClientKey(token() ?? "")) : undefined}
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
    <View class="min-h-14 flex-row items-center gap-2 rounded-(--radius-group) bg-muted/70 px-3 py-2">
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
    <Card stretch title="Get started">
      <View class="gap-2">
        <Each of={steps} key="index">
          {(step, index) => (
            <View class="flex-row gap-1.5">
              <Text class="w-5 text-xs font-semibold text-muted-foreground">{`${index() + 1}.`}</Text>
              <Text class="min-w-0 flex-1 text-xs text-muted-foreground">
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
  return (
    <Card stretch title="Current session">
      <View role="group" accessibilityLabel="Usage in this session" class="flex-row items-stretch gap-3">
        <Stat label="Requests" value={props.active ? summary().requests.toLocaleString() : "—"} detail={props.active ? formatMediaUsage(summary()) || undefined : undefined} />
        <View class="w-px bg-border" />
        <Stat label="Tokens" value={props.active ? formatTokens(summary().inputTokens + summary().outputTokens) : "—"} />
        <View class="w-px bg-border" />
        <Stat label="Cost" value={props.active ? formatMoney(summary().costUsd) : "—"} />
      </View>
    </Card>
  );
}
