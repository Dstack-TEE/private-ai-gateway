import { Text, View, type JSX } from "nsh";

export const SURFACE = "gap-(--gap-card) rounded-(--radius-card) bg-card p-(--gap-card) shadow-sm ring-1 ring-border";

export function Card(props: { title?: string; children?: JSX.Element }) {
  return (
    <View class={SURFACE}>
      <If when={props.title}>
        <Text class="text-base font-semibold text-foreground">{props.title}</Text>
      </If>
      {props.children}
    </View>
  );
}

export function CardHeader(props: { title: string; description?: string; adornment?: JSX.Element; action?: JSX.Element }): JSX.Element {
  return (
    <View class="flex-row items-center gap-3">
      <View class="min-w-0 flex-1 gap-1.5">
        <View class="flex-row flex-wrap items-center gap-2">
          <Text role="header" class="text-base font-semibold text-foreground">{props.title}</Text>
          {props.adornment}
        </View>
        <If when={props.description}>
          <Text class="text-sm text-muted-foreground">{props.description}</Text>
        </If>
      </View>
      {props.action}
    </View>
  );
}

export function Section(props: { title: string; detail?: string; plain?: boolean; children?: JSX.Element }): JSX.Element {
  return (
    <View class="gap-2">
      <View class="flex-row flex-wrap items-center justify-between gap-x-3 gap-y-1 px-0.5">
        <Text role="header" class="text-sm font-semibold text-foreground">{props.title}</Text>
        <If when={props.detail}><Text class="text-xs text-muted-foreground">{props.detail}</Text></If>
      </View>
      <View class={props.plain ? "" : "overflow-hidden rounded-(--radius-group) border border-border bg-card"}>{props.children}</View>
    </View>
  );
}
