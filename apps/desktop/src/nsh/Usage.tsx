import { cleanup, computed, linkedSignal, resource, Scroll, signal, Text, UrlScheme, View, windowSize, type JSX } from "nsh";
import { Calendar, Popover, type CalendarEntry, type CalendarValue } from "nsh/base";
import type { UsagePage, UsageQuery } from "../shared/contracts";
import { api, desktopUsageFilters, isWeb, state, webAddress } from "./session";
import { AgentMark, Button, Card, CardHeader, Empty, Icon, IconButton, icons, ModelMark, Segmented, Select, Stat, SURFACE } from "./ui";
import { agentName, countOf, formatMediaUsage, formatMoney, formatTokens } from "./pages/format";
import { agentsView } from "./pages/agents";
import { receiptSheet, UsageList } from "./pages/receipt";
import { UsageChart, UsageChartPlaceholder } from "./pages/usage-chart";
import { DATE_PRESETS, USAGE_PAGE_SIZES, dayKey, usageDateBounds, usageDateLabel, type UsageMetric } from "./pages/usage-data";
import { DEFAULT_FILTERS, formatUsageSearch, parseUsageSearch, USAGE_PATH, type UsageFilters } from "./pages/usage-search";

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS = ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"];
const twoMonths = () => windowSize().width >= 768;

function calendarItem(item: CalendarEntry) {
  switch (item.kind) {
    case "previous": return <Icon source={icons.chevronLeft} />;
    case "next": return <Icon source={icons.chevronRight} />;
    case "weekday": return <Text class="text-xs text-muted-foreground">{WEEKDAYS[item.value]}</Text>;
    case "month": return <Text>{MONTHS[item.value - 1]}</Text>;
    case "monthToggle": return <Text class="font-medium">{MONTHS[item.month - 1]}{twoMonths() ? " " + item.year : ""}</Text>;
    default: return <Text class={item.today ? "font-bold" : ""}>{String(item.value)}</Text>;
  }
}

/** The last selection and one first page, discarded with the signed-in workspace. */
export interface UsageCache {
  selection?: { backend?: string; filters: UsageFilters; metric: UsageMetric };
  first?: { key: string; revision: number; page: UsagePage };
}

export function usageSelection(cache: UsageCache) {
  return cache.selection?.backend === state().backendInstance ? cache.selection : undefined;
}

