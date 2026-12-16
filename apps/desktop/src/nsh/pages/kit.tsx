// Small presentational pieces the four pages share, on NSH's primitives and
// the app's `ui.tsx` controls: neutral slate surfaces, indigo accents, and a
// `dark:` variant for every color.
import { cleanup, Clipboard, signal, Text, View, type JSX } from "nsh";
import { Dialog, Select } from "nsh/base";
import type { Tone } from "../../shared/contracts";
import { report } from "../session";

export const TONE_TEXT: Record<Tone, string> = {
  success: "text-emerald-700 dark:text-emerald-400",
  warning: "text-amber-700 dark:text-amber-400",
  danger: "text-red-700 dark:text-red-400",
  neutral: "text-slate-600 dark:text-slate-400",
};

const TONE_DOT: Record<Tone, string> = {
  success: "bg-emerald-500",
  warning: "bg-amber-500",
  danger: "bg-red-500",
  neutral: "bg-slate-400 dark:bg-slate-500",
};

/** A dot and a short state, such as "Connected" or "Protected". */
export function StateLabel(props: { tone: Tone; text: string }): JSX.Element {
  return (
    <View class="flex-row items-center gap-1.5" role="status" accessibilityLabel={props.text}>
      <View class={`size-2 rounded-full ${TONE_DOT[props.tone]}`} />
      <Text class={`text-xs font-medium ${TONE_TEXT[props.tone]}`}>{props.text}</Text>
    </View>
  );
}

/** An outlined tag beside a name: "TEE", "Uncensored". */
export function Badge(props: { text: string; tone?: Tone }): JSX.Element {
  return (
    <View class="rounded-md border border-slate-300 px-1.5 py-0.5 dark:border-slate-700">
      <Text class={`text-[11px] font-medium ${props.tone ? TONE_TEXT[props.tone] : "text-slate-700 dark:text-slate-300"}`}>{props.text}</Text>
    </View>
  );
}

/** A label over a large figure, with an optional detail under it. */
export function Stat(props: { label: string; value: string; detail?: string }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 gap-1">
      <Text class="text-xs text-slate-500 dark:text-slate-400">{props.label}</Text>
      <Text class="truncate text-xl font-semibold text-slate-900 dark:text-slate-50" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
      <If when={props.detail}>
        <Text class="text-xs text-slate-500 dark:text-slate-400">{props.detail}</Text>
      </If>
    </View>
  );
}

/** The centered note a list shows when it has nothing, with an optional way out. */
export function Empty(props: { text: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="items-center justify-center gap-3 px-4 py-10">
      <Text class="text-center text-sm text-slate-500 dark:text-slate-400">{props.text}</Text>
      {props.children}
    </View>
  );
}

/** A hairline between rows. */
export function Divider(): JSX.Element {
  return <View class="h-px bg-slate-200 dark:bg-slate-800" />;
}

/** A term and its value in a details list; narrow windows stack them. */
export function Detail(props: { term: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row gap-4 max-sm:flex-col max-sm:gap-1">
      <Text class="w-28 text-sm text-slate-500 max-sm:w-auto dark:text-slate-400">{props.term}</Text>
      <View class="min-w-0 flex-1">{props.children}</View>
    </View>
  );
}

/** A value in a details list: plain or code. */
export function Value(props: { text: string; mono?: boolean }): JSX.Element {
  return (
    <Text class={`select-text text-sm text-slate-900 dark:text-slate-100 ${props.mono ? "font-mono text-xs" : ""}`}>{props.text}</Text>
  );
}

/**
 * Pressable tabs that pick one of a few values, as a segmented control does
 * (the React renderer's `Tabs`/`TabsList`).
 */
