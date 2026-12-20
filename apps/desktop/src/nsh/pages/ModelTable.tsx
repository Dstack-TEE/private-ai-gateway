import { Text, View, type JSX } from "nsh";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "nsh/base";
import type { ModelSummary } from "../../shared/contracts";
import { Badge, ModelMark, IconButton, icons, StateLabel, PressTarget } from "../ui";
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
    <Table accessibilityLabel={props.label}>
      <TableHeader><HeaderRow columns={props.columns} /></TableHeader>
      <TableBody>
        <Each of={props.models} key={(model) => model.id}>
          {(model) => (
            <ModelRow model={model()} columns={props.columns} copied={props.isCopied(model().id)}
              onCopy={() => props.onCopy(model().id)} onOpen={() => props.onOpen(model())} />
          )}
        </Each>
      </TableBody>
    </Table>
  );
}

const FIGURE = "w-24 px-2 @max-[420px]/models:w-auto @max-[420px]/models:px-0";
// A narrow table keeps the model and its price columns.
const SECONDARY = "@max-[640px]/models:hidden";

function HeaderRow(props: { columns: ModelColumn[] }): JSX.Element {
  return (
    <TableRow class="items-center px-2 py-1.5 @max-[420px]/models:hidden">
      <TableHead class="min-w-0 flex-1"><Text class="text-xs font-medium text-muted-foreground">Model</Text></TableHead>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <TableHead class={`${FIGURE} ${column().secondary ? SECONDARY : ""}`}>
            <Text class="text-right text-xs font-medium text-muted-foreground">{column().label}</Text>
          </TableHead>
        )}
      </Each>
    </TableRow>
  );
}

function ModelRow(props: { model: ModelSummary; columns: ModelColumn[]; copied: boolean; onCopy: () => void; onOpen: () => void }): JSX.Element {
  const lifecycle = () => modelLifecycle(props.model);
  return (
    <TableRow class="items-center border-t border-border px-2 py-2 hover:bg-accent/60 @max-[420px]/models:flex-wrap @max-[420px]/models:gap-x-4 @max-[420px]/models:gap-y-1.5">
      <TableCell class="min-w-0 flex-1 flex-row items-center gap-2 @max-[420px]/models:min-w-full">
        <View onPress={props.onOpen} focusable={false}>
          <ModelMark id={props.model.id} />
        </View>
        <View class="min-w-0 flex-1">
          <PressTarget
            accessibilityLabel={`${displayName(props.model)}. View details`}
            onPress={props.onOpen}
            class="flex-row flex-wrap items-center gap-x-1.5 gap-y-1 rounded-md active:bg-accent"
          >
            <Text class="min-w-0 max-w-full line-clamp-2 text-sm font-medium text-foreground" tooltip={displayName(props.model)}>{displayName(props.model)}</Text>
            <If when={props.model.isTee}><Badge text="TEE" /></If>
            <If when={props.model.uncensored}><Badge text="Uncensored" /></If>
            <If when={lifecycle()}>
              {(state) => state().status === "deprecated"
                ? <StateLabel tone="danger" text="Deprecated" />
                : <View tooltip={`Will be deprecated on ${formatCalendarDate(state().date)}`}><StateLabel tone="warning" text="Deprecating" /></View>}
            </If>
          </PressTarget>
          <View class="flex-row items-center gap-1">
            <View class="min-w-0 shrink" onPress={props.onOpen} focusable={false}>
              <Text class="truncate font-mono text-xs text-muted-foreground" tooltip={props.model.id}>{props.model.id}</Text>
            </View>
            <IconButton ghost size="xs" label={`Copy ${props.model.id}`} icon={props.copied ? icons.check : icons.copy} onPress={props.onCopy} />
          </View>
        </View>
      </TableCell>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <TableCell class={`${FIGURE} ${column().secondary ? SECONDARY : ""}`}>
            <View onPress={props.onOpen} focusable={false} class="items-end @max-[420px]/models:flex-row @max-[420px]/models:items-center @max-[420px]/models:gap-1">
              <Text class="hidden text-xs text-muted-foreground @max-[420px]/models:flex">{column().label}</Text>
              <Text class={column().value(props.model) ? "text-right text-sm text-foreground" : "text-right text-sm text-muted-foreground/60"} style={{ fontVariant: ["tabular-nums"] }}>
                {column().value(props.model) ?? "—"}
              </Text>
            </View>
          </TableCell>
        )}
      </Each>
    </TableRow>
  );
}