/** Usage history: filters, totals, a chart by model and the paged records with their receipts. */
export function Usage(props: { cache: UsageCache }): JSX.Element {
  const selection = usageSelection(props.cache);
  // Only the sidebar restores filters. View all and Open Usage start with the full history.
  const current = signal<UsageFilters>(isWeb ? parseUsageSearch(webAddress().search) : desktopUsageFilters() ?? DEFAULT_FILTERS);
  const metric = signal<UsageMetric>(selection?.metric ?? "tokens");
  cleanup(() => {
    props.cache.selection = { backend: state().backendInstance, filters: current(), metric: metric() };
  });
  const receipt = receiptSheet();
  const agentFilter = () => current().agent;
  const modelFilter = () => current().model;
  const range = () => current().range;
  const pageSize = () => current().rows;
  /** A filter change is a new history entry in the web UI, as the React web UI's `navigate` makes one. */
  const update = (next: Partial<UsageFilters>) => {
    const filters = { ...current(), ...next };
    current.set(filters);
    if (isWeb && webAddress().pathname === USAGE_PATH) {
      const search = formatUsageSearch(filters);
      if (search !== webAddress().search) UrlScheme.setUrl(USAGE_PATH + search, { history: "push" });
    }
  };
  if (isWeb) {
    // Back and Forward between filters, and a link edited in the address bar.
    const restore = () => {
      if (webAddress().pathname === USAGE_PATH) current.set(parseUsageSearch(webAddress().search));
    };
    cleanup(UrlScheme.on("change", restore));
  }
  const filters = computed((): UsageQuery => {
    const { since, until } = usageDateBounds(range());
    return { agent: agentFilter() || undefined, model: modelFilter() || undefined, since, until, limit: pageSize() };
  });
  const filterKey = computed(() => JSON.stringify([state().backendInstance, filters()]));
  // A cursor belongs to one filter set. A usage refresh keeps the current page.
  const cursors = linkedSignal<(string | undefined)[]>(() => {
    filterKey();
    return [undefined];
  });
  // A refresh can retain the current results, but a different filter, cursor or
  // service must never show the previous page's records and totals.
  const pageKey = computed(() => JSON.stringify([filterKey(), cursors().at(-1)]));
  const query = computed(() => ({ key: pageKey(), revision: state().usageRevision }), {
    equals: (a, b) => a.key === b.key && a.revision === b.revision,
  });
  // Revalidate on every visit, starting from an exact match so the chart stays in place.
  const cached = props.cache.first;
  const initialValue = cached?.key === pageKey() && cached.revision === query().revision ? cached : undefined;
  const result = resource(query, async ({ key, revision }, { signal }) => {
    const cursor = cursors().at(-1);
    const page = await api.queryUsage({ ...filters(), cursor });
    const response = { key, revision, page };
    if (!cursor && !signal.aborted) props.cache.first = response;
    return response;
  }, { initialValue });
  const page = () => result()?.key === pageKey() ? result()?.page : undefined;
  const loading = () => result.loading();
  // A revision can also mean history was cleared. Keep the chart layout, never the old figures.
  const restoringChart = () => !page() && !result.error() && cached?.key === pageKey() && Boolean(cached.page.summary.requests);
  const bounds = () => {
    const { start, end } = usageDateBounds(range());
    return { start, end };
  };
  const agentOptions = () => [...new Set([
    ...(agentFilter() ? [agentFilter()] : []),
    ...agentsView.agents().map((entry) => entry.id),
    ...(page()?.agents ?? []),
  ])];
  const modelOptions = () => [...new Set([...(modelFilter() ? [modelFilter()] : []), ...(page()?.models ?? [])])];
  const filtered = () => Boolean(agentFilter() || modelFilter() || range().preset !== DEFAULT_FILTERS.range.preset);
  // Clearing keeps the page size, as the React web UI does.
  const clearFilters = () => update({ agent: "", model: "", range: DEFAULT_FILTERS.range });
  const pageIndex = () => cursors().length - 1;
  const position = () => {
    const current = page();
    if (!current || current.items.length === 0) return `Page ${cursors().length}`;
    const first = pageIndex() * pageSize() + 1;
    return `Page ${cursors().length} · ${first.toLocaleString()}–${(first + current.items.length - 1).toLocaleString()} of ${current.summary.requests.toLocaleString()}`;
  };
  const calendarOpen = signal(false);
  const calendarHeight = signal<number | undefined>(undefined);
  const draft = signal<CalendarValue>(null);
  const applyRange = () => {
    const dates = draft();
    if (Array.isArray(dates) && dates[0] && dates[1]) {
      update({ range: { preset: "custom", from: dates[0], to: dates[1] } });
      calendarOpen.set(false);
    }
  };
  const complete = () => {
    const dates = draft();
    return Array.isArray(dates) && Boolean(dates[0] && dates[1]);
  };
  const customRange = (): CalendarValue => {
    const current = range();
    if (current.preset === "custom") return [current.from, current.to];
    const { start, end } = usageDateBounds(current);
    return start && end ? [dayKey(start), dayKey(end)] : null;
  };
  return (
    <View class="@container/usage gap-4">
      <View role="group" accessibilityLabel="Usage filters" class="flex-row flex-wrap items-end gap-2.5">
        <View class="min-w-[144px] flex-[0.9] @max-[390px]/usage:min-w-full">
          <Select label="Agent" renderMark={(id) => <AgentMark compact id={id()} name={agentName(id())} />} value={agentFilter()} onChange={(value) => update({ agent: value })} searchable={agentOptions().length >= 8}
            options={[{ value: "", label: "All agents" }, ...agentOptions().map((entry) => ({ value: entry, label: agentName(entry) }))]} />
        </View>
        <View class="min-w-[180px] flex-[1.25] @max-[390px]/usage:min-w-full">
          <Select label="Model" renderMark={(id) => <ModelMark id={id()} />} value={modelFilter()} onChange={(value) => update({ model: value })} searchable={modelOptions().length >= 8}
            options={[{ value: "", label: "All models" }, ...modelOptions().map((entry) => ({ value: entry, label: entry }))]} />
        </View>
        <View class="gap-3 @max-[500px]/usage:w-full">
          <Text class="text-sm font-medium text-foreground">Time</Text>
          <Popover open={calendarOpen()} align="end" offset={6}
            onOpenChange={({ open }) => {
              if (open) draft.set(customRange());
              calendarOpen.set(open);
            }}
            onPosition={({ available }) => calendarHeight.set(available.height)}
            popupStyle={{ maxHeight: calendarHeight() }}
            popupClass="w-[312px] rounded-(--radius-group) border border-border bg-card p-3 shadow-lg md:w-[560px]"
            trigger={<View class="h-(--height-input) flex-row items-center gap-2 rounded-(--radius-control) border border-input bg-muted px-3 hover:bg-border" accessibilityLabel={"Date range: " + usageDateLabel(range())}>
              <Icon source={icons.calendarRange} />
              <Text class="min-w-0 shrink truncate text-sm text-foreground">{usageDateLabel(range())}</Text>
              <View class="ml-auto"><Icon source={icons.chevronDown} muted /></View>
            </View>}>
            <Scroll class="min-h-0 shrink">
              <View class="gap-3">
                <Select label="Quick date range" placeholder="Custom range" value={range().preset === "custom" ? undefined : range().preset} onChange={(value) => {
                  if (value === "24h" || value === "7d" || value === "30d" || value === "90d" || value === "all") {
                    update({ range: { preset: value } });
                    calendarOpen.set(false);
                  }
                }} options={Object.entries(DATE_PRESETS).map(([value, label]) => ({ value, label }))} />
                <Calendar range numberOfMonths={twoMonths() ? 2 : 1}
                  value={draft()} onChangeStart={({ value }) => draft.set(value)} onChange={({ value }) => draft.set(value)}
                  previousAccessibilityLabel="Previous month" nextAccessibilityLabel="Next month"
                  class="gap-1" headerClass="flex-row items-center justify-between" bodyClass="gap-3"
                  itemClass="h-8 min-w-8 items-center justify-center rounded-md text-sm text-foreground hover:bg-muted focus-visible:ring-2 focus-visible:ring-ring selected:bg-primary selected:text-primary-foreground data-range-middle:rounded-none data-range-middle:bg-muted data-range-middle:text-foreground data-range-preview-middle:bg-muted data-outside:text-muted-foreground disabled:opacity-40"
                  renderItem={calendarItem}
                  disabledMatcher={{ before: "1970-01-01", after: dayKey(new Date()) }} />
              </View>
            </Scroll>
            <View class="mt-3 flex-row items-center justify-between gap-2">
              <Text class="min-w-0 flex-1 text-xs text-muted-foreground">{Intl.DateTimeFormat().resolvedOptions().timeZone}</Text>
              <Button label="Cancel" onPress={() => calendarOpen.set(false)} />
              <Button label="Apply" disabled={!complete()} variant="primary" onPress={applyRange} />
            </View>
          </Popover>
        </View>
      </View>
      <UsageStats page={page()} />
      <If when={page()?.summary.requests || restoringChart()}>
        <Card>
          <View class="flex-row flex-wrap items-center justify-between gap-3">
            <Text role="header" class="text-base font-semibold text-foreground">Usage by model</Text>
            <Segmented<UsageMetric>
              label="Chart metric"
              value={metric()}
              options={[{ value: "tokens", label: "Tokens" }, { value: "cost", label: "Cost" }, { value: "requests", label: "Requests" }]}
              onChange={(value) => metric.set(value)}
            />
          </View>
          <If when={page()} else={<UsageChartPlaceholder />}>
            {(usage) => <UsageChart page={usage()} metric={metric()} bounds={bounds()} />}
          </If>
        </Card>
      </If>
      <If when={!page() && !result.error() && !restoringChart()}>
        <View class="h-52 items-center justify-center rounded-(--radius-card) bg-card" role="status">
          <Text class="text-sm text-muted-foreground">Loading usage…</Text>
        </View>
      </If>
      <If when={page() || result.error() && !loading()}>
        <Card>
          <CardHeader title="Usage history" description={page() ? `${countOf(page()?.summary.requests ?? 0, "record", "records")} · kept on this device` : undefined} />
          <If when={result.error() && !loading()}>
            <Empty text={page() ? "Could not refresh usage." : "Could not load usage."}>
              <Button label="Retry" onPress={result.refetch} />
            </Empty>
          </If>
          <If when={page()?.items.length === 0}>
            <If when={filtered()} else={<Empty text={`No requests in the ${usageDateLabel(range()).toLowerCase()}. Requests appear here once your agents or tools use the Local API with protection on.`} />}>
              <Empty text="No requests match these filters."><Button label="Clear Filters" onPress={clearFilters} /></Empty>
            </If>
          </If>
          <If when={(page()?.items.length ?? 0) > 0}>
            <UsageList items={page()?.items ?? []} onOpen={receipt.open} />
          </If>
          <If when={page()?.items.length || cursors().length > 1}>
            <View class="flex-row flex-wrap items-center justify-center gap-3 pt-1">
              <View class="w-36">
                <Select label="Rows per page" value={String(pageSize())} disabled={loading()}
                  options={USAGE_PAGE_SIZES.map((size) => ({ value: String(size), label: String(size) }))}
                  onChange={(value) => { const size = USAGE_PAGE_SIZES.find((entry) => String(entry) === value); if (size) update({ rows: size }); }} />
              </View>
              <View class="flex-row items-center gap-2">
                <IconButton label="Previous usage page" icon={icons.chevronLeft} disabled={loading() || cursors().length === 1} onPress={() => cursors.update((stack) => stack.slice(0, -1))} />
                <Text role="status" class="min-w-32 text-center text-sm text-muted-foreground">{position()}</Text>
                <IconButton label="Next usage page" icon={icons.chevronRight} disabled={loading() || !page()?.nextCursor} onPress={() => {
                  const next = page()?.nextCursor;
                  if (next) cursors.update((stack) => [...stack, next]);
                }} />
              </View>
            </View>
          </If>
        </Card>
      </If>
      {receipt.view()}
    </View>
  );
}