export function Segmented<T extends string>(props: { label: string; value: T; options: { value: T; label: string }[]; onChange: (value: T) => void }): JSX.Element {
  return (
    <View role="tablist" accessibilityLabel={props.label} class="flex-row self-start rounded-lg bg-slate-100 p-0.5 dark:bg-slate-800">
      <Each of={props.options} key={(option) => option.value}>
        {(option) => (
          <View
            role="tab"
            accessibilityState={{ selected: props.value === option().value }}
            accessibilityLabel={option().label}
            onPress={() => props.onChange(option().value)}
            class={props.value === option().value
              ? "rounded-md bg-white px-3 py-1 shadow-sm dark:bg-slate-950"
              : "rounded-md px-3 py-1 hover:bg-slate-200 dark:hover:bg-slate-700"}
          >
            <Text class={props.value === option().value
              ? "text-xs font-medium text-slate-900 dark:text-slate-50"
              : "text-xs font-medium text-slate-600 dark:text-slate-300"}>{option().label}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

/** A labelled dropdown of choices (`nsh/base` `Select`). */
export function Choice(props: { label: string; value: string; options: { value: string; label: string }[]; disabled?: boolean; onChange: (value: string) => void }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 gap-1.5">
      <Text class="text-xs font-medium text-slate-700 dark:text-slate-300">{props.label}</Text>
      <Select
        accessibilityLabel={props.label}
        items={props.options.map((option) => ({ value: option.value, title: option.label }))}
        value={props.value}
        disabled={props.disabled}
        searchable={props.options.length > 8}
        onChange={({ value }) => props.onChange(value ?? "")}
        offset={4}
        trigger={
          <View class={`min-h-9 flex-row items-center gap-2 rounded-lg border border-slate-300 bg-white px-3 hover:bg-slate-50 dark:border-slate-700 dark:bg-slate-900 dark:hover:bg-slate-800 ${props.disabled ? "opacity-50" : ""}`}>
            <Text class="min-w-0 flex-1 truncate text-sm text-slate-900 dark:text-slate-100">{props.options.find((option) => option.value === props.value)?.label ?? props.value}</Text>
            <Text class="text-xs text-slate-500 dark:text-slate-400">▾</Text>
          </View>
        }
        popupClass="rounded-lg border border-slate-200 bg-white shadow-lg dark:border-slate-700 dark:bg-slate-900"
        itemClass="px-3 py-1.5 text-sm text-slate-900 hover:bg-slate-100 dark:text-slate-100 dark:hover:bg-slate-800"
      />
    </View>
  );
}

/** A small text button, such as Copy beside an id. */
export function TextButton(props: { label: string; accessibilityLabel?: string; disabled?: boolean; onPress: () => void }): JSX.Element {
  return (
    <View
      role="button"
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      accessibilityState={{ disabled: props.disabled }}
      onPress={() => { if (!props.disabled) props.onPress(); }}
      class={props.disabled ? "rounded-md px-1.5 py-0.5 opacity-50" : "rounded-md px-1.5 py-0.5 hover:bg-slate-100 active:bg-slate-200 dark:hover:bg-slate-800 dark:active:bg-slate-700"}
    >
      <Text class="text-xs font-medium text-indigo-600 dark:text-indigo-400">{props.label}</Text>
    </View>
  );
}

/**
 * Copies `text` and says so for a moment. The desktop API keeps a secret out
 * of clipboard history where it can; the browser has only its clipboard.
 */
export function useCopy(copyText?: (text: string, secret?: boolean) => Promise<void>) {
  // The copied value (the Local API token too) lives only as long as its page.
  const copied = signal<string | undefined>(undefined);
  let timer: number | undefined;
  cleanup(() => clearTimeout(timer));
  return {
    isCopied: (value: string | undefined) => value !== undefined && copied() === value,
    copy: async (text: string, secret = false) => {
      try {
        if (copyText) await copyText(text, secret);
        else if (await Clipboard.writeText(text) === "failed") throw new Error("The clipboard refused the text.");
        copied.set(text);
        clearTimeout(timer);
        timer = setTimeout(() => copied.set(undefined), 1_500);
      } catch (error) {
        report(error);
      }
    },
  };
}

/** A modal sheet with a title, a scrolling body and a Done button. */
export function Sheet(props: { open: boolean; title: string; description?: string; onClose: () => void; children?: JSX.Element }): JSX.Element {
  return (
    <Dialog
      open={props.open}
      presentation="formSheet"
      accessibilityLabel={props.title}
      onOpenChange={({ open }) => { if (!open) props.onClose(); }}
      class="w-full max-w-xl max-h-[85%] rounded-2xl bg-white dark:bg-slate-900"
      backdropClass="bg-slate-950/40"
    >
      <View class="flex-1 gap-4 p-5">
        <View class="gap-1">
          <Text role="header" class="text-lg font-semibold text-slate-900 dark:text-slate-50">{props.title}</Text>
          <If when={props.description}>
            <Text class="text-sm text-slate-500 dark:text-slate-400">{props.description}</Text>
          </If>
        </View>
        {props.children}
        <View class="flex-row justify-end">
          <View role="button" accessibilityLabel="Done" onPress={props.onClose} class="rounded-lg bg-indigo-600 px-4 py-2 hover:bg-indigo-500 active:bg-indigo-700">
            <Text class="text-sm font-medium text-white">Done</Text>
          </View>
        </View>
      </View>
    </Dialog>
  );
}
