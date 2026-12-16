import { signal, Text, View, type JSX } from "nsh";
import { Input } from "nsh/base";
import type { ModelKind, ModelSummary } from "../shared/contracts";
import { api, state } from "./session";
import { Card } from "./ui";
import { countOf, formatCalendarDate } from "./pages/format";
import { Badge, CardHeader, Detail, Divider, Empty, Icon, IconButton, OutlineButton, Segmented, Sheet, StateLabel, useCopy, Value } from "./pages/kit";
import { icons } from "./pages/icons";
import { catalogLabel, displayName, hasContextWindow, hasOutputTokens, MODEL_KINDS, modelColumns, modelLifecycle, modelMatches, modelPrices, type ModelColumn } from "./pages/models";

type Filter = ModelKind | "all";

/** The verified catalog by kind, with search, prices and each model's details. */
export function Models(): JSX.Element {
  const selected = signal<Filter>("all");
  const search = signal("");
  const details = signal<ModelSummary | undefined>(undefined);
  const { copy, isCopied } = useCopy((text, secret) => api.copyText(text, secret));
  const models = () => state().catalog?.models ?? [];
  const kinds = () => MODEL_KINDS.filter((kind) => models().some((model) => model.kind === kind.value));
  const filter = (): Filter => kinds().some((kind) => kind.value === selected()) ? selected() : "all";
  const shown = () => models().filter((model) => (filter() === "all" || model.kind === filter()) && modelMatches(model, search()));
  // One table per kind, in the tabs' order, so a column's prices share a unit.
  const sections = () => kinds().flatMap((kind) => {
    const listed = shown().filter((model) => model.kind === kind.value);
    return listed.length ? [{ kind, models: listed, columns: modelColumns(kind.value, listed) }] : [];
  });
  const description = () => state().catalog
    ? `${countOf(models().length, "model", "models")} · ${state().status === "verified" ? "verified service" : "last verified catalog"}`
    : "Unavailable";
  return (
    <View class="@container/models w-full max-w-[920px] self-center gap-4">
      <Card>
        <CardHeader title="Catalog" description={description()} />
        <If when={models().length > 0}>
          <View class="flex-row flex-wrap items-center justify-between gap-2">
            <If when={kinds().length > 1}>
              <Segmented<Filter>
                label="Model kind"
                value={filter()}
                options={[{ value: "all", label: "All" }, ...kinds().map((kind) => ({ value: kind.value as Filter, label: kind.label }))]}
                onChange={(value) => selected.set(value)}
              />
            </If>
            <View class="h-9 w-60 flex-row items-center gap-2 rounded-full border border-neutral-200 bg-neutral-100 px-3 @max-[640px]/models:w-full dark:border-white/15 dark:bg-white/5">
              <Icon source={icons.search} muted />
            <Input
                value={search()}
                placeholder="Search by name or id"
                accessibilityLabel="Search models"
                autoCorrect={false}
                autoCapitalize="none"
                onChange={({ value }) => search.set(value)}
                class="h-9 min-w-0 flex-1 bg-transparent text-sm text-neutral-950 dark:text-neutral-50"
              />
            </View>
          </View>
        </If>
        <If when={models().length > 0} else={<Empty text="No verified catalog yet. Models appear here once protection verifies the service." />}>
          <If when={shown().length > 0} else={<Empty text="No models match this search."><OutlineButton label="Clear Search" onPress={() => search.set("")} /></Empty>}>
            <View class="gap-5">
              <Each of={sections()} key={(section) => section.kind.value}>
                {(section) => (
                  <View class="gap-1">
                    <If when={filter() === "all"}>
                      <View class="flex-row items-center gap-1.5 px-2 pb-1">
                        <Text role="header" class="text-sm font-semibold text-neutral-900 dark:text-neutral-100">{section().kind.label}</Text>
                        <Text class="text-sm text-neutral-500 dark:text-neutral-400">{section().models.length.toLocaleString()}</Text>
                      </View>
                    </If>
                    <HeaderRow columns={section().columns} />
                    <Each of={section().models} key={(model) => model.id}>
                      {(model) => (
                        <View>
                          <Divider />
                          <ModelRow
                            model={model()}
                            columns={section().columns}
                            copied={isCopied(model().id)}
                            onCopy={() => void copy(model().id)}
                            onOpen={() => details.set(model())}
                          />
                        </View>
                      )}
                    </Each>
                  </View>
                )}
              </Each>
            </View>
          </If>
        </If>
      </Card>
      <If when={details()}>
        {(model) => <ModelSheet model={model()} copied={isCopied(model().id)} onCopy={() => void copy(model().id)} onClose={() => details.set(undefined)} />}
      </If>
    </View>
  );
}

const FIGURE = "w-24 items-end px-2";
// A narrow table keeps the model and its price columns.
const SECONDARY = "@max-[640px]/models:hidden";

