import { Text, View, type JSX } from "nsh";

export const SURFACE = "gap-(--gap-card) rounded-(--radius-card) bg-card p-(--gap-card) shadow-sm ring-1 ring-border";

export function Card(props: { title?: string; stretch?: boolean; children?: JSX.Element }) {
  return (
    <View classList={{ "grow": props.stretch === true }} class={SURFACE}>
      <If when={props.title}>
        <Text class="text-base font-semibold text-foreground">{props.title}</Text>
      </If>
      {props.children}
    </View>
  );
}

/**
 * A card's header as the React renderer's `CardHeader` lays it out: the title
 * (with what follows it, such as a state), the description under it, and the
 * card's action at the top right.
 */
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

/**
 * A titled list as the React renderer's `SettingsSection`: a bold title and a
 * detail above a bordered list whose rows a hairline divides.
 */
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
