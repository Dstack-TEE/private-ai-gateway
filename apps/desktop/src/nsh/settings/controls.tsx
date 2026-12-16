import { effect, signal, Text, untracked, View } from "nsh";
import { Switch } from "nsh/base";
import type { JSX } from "nsh";
import { Icon, icons, type IconSource } from "./icons";
import { Action } from "../ui";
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
      <Text class="font-semibold text-neutral-900 dark:text-neutral-100">{asking()?.title ?? ""}</Text>
      <Text class="text-sm text-neutral-700 dark:text-neutral-300">{asking()?.message ?? ""}</Text>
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
  return <View class="mx-0.5 mb-2 mt-5 min-h-5 flex-row items-center gap-2 first:mt-0">
    <Text class="text-sm font-semibold text-neutral-950 dark:text-neutral-50" role="header">{props.title}</Text>
    <If when={Boolean(props.detail)}><Text class="ml-auto text-xs text-neutral-500 dark:text-neutral-400">{props.detail ?? ""}</Text></If>
  </View>;
}

/** A card of rows divided by separators, as the original `SettingsList`. */
export function List(props: { children?: JSX.Element }): JSX.Element {
  return <View class="w-full overflow-hidden rounded-2xl border border-neutral-200 bg-white dark:border-neutral-800 dark:bg-neutral-900">{props.children}</View>;
}

/** A row of a `List`: title and description, controls at the end (`SettingsItem`). */
export function Row(props: { title: string; description?: string; children?: JSX.Element }): JSX.Element {
  return <View class="min-h-13 flex-row flex-wrap items-center gap-3.5 border-b border-neutral-200 px-4 py-2.5 last:border-b-0 dark:border-neutral-800">
    <View class="min-w-[10rem] flex-1 gap-1">
      <Text class="text-sm font-medium text-neutral-950 dark:text-neutral-50">{props.title}</Text>
      <If when={Boolean(props.description)}><Text class="select-text text-sm text-neutral-500 dark:text-neutral-400">{props.description ?? ""}</Text></If>
    </View>
    <View class="flex-row flex-wrap items-center justify-end gap-2">{props.children}</View>
  </View>;
}

/** A row that opens a dialog or a link (`SettingsLink`); an `action` row works in place, without a chevron. */
export function Link(props: { title: string; description?: string; external?: boolean; action?: boolean; disabled?: boolean; onPress: () => void }): JSX.Element {
  return <View
    role="button"
    focusable={!props.disabled}
    accessibilityLabel={props.title}
    accessibilityState={{ disabled: Boolean(props.disabled) }}
    onPress={() => { if (!props.disabled) props.onPress(); }}
    class={`min-h-13 flex-row items-center gap-3.5 border-b border-neutral-200 px-4 py-2.5 last:border-b-0 hover:bg-neutral-100 dark:border-neutral-800 dark:hover:bg-neutral-800 ${props.disabled ? "opacity-50" : ""}`}
  >
    <View class="min-w-0 flex-1 gap-1">
      <Text class="text-sm font-medium text-neutral-950 dark:text-neutral-50">{props.title}</Text>
      <If when={Boolean(props.description)}><Text class="text-sm text-neutral-500 dark:text-neutral-400">{props.description ?? ""}</Text></If>
    </View>
    <If when={!props.action}><Icon source={props.external ? icons.externalLink : icons.chevronRight} muted /></If>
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
      trackClass="h-[18.4px] w-8 rounded-full bg-neutral-200 checked:bg-[#8BC34A] dark:bg-neutral-700 dark:checked:bg-[#8BC34A]"
      thumbClass="size-4 rounded-full bg-white"
    />
  </Row>;
}

/** A segmented choice between a few values. */
export function Choice<Value extends string>(props: {
  label: string;
  value: Value | undefined;
  /** An `icon` shows in place of the label, which then names the option. */
  options: ReadonlyArray<{ value: Value; label: string; icon?: IconSource }>;
  disabled?: boolean;
  onChange: (value: Value) => void;
}): JSX.Element {
  return <View class="flex-row overflow-hidden rounded-4xl border border-neutral-200 dark:border-neutral-700" role="radiogroup" accessibilityLabel={props.label}>
    <Each of={props.options} key={(option) => option.value}>
      {(option) => <View
        role="radio"
        focusable={!props.disabled}
        accessibilityLabel={option().label}
        tooltip={option().icon ? option().label : undefined}
        accessibilityState={{ selected: props.value === option().value, disabled: Boolean(props.disabled) }}
        onPress={() => { if (!props.disabled && props.value !== option().value) props.onChange(option().value); }}
        class={`h-8 justify-center px-3 ${props.value === option().value ? "bg-neutral-100 dark:bg-neutral-800" : "bg-transparent hover:bg-neutral-50 dark:hover:bg-neutral-900"} ${props.disabled ? "opacity-50" : ""}`}
      >
        <If when={option().icon} else={<Text class={`text-sm font-medium ${props.value === option().value ? "text-neutral-950 dark:text-neutral-50" : "text-neutral-500 dark:text-neutral-400"}`}>{option().label}</Text>}>
          {(icon) => <Icon source={icon()} muted={props.value !== option().value} />}
        </If>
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
    neutral: "border-neutral-200 bg-neutral-50 text-neutral-700 dark:border-neutral-700 dark:bg-neutral-800 dark:text-neutral-200",
  } as const;
  return <If when={Boolean(props.text)}>
    <View class={`my-2 rounded-lg border px-3 py-2 ${tones[props.tone ?? "danger"]}`} role={props.tone === "danger" || !props.tone ? "alert" : "status"}>
      <Text class="select-text text-sm">{props.text ?? ""}</Text>
    </View>
  </If>;
}

/** A value shown in monospace, selectable, wrapping anywhere. */
export function Code(props: { text: string }): JSX.Element {
  return <Text class="select-text rounded-md bg-neutral-100 px-2 py-1 font-mono text-xs text-neutral-800 dark:bg-neutral-800 dark:text-neutral-200">{props.text}</Text>;

}
