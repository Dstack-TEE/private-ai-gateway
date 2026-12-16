import { cleanup, signal, Text, View } from "nsh";
import { api, navigate, refresh, report, state } from "../session";
import { Action, Muted } from "../ui";
import { elapsed } from "./format";
import { icons } from "./icons";
import { Icon, Toggle, TONE_TEXT } from "./kit";

export const protectionPending = signal(false);

export async function toggleProtection() {
  const { action } = state().protection;
  if (!action.enabled || protectionPending()) return;
  if (action.operation === "setUpProfile") {
    navigate("settings", "profile-setup");
    return;
  }
  protectionPending.set(true);
  try {
    if (action.operation === "stop") await api.stop();
    else await api.start(state().config);
    await refresh();
  } catch (error) {
    report(error);
  } finally {
    protectionPending.set(false);
  }
}

function SessionTime(props: { since: number }) {
  const now = signal(Date.now());
  const timer = setInterval(() => now.set(Date.now()), 1_000);
  cleanup(() => clearInterval(timer));
  const time = () => elapsed(Math.max(0, Math.floor(now() / 1_000) - props.since));
  return <Text class="font-mono text-xs text-neutral-500 dark:text-neutral-400" accessibilityLabel={`Session elapsed ${time()}`}>{time()}</Text>;
}

export function ProtectionStatus(props: { card?: boolean }) {
  const protection = () => state().protection;
  const active = () => protection().phase === "protected";
  const verifying = () => protection().phase === "verifying" || protection().phase === "verifyingConfiguration";
  const statusIcon = () => active() ? icons.shieldCheck
    : protection().phase === "reconnecting" ? icons.refreshCw
    : verifying() ? icons.loaderCircle
    : icons.shieldX;
  const toneColor = () => ({ success: "#4d7c0f", warning: "#92400e", danger: "#b91c1c", neutral: undefined })[protection().tone];
  const setup = () => protection().action.operation === "setUpProfile" && protection().action.enabled;
  return (
    <View class={props.card ? "flex-row items-start justify-between gap-3" : "min-w-0 flex-row items-center gap-2"}>
      <View class={props.card ? "min-w-0 flex-1 gap-1" : "min-w-0 items-end"}>
        <View class="flex-row items-center gap-1.5">
          <Icon source={statusIcon()} size={props.card ? 24 : 14} muted={protection().tone === "neutral"} color={toneColor()} />
          <Text accessibilityLiveRegion="polite" class={`min-w-0 font-semibold ${props.card ? "flex-1 text-2xl" : "text-xs"} ${TONE_TEXT[protection().tone]}`}>{protection().title}</Text>
        </View>
        <If when={props.card && protection().phase === "verificationFailed" && state().reconnecting}><Muted text="Retrying…" /></If>
        <If when={props.card && verifying() && state().progress}><Muted text={`${state().progress ?? ""}…`} /></If>
        <If when={active() ? state().protectedSince : undefined}>
          {(since) => <SessionTime since={since()} />}
        </If>
      </View>
      <If when={!props.card && setup()}>
        <Action label={protection().action.label} disabled={protectionPending()} onPress={toggleProtection} />
      </If>
      <If when={!setup() && (!props.card || state().backendConnected !== false)}>
        <View class="min-h-8 justify-center">
          <Toggle label="Protection" checked={protection().action.operation === "stop"}
            disabled={!protection().action.enabled || protectionPending()} busy={protectionPending()} onToggle={toggleProtection} />
        </View>
      </If>
    </View>
  );
}
