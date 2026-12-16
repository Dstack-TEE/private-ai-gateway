import { effect, signal, Text, untracked, View } from "nsh";
import { Switch } from "nsh/base";
import type { JSX } from "nsh";
import { Action, Muted } from "../ui";
import { errorMessage } from "../../renderer/lib/error-message";

/** A question the page asks before a destructive or disruptive change, answered inline. */
export interface Confirmation {
  title: string;
  message: string;
  confirmLabel: string;
  destructive?: boolean;
}

const asking = signal<(Confirmation & { answer(confirmed: boolean): void }) | null>(null);

/** Resolves whether the user confirmed; a new question declines the one still open. */
export function confirm(question: Confirmation): Promise<boolean> {
  asking()?.answer(false);
  return new Promise((resolve) => {
    asking.set({ ...question, answer: (confirmed) => { asking.set(null); resolve(confirmed); } });
  });
}

/** Shows the open question at the top of Settings. */
export function ConfirmHost(): JSX.Element {
  return <If when={asking() !== null}>
    <View class="mb-4 gap-2 rounded-xl border border-amber-300 bg-amber-50 p-4 dark:border-amber-500/40 dark:bg-amber-500/10" role="alert">
      <Text class="font-semibold text-slate-900 dark:text-slate-100">{asking()?.title ?? ""}</Text>
      <Text class="text-sm text-slate-700 dark:text-slate-300">{asking()?.message ?? ""}</Text>
      <View class="flex-row flex-wrap justify-end gap-2">
        <Action label="Cancel" onPress={() => asking()?.answer(false)} />
        <Action label={asking()?.confirmLabel ?? "Continue"} kind={asking()?.destructive ? "danger" : "primary"} onPress={() => asking()?.answer(true)} />
      </View>
    </View>
  </If>;
}

/** What a failure says to the user, after what could not be done. */
export function failure(summary: string, error: unknown): string {
  return `${summary} ${errorMessage(error)}`;
}

/**
 * Calls `apply` with the saved value whenever it changes, ignoring state
 * updates that leave it the same, so a form keeps what the user is typing.
 */
export function followSaved<Value>(saved: () => Value, apply: (value: Value) => void): void {
  let last = JSON.stringify(untracked(saved));
  effect(() => {
    const value = saved();
    const key = JSON.stringify(value);
    if (key === last) return;
    last = key;
    untracked(() => apply(value));
  });
}

/**
 * Runs one operation at a time for a control: `busy()` while it runs and
 * `error()` with its failure, written for the user.
 */
export function operation() {
  const busy = signal(false);
  const error = signal<string | undefined>(undefined);
  return {
    busy,
    error,
    clear: () => error.set(undefined),
    async run<T>(task: () => Promise<T>): Promise<T | undefined> {
      if (busy()) return undefined;
      busy.set(true);
      error.set(undefined);
      try {
        return await task();
      } catch (failure) {
        error.set(errorMessage(failure));
        return undefined;
      } finally {
        busy.set(false);
      }
    },
  };
}

export function SectionTitle(props: { title: string; detail?: string }): JSX.Element {
  return <View class="mb-2 mt-6 gap-0.5 first:mt-0">
    <Text class="text-xs font-semibold uppercase tracking-wide text-slate-500 dark:text-slate-400">{props.title}</Text>
    <If when={Boolean(props.detail)}><Muted text={props.detail ?? ""} /></If>
  </View>;
}

/** A group of rows with dividers, as the original Settings list. */
export function List(props: { children?: JSX.Element }): JSX.Element {
  return <View class="overflow-hidden rounded-xl border border-slate-200 bg-white dark:border-slate-700 dark:bg-slate-900">{props.children}</View>;
}

/** A title and description on the left, controls on the right; wraps on narrow windows. */
export function Row(props: { title: string; description?: string; children?: JSX.Element }): JSX.Element {
  return <View class="flex-row flex-wrap items-center justify-between gap-3 border-b border-slate-200 px-4 py-3 last:border-b-0 dark:border-slate-700">
    <View class="min-w-[12rem] flex-1 gap-0.5">
      <Text class="text-sm font-medium text-slate-900 dark:text-slate-100">{props.title}</Text>
      <If when={Boolean(props.description)}><Text class="select-text text-xs text-slate-500 dark:text-slate-400">{props.description ?? ""}</Text></If>
    </View>
    <View class="flex-row flex-wrap items-center justify-end gap-2">{props.children}</View>
  </View>;
}

/** An on/off switch row. */
export function Toggle(props: { title: string; description?: string; checked: boolean; disabled?: boolean; onToggle: () => void }): JSX.Element {
  return <Row title={props.title} description={props.description}>
    <Switch
      accessibilityLabel={props.title}
      checked={props.checked}
      disabled={props.disabled}
      onChange={() => props.onToggle()}
      trackClass="h-6 w-11 rounded-full bg-slate-300 checked:bg-indigo-600 dark:bg-slate-600 dark:checked:bg-indigo-500"
      thumbClass="size-5 rounded-full bg-white shadow"
    />
  </Row>;
}

/** A segmented choice between a few values. */
export function Choice<Value extends string>(props: {
  label: string;
  value: Value | undefined;
  options: ReadonlyArray<{ value: Value; label: string }>;
  disabled?: boolean;
  onChange: (value: Value) => void;
}): JSX.Element {
  return <View class="flex-row overflow-hidden rounded-lg border border-slate-300 dark:border-slate-600" role="radiogroup" accessibilityLabel={props.label}>
    <Each of={props.options} key={(option) => option.value}>
      {(option) => <View
        role="radio"
        focusable={!props.disabled}
        accessibilityState={{ selected: props.value === option().value, disabled: Boolean(props.disabled) }}
        onPress={() => { if (!props.disabled && props.value !== option().value) props.onChange(option().value); }}
        class={`px-3 py-1.5 ${props.value === option().value ? "bg-indigo-600" : "bg-transparent"} ${props.disabled ? "opacity-50" : ""}`}
      >
        <Text class={`text-sm ${props.value === option().value ? "font-semibold text-white" : "text-slate-700 dark:text-slate-200"}`}>{option().label}</Text>
      </View>}
    </Each>
  </View>;
}

/** A status line: an error, a warning or a note. */
export function Notice(props: { text: string | undefined; tone?: "danger" | "warning" | "success" | "neutral" }): JSX.Element {
  const tones = {
    danger: "border-red-300 bg-red-50 text-red-800 dark:border-red-500/40 dark:bg-red-500/10 dark:text-red-200",
    warning: "border-amber-300 bg-amber-50 text-amber-800 dark:border-amber-500/40 dark:bg-amber-500/10 dark:text-amber-200",
    success: "border-emerald-300 bg-emerald-50 text-emerald-800 dark:border-emerald-500/40 dark:bg-emerald-500/10 dark:text-emerald-200",
    neutral: "border-slate-200 bg-slate-50 text-slate-700 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-200",
  } as const;
  return <If when={Boolean(props.text)}>
    <View class={`my-2 rounded-lg border px-3 py-2 ${tones[props.tone ?? "danger"]}`} role={props.tone === "danger" || !props.tone ? "alert" : "status"}>
      <Text class="select-text whitespace-pre-wrap text-sm">{props.text ?? ""}</Text>
    </View>
  </If>;
}

/** A value shown in monospace, selectable, wrapping anywhere. */
export function Code(props: { text: string }): JSX.Element {
  return <Text class="select-text break-all rounded-md bg-slate-100 px-2 py-1 font-mono text-xs text-slate-800 dark:bg-slate-800 dark:text-slate-200">{props.text}</Text>;
}