function UsageStats(props: { page?: UsagePage }): JSX.Element {
  const summary = () => props.page?.summary;
  const forwarded = () => Math.max(0, (summary()?.requests ?? 0) - (summary()?.blockedLocally ?? 0));
  const stats = () => {
    const s = summary();
    const failedOrRejected = (s?.blockedLocally ?? 0) + (s?.failedProof ?? 0);
    return [
      // Billed media goes with the requests, as on the RedPill web.
      { label: "Requests", value: s ? s.requests.toLocaleString() : "—", detail: s ? [`${failedOrRejected.toLocaleString()} failed or rejected`, formatMediaUsage(s)].filter(Boolean).join(" · ") : "—" },
      { label: "Tokens", value: s ? formatTokens(s.inputTokens + s.outputTokens) : "—", detail: s ? `${formatTokens(s.inputTokens)} in · ${formatTokens(s.outputTokens)} out` : "—" },
      { label: "Cost", value: s ? formatMoney(s.costUsd) : "—", detail: "As reported by the service" },
      { label: "Protected", value: forwarded() ? `${Math.round(((s?.protected ?? 0) / forwarded()) * 100)}%` : "—", detail: s ? `${s.protected.toLocaleString()} of ${forwarded().toLocaleString()} responses` : "—" },
    ];
  };
  return (
    <View class="flex-row flex-wrap gap-4">
      <Each of={stats()} key={(stat) => stat.label}>
        {(stat) => (
          <View class={`min-w-40 flex-1 @max-[688px]/usage:min-w-[45%] @max-[300px]/usage:min-w-full ${SURFACE}`}>
            <Stat label={stat().label} value={stat().value} detail={stat().detail} />
          </View>
        )}
      </Each>
    </View>
  );
}
