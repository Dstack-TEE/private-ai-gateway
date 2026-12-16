// Small presentational pieces the four pages share, on NSH's primitives and
// the app's `ui.tsx` controls: neutral surfaces and the green primary of the React renderer, and a
// `dark:` variant for every color.
import { cleanup, Clipboard, colorScheme, Image, signal, Text, View, type JSX } from "nsh";
import { Dialog, Select } from "nsh/base";
import type { Tone } from "../../shared/contracts";
import { report } from "../session";
import { Action } from "../ui";
import { icons, type IconSource } from "./icons";

export const TONE_TEXT: Record<Tone, string> = {
  success: "text-lime-700 dark:text-[#A5D66D]",
  warning: "text-amber-800 dark:text-amber-400",
  danger: "text-red-700 dark:text-red-400",
  neutral: "text-neutral-600 dark:text-neutral-400",
};

const TONE_DOT: Record<Tone, string> = {
  success: "bg-[#8BC34A]",
  warning: "bg-amber-800 dark:bg-amber-400",
  danger: "bg-red-700 dark:bg-red-400",
  neutral: "bg-neutral-500 dark:bg-neutral-400",
};

/** A dot and a short state, such as "Connected" or "Protected". */
export function StateLabel(props: { tone: Tone; text: string }): JSX.Element {
  return (
    <View class="h-5 flex-row items-center gap-1 self-start rounded-3xl border border-neutral-200 px-2 dark:border-white/10" role="status" accessibilityLabel={props.text}>
      <View class={`size-1.5 rounded-full ${TONE_DOT[props.tone]}`} />
      <Text class="text-xs font-medium text-neutral-500 dark:text-neutral-400">{props.text}</Text>
    </View>
  );
}

/** The original outline `Badge` beside a name: "TEE", "Uncensored". */
export function Badge(props: { text: string; tone?: Tone }): JSX.Element {
  return (
    <View class="h-5 flex-row items-center rounded-3xl border border-neutral-200 px-2 dark:border-white/10">
      <Text class={`text-xs font-medium ${props.tone ? TONE_TEXT[props.tone] : "text-neutral-950 dark:text-neutral-50"}`}>{props.text}</Text>
    </View>
  );
}

/** A label over a large figure, with an optional detail under it. */
export function Stat(props: { label: string; value: string; detail?: string }): JSX.Element {
  return (
    <View class="min-w-0 flex-1 gap-1">
      <Text class="text-xs text-neutral-500 dark:text-neutral-400">{props.label}</Text>
      <Text class="truncate text-xl font-semibold text-neutral-900 dark:text-neutral-50" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
      <If when={props.detail}>
        <Text class="text-xs text-neutral-500 dark:text-neutral-400">{props.detail}</Text>
      </If>
    </View>
  );
}

/** The centered note a list shows when it has nothing, with an optional way out. */
export function Empty(props: { text: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="items-center justify-center gap-3 px-4 py-10">
      <Text class="text-center text-sm text-neutral-500 dark:text-neutral-400">{props.text}</Text>
      {props.children}
    </View>
  );
}

/** A hairline between rows. */
export function Divider(): JSX.Element {
  return <View class="h-px bg-neutral-200 dark:bg-neutral-800" />;
}

/** A term and its value in a details list; narrow windows stack them. */
export function Detail(props: { term: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row gap-4 max-sm:flex-col max-sm:gap-1">
      <Text class="w-28 text-sm text-neutral-500 max-sm:w-auto dark:text-neutral-400">{props.term}</Text>
      <View class="min-w-0 flex-1">{props.children}</View>
    </View>
  );
}

/** A value in a details list: plain or code. */
export function Value(props: { text: string; mono?: boolean }): JSX.Element {
  return (
    <Text class={`select-text text-sm text-neutral-900 dark:text-neutral-100 ${props.mono ? "font-mono text-xs" : ""}`}>{props.text}</Text>
  );
}

/**
 * Pressable tabs that pick one of a few values, as a segmented control does
 * (the React renderer's `Tabs`/`TabsList`).
 */
