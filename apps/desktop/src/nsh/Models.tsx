import { signal, Text, View, type JSX } from "nsh";
import { Input } from "nsh/base";
import type { ModelKind, ModelSummary } from "../shared/contracts";
import { state } from "./session";
import { Button, Card, CardHeader, Detail, Empty, Icon, IconButton, icons, ModelMark, Segmented, Sheet, Value } from "./ui";
import { ModelTable } from "./pages/ModelTable";
import { useCopy } from "./pages/use-copy";
import { countOf, formatCalendarDate } from "./pages/format";
import { catalogLabel, displayName, hasContextWindow, hasOutputTokens, MODEL_KINDS, modelColumns, modelLifecycle, modelMatches, modelPrices } from "./pages/models";

type Filter = ModelKind | "all";

/** The verified catalog by kind, with search, prices and each model's details. */
export function Models(): JSX.Element {
  const selected = signal<Filter>("all");
  const search = signal("");
  const details = signal<ModelSummary | undefined>(undefined);
  const { copy, isCopied } = useCopy();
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
                options={[{ value: "all", label: "All" }, ...kinds()]}
                onChange={(value) => selected.set(value)}
              />
            </If>
            <View class="h-9 w-60 flex-row items-center gap-2 rounded-(--radius-control) border border-input bg-muted px-3 @max-[640px]/models:w-full">
              <Icon source={icons.search} muted />
              <Input
                value={search()}
                placeholder="Search by name or id"
                accessibilityLabel="Search models"
                autoCorrect={false}
                autoCapitalize="none"
                onChange={({ value }) => search.set(value)}
                class="h-9 min-w-0 flex-1 bg-transparent text-sm text-foreground focus-visible:ring-2 focus-visible:ring-ring"
              />
            </View>
          </View>
        </If>
        <If when={models().length > 0} else={<Empty text="No verified catalog yet. Models appear here once protection verifies the service." />}>
          <If when={shown().length > 0} else={<Empty text="No models match this search."><Button label="Clear Search" onPress={() => search.set("")} /></Empty>}>
            <View class="gap-5">
              <Each of={sections()} key={(section) => section.kind.value}>
                {(section) => (
                  <View class="gap-1">
                    <If when={filter() === "all"}>
                      <View class="flex-row items-center gap-1.5 px-2 pb-1">
                        <Icon source={section().kind.icon} size={14} muted />
                        <Text role="header" class="text-sm font-semibold text-foreground">{section().kind.label}</Text>
                        <Text class="text-sm text-muted-foreground">{section().models.length.toLocaleString()}</Text>
                      </View>
                    </If>
                    <ModelTable label={section().kind.label} models={section().models} columns={section().columns}
                      isCopied={isCopied} onCopy={(id) => void copy(id)} onOpen={details.set} />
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

function ModelSheet(props: { model: ModelSummary; copied: boolean; onCopy: () => void; onClose: () => void }): JSX.Element {
  const m = () => props.model;
  const kind = () => MODEL_KINDS.find((entry) => entry.value === m().kind)?.label ?? m().kind;
  const lifecycle = () => modelLifecycle(m());
  const labels = (values: string[]) => values.map(catalogLabel).join(", ");
  const tokens = (count: number) => `${count.toLocaleString()} tokens`;
  return (
    <Sheet open mark={<ModelMark id={m().id} />} title={displayName(m())} description={[kind(), m().isTee && "TEE", m().uncensored && "Uncensored"].filter(Boolean).join(" · ")} onClose={props.onClose}>
      <View class="gap-4">
        <If when={m().description}><Text class="select-text text-sm text-muted-foreground">{m().description}</Text></If>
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
                    <Text class="text-sm text-muted-foreground">{price().label}</Text>
                    <Text class="text-sm text-foreground" style={{ fontVariant: ["tabular-nums"] }}>{price().value}</Text>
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
