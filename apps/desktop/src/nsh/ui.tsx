import type { JSX } from "nsh/jsx-runtime";
import { Text, View } from "nsh";
import { Button, Input } from "nsh/base";

export function Card(props: { title?: string; children?: JSX.Element }) {
  return (
    <View class="gap-3 rounded-2xl border border-slate-200 bg-white p-5 dark:border-slate-700 dark:bg-slate-900">
      <If when={props.title}>
        <Text class="text-base font-semibold text-slate-950 dark:text-white">{props.title}</Text>
      </If>
      {props.children}
    </View>
  );
}

export function Label(props: { text: string }) {
  return <Text class="text-sm font-medium text-slate-900 dark:text-slate-100">{props.text}</Text>;
}

export function Muted(props: { text: string }) {
  return <Text class="text-sm text-slate-600 dark:text-slate-400">{props.text}</Text>;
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
      class="items-center justify-center rounded-lg px-3 py-2 active:opacity-70 disabled:opacity-40"
      classList={{
        "bg-indigo-600 hover:bg-indigo-700": props.kind === "primary",
        "bg-rose-700 hover:bg-rose-800": props.kind === "danger",
        "bg-slate-100 hover:bg-slate-200 dark:bg-slate-800 dark:hover:bg-slate-700": !props.kind || props.kind === "normal",
      }}
    >
      <Text class="text-sm font-medium" classList={{
        "text-white": props.kind === "primary" || props.kind === "danger",
        "text-slate-900 dark:text-slate-100": !props.kind || props.kind === "normal",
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
  onSubmit?: () => void;
}

export function Field(props: FieldProps) {
  return (
    <View class="gap-2">
      <Label text={props.label} />
      <Input
        class="w-full rounded-lg border border-slate-300 bg-white px-3 py-2 text-sm text-slate-950 dark:border-slate-600 dark:bg-slate-950 dark:text-slate-100"
        accessibilityLabel={props.label}
        placeholder={props.placeholder}
        value={props.value}
        masked={props.secret}
        autoCapitalize="none"
        autoCorrect={false}
        onChange={({ value }) => props.onChange(value)}
        onSubmit={() => props.onSubmit?.()}
      />
    </View>
  );
}
