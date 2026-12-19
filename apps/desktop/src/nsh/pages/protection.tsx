import { cleanup, signal, Text, token, View } from "nsh";
import { protectionPending, report, state, toggleProtection } from "../session";
import { Button, Icon, icons, Muted, Switch, TONE_TEXT } from "../ui";
import { elapsed } from "./format";

function toggle() {
  void toggleProtection().catch(report);
}

export function SessionTime(props: { since: number; prominent?: boolean }) {
  const now = signal(Date.now());
  const timer = setInterval(() => now.set(Date.now()), 1_000);
  cleanup(() => clearInterval(timer));
  const time = () => elapsed(Math.max(0, Math.floor(now() / 1_000) - props.since));
  return (
    <Text
      class={props.prominent ? "text-2xl font-semibold text-foreground @max-[340px]/session:text-base @max-[256px]/session:text-sm" : "text-xs text-muted-foreground"}
      style={{ fontVariant: ["tabular-nums"] }}
      accessibilityLabel={`Session elapsed ${time()}`}
    >{time()}</Text>
  );
}

export function ProtectionStatus(props: { card?: boolean }) {
  const protection = () => state().protection;
  const active = () => protection().phase === "protected";
  const verifying = () => protection().phase === "verifying" || protection().phase === "verifyingConfiguration";
  const statusIcon = () => active() ? icons.shieldCheck
    : protection().phase === "reconnecting" ? icons.refreshCw
    : verifying() || protection().phase === "starting" ? icons.loaderCircle
    : icons.shieldX;
  const toneColor = () => ({ success: token("success"), warning: token("warning"), danger: token("destructive"), neutral: undefined })[protection().tone];
  const setup = () => protection().action.operation === "setUpProfile" && protection().action.enabled;
  return (
    <View class={props.card ? "flex-row items-center justify-between gap-3" : "max-w-full flex-row items-center gap-2"}>
      <View class={props.card ? "min-w-0 flex-1 gap-3" : "min-w-0 shrink items-end"}>
        <View class={props.card ? "min-h-8 flex-row items-center gap-2" : "flex-row items-center gap-1.5"}>
          <Icon source={statusIcon()} size={props.card ? 18 : 14} muted={protection().tone === "neutral"} color={toneColor()} />
          <If when={props.card} else={
            <Text accessibilityLiveRegion="polite" class={`min-w-0 shrink text-xs font-semibold ${TONE_TEXT[protection().tone]}`}>{protection().title}</Text>
          }>
            <Text class="text-base font-semibold text-foreground">Status</Text>
          </If>
        </View>
        <If when={props.card}>
          <Text accessibilityLiveRegion="polite" class={`text-2xl font-semibold ${TONE_TEXT[protection().tone]}`}>{protection().title}</Text>
        </If>
        <If when={props.card && protection().phase === "verificationFailed" && state().reconnecting}><Muted text="Retrying…" /></If>
        <If when={props.card && verifying() && state().progress}><Muted text={`${state().progress ?? ""}…`} /></If>
        <If when={!props.card && active() ? state().protectedSince : undefined}>
          {(since) => <SessionTime since={since()} />}
        </If>
      </View>
      <If when={!props.card && setup()}>
        <Button label={protection().action.label} disabled={protectionPending()} onPress={toggle} />
      </If>
      <If when={!setup() && (!props.card || state().backendConnected !== false)}>
        <View class="min-h-8 justify-center" classList={{ "self-start": !!props.card }}>
          <Switch label="Protection" checked={protection().action.operation === "stop"}
            disabled={!protection().action.enabled || protectionPending()} busy={protectionPending()} onToggle={toggle} />
        </View>
      </If>
    </View>
  );
}
