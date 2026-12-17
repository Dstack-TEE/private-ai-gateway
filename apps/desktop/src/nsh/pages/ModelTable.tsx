import { Text, View, type JSX } from "nsh";
import { Button as BaseButton } from "nsh/base";
import type { ModelSummary } from "../../shared/contracts";
import { Badge, IconButton, icons, StateLabel } from "../ui";
import { formatCalendarDate } from "./format";
import { displayName, modelLifecycle, type ModelColumn } from "./models";

interface ModelTableProps {
  label: string;
  columns: ModelColumn[];
  models: ModelSummary[];
  isCopied: (id: string) => boolean;
  onCopy: (id: string) => void;
  onOpen: (model: ModelSummary) => void;
}

export function ModelTable(props: ModelTableProps) {
  return (
    <View role="table" accessibilityLabel={props.label}>
      <HeaderRow columns={props.columns} />
      <Each of={props.models} key={(model) => model.id}>
        {(model) => (
          <ModelRow model={model()} columns={props.columns} copied={props.isCopied(model().id)}
            onCopy={() => props.onCopy(model().id)} onOpen={() => props.onOpen(model())} />
        )}
      </Each>
    </View>
  );
}

const FIGURE = "w-24 items-end px-2";
// A narrow table keeps the model and its price columns.
const SECONDARY = "@max-[640px]/models:hidden";

function HeaderRow(props: { columns: ModelColumn[] }): JSX.Element {
  return (
    <View role="row" class="flex-row items-center px-2 py-1.5">
      <Text role="columnheader" class="min-w-0 flex-1 text-xs font-medium text-muted-foreground">Model</Text>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <Text role="columnheader" class={`w-24 px-2 text-right text-xs font-medium text-muted-foreground ${column().secondary ? SECONDARY : ""}`}>{column().label}</Text>
        )}
      </Each>
    </View>
  );
}

function ModelRow(props: { model: ModelSummary; columns: ModelColumn[]; copied: boolean; onCopy: () => void; onOpen: () => void }): JSX.Element {
  const lifecycle = () => modelLifecycle(props.model);
  return (
    <View role="row" class="flex-row items-center rounded-lg border-t border-border px-2 py-2.5 hover:bg-accent/60">
      <View role="cell" class="min-w-0 flex-1 flex-row items-center gap-1">
        <BaseButton
          accessibilityLabel={`${displayName(props.model)}. View details`}
          onPress={props.onOpen}
          class="min-w-0 flex-1 gap-1 rounded-md focus-visible:ring-2 focus-visible:ring-ring active:bg-accent"
        >
          <View class="flex-row flex-wrap items-center gap-x-1.5 gap-y-1">
            <Text class="line-clamp-2 text-sm font-medium text-foreground" tooltip={displayName(props.model)}>{displayName(props.model)}</Text>
            <If when={props.model.isTee}><Badge text="TEE" /></If>
            <If when={props.model.uncensored}><Badge text="Uncensored" /></If>
            <If when={lifecycle()}>
              {(state) => state().status === "deprecated"
                ? <StateLabel tone="danger" text="Deprecated" />
                : <View tooltip={`Will be deprecated on ${formatCalendarDate(state().date)}`}><StateLabel tone="warning" text="Deprecating" /></View>}
            </If>
          </View>
          <Text class="truncate font-mono text-xs text-muted-foreground">{props.model.id}</Text>
        </BaseButton>
        <IconButton ghost size="xs" label={`Copy ${props.model.id}`} icon={props.copied ? icons.check : icons.copy} onPress={props.onCopy} />
      </View>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <View role="cell" class={`${FIGURE} ${column().secondary ? SECONDARY : ""}`}>
            <Text class={column().value(props.model) ? "text-right text-sm text-foreground" : "text-right text-sm text-muted-foreground/60"} style={{ fontVariant: ["tabular-nums"] }}>
              {column().value(props.model) ?? "—"}
            </Text>
          </View>
        )}
      </Each>
    </View>
  );
}
