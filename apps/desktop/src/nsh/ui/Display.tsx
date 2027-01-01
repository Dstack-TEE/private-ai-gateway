import { Text, token, View, type JSX } from "nsh";
import type { Tone } from "../../shared/contracts";

export const TONE_TEXT: Record<Tone, string> = {
  success: "text-success",
  warning: "text-warning",
  danger: "text-destructive",
  neutral: "text-muted-foreground",
};

export function toneColor(tone: Tone) {
  return token(tone === "danger" ? "destructive" : tone === "neutral" ? "muted-foreground" : tone);
}

const TONE_DOT: Record<Tone, string> = {
  success: "bg-primary",
  warning: "bg-warning",
  danger: "bg-destructive",
  neutral: "bg-muted-foreground",
};

/** A dot and a short state, such as "Connected" or "Protected". */
export function StateLabel(props: { tone: Tone; text: string }): JSX.Element {
  return (
    <View class="min-h-5 max-w-full flex-row items-center gap-1 self-start rounded-3xl border border-border px-2" role="status" accessibilityLabel={props.text}>
      <View class={`size-1.5 rounded-full ${TONE_DOT[props.tone]}`} />
      <Text class="shrink text-xs font-medium text-muted-foreground">{props.text}</Text>
    </View>
  );
}

/** The original outline `Badge` beside a name: "TEE", "Uncensored". */
export function Badge(props: { text: string; tone?: Tone }): JSX.Element {
  return (
    <View class="h-5 flex-row items-center rounded-3xl border border-border px-2">
      <Text class={`text-xs font-medium ${props.tone ? TONE_TEXT[props.tone] : "text-foreground"}`}>{props.text}</Text>
    </View>
  );
}

/** A label over a large figure, with an optional detail under it. */
export function Stat(props: { label: string; value: string; detail?: string }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 gap-1">
      <Text class="text-xs text-muted-foreground">{props.label}</Text>
      <Text class="truncate text-xl font-semibold text-foreground" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
      <If when={props.detail}>
        <Text class="text-xs text-muted-foreground">{props.detail}</Text>
      </If>
    </View>
  );
}

/** The centered note a list shows when it has nothing, with an optional way out. */
export function Empty(props: { text: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="items-center justify-center gap-3 px-4 py-6">
      <Text class="text-center text-sm text-muted-foreground">{props.text}</Text>
      {props.children}
    </View>
  );
}

/** A hairline between rows. */
export function Divider(): JSX.Element {
  return <View class="h-px bg-border" />;
}

/** A term and its value in a details list; narrow windows stack them. */
export function Detail(props: { term: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row gap-4 max-sm:flex-col max-sm:gap-1">
      <Text class="w-28 text-sm text-muted-foreground max-sm:w-auto">{props.term}</Text>
      <View class="min-w-0 flex-1">{props.children}</View>
    </View>
  );
}

/** A value in a details list: plain or code. */
export function Value(props: { text: string; mono?: boolean }): JSX.Element {
  return (
    <Text class={`select-text text-foreground ${props.mono ? "font-mono text-xs" : "text-sm"}`}>{props.text}</Text>
  );
}

export function Label(props: { text: string }) {
  return <Text class="text-sm font-medium text-foreground">{props.text}</Text>;
}

export function Muted(props: { text: string }) {
  return <Text class="text-sm text-muted-foreground">{props.text}</Text>;
}
