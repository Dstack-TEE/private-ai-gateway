import type { JSX } from "nsh/jsx-runtime";
import { Text, View } from "nsh";
import { Button, Input } from "nsh/base";

export function Card(props: { title?: string; stretch?: boolean; children?: JSX.Element }) {
  return (
    <View classList={{ "grow": props.stretch === true }} class="gap-4 rounded-[26px] border border-neutral-200 bg-white p-4 shadow-sm dark:border-neutral-800 dark:bg-neutral-900">
      <If when={props.title}>
        <Text class="text-base font-semibold text-neutral-950 dark:text-white">{props.title}</Text>
      </If>
      {props.children}
    </View>
  );
}

export function Label(props: { text: string }) {
  return <Text class="text-sm font-medium text-neutral-900 dark:text-neutral-100">{props.text}</Text>;
}

export function Muted(props: { text: string }) {
  return <Text class="text-sm text-neutral-600 dark:text-neutral-400">{props.text}</Text>;
}

interface ActionProps {
  label: string;
  onPress: () => void;
  disabled?: boolean;
  kind?: "primary" | "danger" | "normal";
}

export function Action(props: ActionProps) {
  return (
    <Button
      disabled={props.disabled}
      onPress={() => props.onPress()}
      class="items-center justify-center rounded-full px-3 h-8 active:opacity-70 disabled:opacity-40"
      classList={{
        "bg-[#8BC34A] hover:bg-[#7eb53f]": props.kind === "primary",
        "bg-rose-700 hover:bg-rose-800": props.kind === "danger",
        "border border-neutral-200 bg-white hover:bg-neutral-100 dark:border-neutral-700 dark:bg-neutral-900 dark:hover:bg-neutral-800": !props.kind || props.kind === "normal",
      }}
    >
      <Text class="text-sm font-medium" classList={{
        "text-neutral-900": props.kind === "primary",
        "text-white": props.kind === "danger",
        "text-neutral-900 dark:text-neutral-100": !props.kind || props.kind === "normal",
      }}>{props.label}</Text>
    </Button>
  );
}

interface FieldProps {
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  secret?: boolean;
  autoFocus?: boolean;
  onSubmit?: () => void;
}

export function Field(props: FieldProps) {
  return (
    <View class="gap-2">
      <Label text={props.label} />
      <Input
        class="w-full rounded-full border border-neutral-300 bg-neutral-100 px-3 py-2 text-sm text-neutral-950 dark:border-neutral-600 dark:bg-neutral-950 dark:text-neutral-100"
        accessibilityLabel={props.label}
        placeholder={props.placeholder}
        value={props.value}
        masked={props.secret}
        autoFocus={props.autoFocus}
        autoCapitalize="none"
        autoCorrect={false}
        onChange={({ value }) => props.onChange(value)}
        onSubmit={() => props.onSubmit?.()}
      />
    </View>
  );
}