function HeaderRow(props: { columns: ModelColumn[] }): JSX.Element {
  return (
    <View role="row" class="flex-row items-center px-2 py-1.5">
      <Text role="columnheader" class="min-w-32 flex-1 text-xs font-medium text-neutral-500 dark:text-neutral-400">Model</Text>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <View class={`${FIGURE} ${column().secondary ? SECONDARY : ""}`}>
            <Text role="columnheader" class="text-right text-xs font-medium text-neutral-500 dark:text-neutral-400">{column().label}</Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function ModelRow(props: { model: ModelSummary; columns: ModelColumn[]; copied: boolean; onCopy: () => void; onOpen: () => void }): JSX.Element {
  const lifecycle = () => modelLifecycle(props.model);
  return (
    <View
      role="row"
      accessibilityLabel={`${displayName(props.model)}. View details`}
      onPress={props.onOpen}
      class="flex-row items-center rounded-lg px-2 py-2.5 hover:bg-neutral-50 active:bg-neutral-100 dark:hover:bg-neutral-800/60 dark:active:bg-neutral-800"
    >
      <View class="min-w-32 flex-1 gap-1">
        <View class="flex-row flex-wrap items-center gap-x-1.5 gap-y-1">
          <Text class="line-clamp-2 text-sm font-medium text-neutral-900 dark:text-neutral-100" tooltip={displayName(props.model)}>{displayName(props.model)}</Text>
          <If when={props.model.isTee}><Badge text="TEE" /></If>
          <If when={props.model.uncensored}><Badge text="Uncensored" /></If>
          <If when={lifecycle()}>
            {(state) => state().status === "deprecated"
              ? <StateLabel tone="danger" text="Deprecated" />
              : <View tooltip={`Will be deprecated on ${formatCalendarDate(state().date)}`}><StateLabel tone="warning" text="Deprecating" /></View>}
          </If>
        </View>
        <View class="flex-row items-center gap-1">
          <Text class="select-text min-w-0 shrink truncate font-mono text-xs text-neutral-500 dark:text-neutral-400">{props.model.id}</Text>
          <IconButton ghost size="xs" label={`Copy ${props.model.id}`} icon={props.copied ? icons.check : icons.copy} onPress={props.onCopy} />
        </View>
      </View>
      <Each of={props.columns} key={(column) => column.label}>
        {(column) => (
          <View class={`${FIGURE} ${column().secondary ? SECONDARY : ""}`}>
            <Text class={column().value(props.model) ? "text-right text-sm text-neutral-900 dark:text-neutral-100" : "text-right text-sm text-neutral-400 dark:text-neutral-500"} style={{ fontVariant: ["tabular-nums"] }}>
              {column().value(props.model) ?? "—"}
            </Text>
          </View>
        )}
      </Each>
    </View>
  );
}

function ModelSheet(props: { model: ModelSummary; copied: boolean; onCopy: () => void; onClose: () => void }): JSX.Element {
  const m = () => props.model;
  const kind = () => MODEL_KINDS.find((entry) => entry.value === m().kind)?.label ?? m().kind;
  const lifecycle = () => modelLifecycle(m());
  const labels = (values: string[]) => values.map(catalogLabel).join(", ");
  const tokens = (count: number) => `${count.toLocaleString()} tokens`;
  return (
    <Sheet open title={displayName(m())} description={[kind(), m().isTee && "TEE", m().uncensored && "Uncensored"].filter(Boolean).join(" · ")} onClose={props.onClose}>
      <View class="gap-4">
        <If when={m().description}><Text class="select-text text-sm text-neutral-500 dark:text-neutral-400">{m().description}</Text></If>
        <Detail term="Id">
          <View class="flex-row items-center gap-1">
            <Value mono text={m().id} />
            <IconButton ghost size="xs" label="Copy model id" icon={props.copied ? icons.check : icons.copy} onPress={props.onCopy} />
          </View>
        </Detail>
        <If when={lifecycle()}>
          {(state) => <Detail term="Deprecation"><Value text={`${state().status === "deprecated" ? "Deprecated" : "Will be deprecated"} on ${formatCalendarDate(state().date)}`} /></Detail>}
        </If>
        <If when={m().inputModalities.length > 0}><Detail term="Inputs"><Value text={labels(m().inputModalities)} /></Detail></If>
        <If when={m().outputModalities.length > 0}><Detail term="Outputs"><Value text={labels(m().outputModalities)} /></Detail></If>
        <If when={hasContextWindow(m()) && m().contextLength}><Detail term="Context"><Value text={tokens(m().contextLength ?? 0)} /></Detail></If>
        <If when={hasOutputTokens(m()) && m().maxOutputLength}><Detail term="Max output"><Value text={tokens(m().maxOutputLength ?? 0)} /></Detail></If>
        <If when={m().capabilities.length > 0}><Detail term="Capabilities"><Value text={labels(m().capabilities)} /></Detail></If>
        <Detail term="Price">
          <If when={modelPrices(m()).length > 0} else={<Value text="Not listed" />}>
            <View class="gap-1.5">
              <Each of={modelPrices(m())} key={(price) => price.label}>
                {(price) => (
                  <View class="flex-row justify-between gap-4">
                    <Text class="text-sm text-neutral-500 dark:text-neutral-400">{price().label}</Text>
                    <Text class="text-sm text-neutral-900 dark:text-neutral-100" style={{ fontVariant: ["tabular-nums"] }}>{price().value}</Text>
                  </View>
                )}
              </Each>
            </View>
          </If>
        </Detail>
      </View>
    </Sheet>
  );
}