export function Segmented<T extends string>(props: { label: string; value: T; options: { value: T; label: string }[]; onChange: (value: T) => void }): JSX.Element {
  return (
    <View role="tablist" accessibilityLabel={props.label} class="flex-row self-start rounded-full bg-neutral-100 p-1 dark:bg-neutral-800">
      <Each of={props.options} key={(option) => option.value}>
        {(option) => (
          <View
            role="tab"
            accessibilityState={{ selected: props.value === option().value }}
            accessibilityLabel={option().label}
            onPress={() => props.onChange(option().value)}
            class={props.value === option().value
              ? "rounded-full bg-white px-3 py-1.5 shadow-sm dark:bg-neutral-950"
              : "rounded-full px-3 py-1.5 hover:bg-neutral-200 dark:hover:bg-neutral-700"}
          >
            <Text class={props.value === option().value
              ? "text-sm text-neutral-950 dark:text-neutral-50"
              : "text-sm text-neutral-500 dark:text-neutral-400"}>{option().label}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

/** A labelled dropdown of choices (`nsh/base` `Select`). */
export function Choice(props: { label: string; value: string; options: { value: string; label: string }[]; disabled?: boolean; chip?: boolean; onChange: (value: string) => void }): JSX.Element {
  return (
    <View class={props.chip ? "gap-1.5" : "min-w-0 flex-1 gap-1.5"}>
      <Text class="text-sm font-medium text-neutral-950 dark:text-neutral-50">{props.label}</Text>
      <Select
        accessibilityLabel={props.label}
        items={props.options.map((option) => ({ value: option.value, title: option.label }))}
        value={props.value}
        disabled={props.disabled}
        searchable={props.options.length > 8}
        onChange={({ value }) => props.onChange(value ?? "")}
        offset={4}
        trigger={
          <If when={props.chip} else={
            <View class={`h-9 flex-row items-center gap-2 rounded-full border border-neutral-200 bg-neutral-100 px-3 hover:bg-neutral-200 dark:border-white/15 dark:bg-white/5 dark:hover:bg-white/10 ${props.disabled ? "opacity-50" : ""}`}>
              <Text class="min-w-0 flex-1 truncate text-sm text-neutral-600 dark:text-neutral-300">{props.options.find((option) => option.value === props.value)?.label ?? props.value}</Text>
              <Icon source={icons.chevronDown} muted />
            </View>
          }>
            <View class="h-9 flex-row items-center gap-1.5 self-start rounded-full border border-neutral-200 bg-white px-3 shadow-xs hover:bg-neutral-100 dark:border-white/15 dark:bg-white/5 dark:hover:bg-white/10">
              <Icon source={icons.calendarRange} />
              <Text class="truncate text-sm text-neutral-950 dark:text-neutral-50">{props.options.find((option) => option.value === props.value)?.label ?? props.value}</Text>
            </View>
          </If>
        }
        popupClass="rounded-lg border border-neutral-200 bg-white shadow-lg dark:border-neutral-700 dark:bg-neutral-900"
        itemClass="px-3 py-1.5 text-sm text-neutral-900 hover:bg-neutral-100 dark:text-neutral-100 dark:hover:bg-neutral-800"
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
      class={props.disabled ? "rounded-md px-1.5 py-0.5 opacity-50" : "rounded-md px-1.5 py-0.5 hover:bg-neutral-100 active:bg-neutral-200 dark:hover:bg-neutral-800 dark:active:bg-neutral-700"}
    >
      <Text class="text-xs font-medium text-lime-700 dark:text-[#A5D66D]">{props.label}</Text>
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
      class="w-full max-w-xl max-h-[85%] rounded-4xl bg-white shadow-md dark:bg-neutral-900"
      backdropClass="bg-neutral-950/40"
    >
      <View class="flex-1 gap-4 p-5">
        <View class="gap-1">
          <Text role="header" class="text-lg font-semibold text-neutral-900 dark:text-neutral-50">{props.title}</Text>
          <If when={props.description}>
            <Text class="text-sm text-neutral-500 dark:text-neutral-400">{props.description}</Text>
          </If>
        </View>
        {props.children}
        <View class="flex-row justify-end">
          <Action label="Done" onPress={props.onClose} />
        </View>
      </View>
    </Dialog>
  );
}

/**
 * A card's header as the React renderer's `CardHeader` lays it out: the title
 * (with what follows it, such as a state), the description under it, and the
 * card's action at the top right.
 */
export function CardHeader(props: { title: string; description?: string; adornment?: JSX.Element; action?: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row items-start gap-3">
      <View class="min-w-0 flex-1 gap-1.5">
        <View class="flex-row flex-wrap items-center gap-2">
          <Text role="header" class="text-base font-medium text-neutral-950 dark:text-neutral-50">{props.title}</Text>
          {props.adornment}
        </View>
        <If when={props.description}>
          <Text class="text-sm text-neutral-500 dark:text-neutral-400">{props.description}</Text>
        </If>
      </View>
      {props.action}
    </View>
  );
}

/**
 * A titled list as the React renderer's `SettingsSection`: a bold title and a
 * detail above a bordered list whose rows a hairline divides.
 */
export function Section(props: { title: string; detail?: string; children?: JSX.Element }): JSX.Element {
  return (
    <View class="gap-2">
      <View class="flex-row items-center justify-between gap-3 px-0.5">
        <Text role="header" class="text-sm font-semibold text-neutral-950 dark:text-neutral-50">{props.title}</Text>
        <If when={props.detail}><Text class="text-xs text-neutral-500 dark:text-neutral-400">{props.detail}</Text></If>
      </View>
      <View class="overflow-hidden rounded-2xl border border-neutral-200 bg-white dark:border-white/10 dark:bg-neutral-900">{props.children}</View>
    </View>
  );
}

const ICON_BUTTON_SIZE = { default: "size-9", sm: "size-8", xs: "size-6" } as const;

/** The original `IconButton`: a round outline (or ghost) button with a Lucide icon and its label as tooltip. */
export function IconButton(props: { label: string; icon: IconSource; size?: keyof typeof ICON_BUTTON_SIZE; ghost?: boolean; disabled?: boolean; onPress: () => void }): JSX.Element {
  return (
    <View
      role="button"
      accessibilityLabel={props.label}
      tooltip={props.label}
      accessibilityState={{ disabled: props.disabled }}
      onPress={() => { if (!props.disabled) props.onPress(); }}
      class={`${ICON_BUTTON_SIZE[props.size ?? "default"]} items-center justify-center rounded-full ${props.ghost ? "hover:bg-neutral-100 dark:hover:bg-white/10" : "border border-neutral-200 bg-white shadow-xs hover:bg-neutral-100 dark:border-white/15 dark:bg-white/5 dark:hover:bg-white/10"} ${props.disabled ? "opacity-50" : ""}`}
    >
      <Icon source={props.icon} size={props.size === "xs" ? 12 : 16} />
    </View>
  );
}

/** A Lucide icon in the text color (`muted` for secondary text), following the appearance. */
export function Icon(props: { source: IconSource; size?: number; muted?: boolean; color?: string }): JSX.Element {
  const color = () => props.color ?? (colorScheme() === "dark" ? (props.muted ? "#a3a3a3" : "#fafafa") : (props.muted ? "#737373" : "#0a0a0a"));
  return <Image src={props.source} accessibilityElementsHidden style={{ width: props.size ?? 16, height: props.size ?? 16, tintColor: color() }} />;
}

/** The original outline `Button` (size sm): a white pill with an optional leading or trailing icon. */
export function OutlineButton(props: { label: string; accessibilityLabel?: string; icon?: IconSource; trailingIcon?: IconSource; disabled?: boolean; onPress: () => void }): JSX.Element {
  return (
    <View
      role="button"
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      accessibilityState={{ disabled: props.disabled }}
      onPress={() => { if (!props.disabled) props.onPress(); }}
      class={`h-8 min-w-0 flex-row items-center gap-1.5 self-start rounded-full border border-neutral-200 bg-white px-3 shadow-xs hover:bg-neutral-100 dark:border-white/15 dark:bg-white/5 dark:hover:bg-white/10 ${props.disabled ? "opacity-50" : ""}`}
    >
      <If when={props.icon}>{(icon) => <Icon source={icon()} />}</If>
      <Text class="min-w-0 truncate text-sm font-medium text-neutral-950 dark:text-neutral-50">{props.label}</Text>
      <If when={props.trailingIcon}>{(icon) => <Icon source={icon()} size={14} />}</If>
    </View>
  );
}

/**
 * The original `Switch` (size default, 44×20): a primary track when on, a
 * muted outline when off, and a pill thumb.
 */
export function Toggle(props: { label: string; checked: boolean; disabled?: boolean; busy?: boolean; onToggle: (checked: boolean) => void }): JSX.Element {
  return (
    <View
      role="switch"
      accessibilityLabel={props.label}
      accessibilityState={{ checked: props.checked, disabled: props.disabled, busy: props.busy }}
      onPress={() => { if (!props.disabled) props.onToggle(!props.checked); }}
      class={`h-5 w-11 flex-row items-center rounded-full border-2 ${props.checked ? "justify-end border-[#8BC34A] bg-[#8BC34A] dark:border-[#A5D66D] dark:bg-[#A5D66D]" : "justify-start border-neutral-500 bg-neutral-200/90 dark:border-neutral-400 dark:bg-white/15"} ${props.disabled ? "opacity-50" : ""}`}
    >
      <View class={`h-4 w-6 rounded-full shadow-sm ${props.checked ? "bg-white dark:bg-neutral-900" : "bg-white dark:bg-neutral-50"}`} />
    </View>
  );
}

/** The original `Card` (size sm) surface for the pages' own cards: 26px corners, a soft shadow and a hairline ring. */
export const SURFACE = "gap-4 rounded-[26px] bg-white p-4 shadow-md ring-1 ring-black/5 dark:bg-neutral-900 dark:ring-white/10";
