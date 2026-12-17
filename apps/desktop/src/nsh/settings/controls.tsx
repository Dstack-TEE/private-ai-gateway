import { effect, signal, Text, untracked, View } from "nsh";
import type { JSX } from "nsh";
import { Button as PressTarget } from "nsh/base";
import { Button, Icon, icons, Switch } from "../ui";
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
    <View class="mb-4 gap-2 rounded-xl border border-warning/40 bg-warning/10 p-4" role="alert">
      <Text class="font-semibold text-foreground">{asking()?.title ?? ""}</Text>
      <Text class="text-sm text-muted-foreground">{asking()?.message ?? ""}</Text>
      <View class="flex-row flex-wrap justify-end gap-2">
        <Button label="Cancel" onPress={() => asking()?.answer(false)} />
        <Button label={asking()?.confirmLabel ?? "Continue"} variant={asking()?.destructive ? "danger" : "primary"} onPress={() => asking()?.answer(true)} />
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
    <Text class="text-sm font-semibold text-foreground" role="header">{props.title}</Text>
    <If when={Boolean(props.detail)}><Text class="ml-auto text-xs text-muted-foreground">{props.detail ?? ""}</Text></If>
  </View>;
}

/** A card of rows divided by separators, as the original `SettingsList`. */
export function List(props: { children?: JSX.Element }): JSX.Element {
  return <View class="w-full overflow-hidden rounded-(--radius-group) border border-border bg-card">{props.children}</View>;
}

/** A row of a `List`: title and description, controls at the end (`SettingsItem`). */
export function Row(props: { title: string; description?: string; children?: JSX.Element }): JSX.Element {
  return <View class="min-h-(--height-row) flex-row flex-wrap items-center gap-3.5 border-b border-border px-4 py-2.5 last:border-b-0">
    <View class="min-w-40 flex-1 gap-1">
      <Text class="text-sm font-medium text-card-foreground">{props.title}</Text>
      <If when={Boolean(props.description)}><Text class="select-text text-sm text-muted-foreground">{props.description ?? ""}</Text></If>
    </View>
    <View class="max-w-full flex-row flex-wrap items-center justify-end gap-2">{props.children}</View>
  </View>;
}

/** A row that opens a dialog or a link (`SettingsLink`); an `action` row works in place, without a chevron. */
export function Link(props: { title: string; description?: string; external?: boolean; action?: boolean; disabled?: boolean; onPress: () => void }): JSX.Element {
  return <PressTarget
    role={props.external ? "link" : undefined}
    accessibilityLabel={props.title}
    disabled={props.disabled}
    onPress={() => props.onPress()}
    class="min-h-(--height-row) flex-row items-center gap-3.5 border-b border-border px-4 py-2.5 last:border-b-0 hover:bg-muted focus-visible:bg-muted disabled:opacity-50"
  >
    <View class="min-w-0 flex-1 gap-1">
      <Text class="text-sm font-medium text-card-foreground">{props.title}</Text>
      <If when={Boolean(props.description)}><Text class="text-sm text-muted-foreground">{props.description ?? ""}</Text></If>
    </View>
    <If when={!props.action}><Icon source={props.external ? icons.externalLink : icons.chevronRight} muted /></If>
  </PressTarget>;
}

/** An on/off switch row. */
export function Toggle(props: { title: string; description?: string; checked: boolean; disabled?: boolean; busy?: boolean; onToggle: () => void }): JSX.Element {
  return <Row title={props.title} description={props.description}>
    <Switch label={props.title} checked={props.checked} disabled={props.disabled} busy={props.busy} onToggle={() => props.onToggle()} />
  </Row>;
}

/** A status line: an error, a warning or a note. */
export function Notice(props: { text: string | undefined; tone?: "danger" | "warning" | "success" | "neutral" }): JSX.Element {
  const tones = {
    danger: "border-destructive/40 bg-destructive/10 text-destructive",
    warning: "border-warning/40 bg-warning/10 text-warning",
    success: "border-success/40 bg-success/10 text-success",
    neutral: "border-border bg-muted text-muted-foreground",
  } as const;
  return <If when={Boolean(props.text)}>
    <View class={`my-2 rounded-lg border px-3 py-2 ${tones[props.tone ?? "danger"]}`} role={props.tone === "danger" || !props.tone ? "alert" : "status"}>
      <Text class="select-text text-sm">{props.text ?? ""}</Text>
    </View>
  </If>;
}

/** A value shown in monospace, selectable, wrapping anywhere. */
export function Code(props: { text: string }): JSX.Element {
  return <Text class="max-w-full select-text rounded-md bg-muted px-2 py-1 font-mono text-xs text-foreground">{props.text}</Text>;
}
