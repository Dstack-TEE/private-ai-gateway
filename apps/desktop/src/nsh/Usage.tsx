import { UrlScheme } from "nsh";
import { webAddress } from "./session";
import { cleanup, computed, effect, resource, signal, Text, untracked, View, type JSX } from "nsh";
import { DatePicker } from "nsh/base";
import type { UsagePage, UsageQuery } from "../shared/contracts";
import { api, isWeb, state } from "./session";
import { Card } from "./ui";
import { agentName, countOf, formatMediaUsage, formatMoney, formatTokens } from "./pages/format";
import { agentsView, followAgents } from "./pages/agents";
import { CardHeader, Choice, Divider, Empty, IconButton, OutlineButton, Segmented, Stat, SURFACE } from "./pages/kit";
import { icons } from "./pages/icons";
import { receiptSheet, UsageRow } from "./pages/receipt";
import { UsageChart } from "./pages/usage-chart";
import { DATE_PRESETS, USAGE_PAGE_SIZES, dayKey, usageDateBounds, usageDateLabel, type DatePreset, type UsageMetric } from "./pages/usage-data";
import { DEFAULT_FILTERS, formatUsageSearch, parseUsageSearch, USAGE_PATH, type UsageFilters } from "./pages/usage-search";

/** The filters the web UI's address names while it shows Usage; the defaults on the desktop. */
function addressFilters(): UsageFilters {
  return isWeb && webAddress().pathname === USAGE_PATH ? parseUsageSearch(webAddress().search) : DEFAULT_FILTERS;
}

/** Usage history: filters, totals, a chart by model and the paged records with their receipts. */
export function Usage(): JSX.Element {
  followAgents();
  // The page's own state, made again each time it mounts: nothing outlives a sign-out.
  const current = signal<UsageFilters>(addressFilters());
  const metric = signal<UsageMetric>("tokens");
  const receipt = receiptSheet();
  // Cursors are opaque positions in one filtered result, so the stack restarts when the filters change.
  const cursors = signal<(string | undefined)[]>([undefined]);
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
  const filterKey = computed(() => JSON.stringify(filters()));
  effect(() => {
    filterKey();
    untracked(() => cursors.set([undefined]));
  });
  // A key that changes with the query and with stored usage, not with every state update.
  const queryKey = computed(() => JSON.stringify([filters(), cursors()[cursors().length - 1], state().usageRevision]));
  const page = resource(queryKey, (key) => {
    const [query, cursor] = JSON.parse(key) as [UsageQuery, string | null];
    return api.queryUsage({ ...query, cursor: cursor ?? undefined });
  });
  const loading = () => page.loading();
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
  const customRange = (): [string, string] => {
    const current = range();
    if (current.preset === "custom") return [current.from, current.to];
    const { start, end } = usageDateBounds(current);
    const today = dayKey(new Date());
    return [start ? dayKey(start) : today, end ? dayKey(end) : today];
  };
  return (
    <View class="@container/usage w-full max-w-[920px] self-center gap-4">
      <View role="group" accessibilityLabel="Usage filters" class="flex-row flex-wrap items-end gap-2.5">
        <View class="min-w-40 flex-1">
          <Choice label="Agent" value={agentFilter()} onChange={(value) => update({ agent: value })}
            options={[{ value: "", label: "All agents" }, ...agentOptions().map((entry) => ({ value: entry, label: agentName(entry) }))]} />
        </View>
        <View class="min-w-52 flex-[1.25]">
          <Choice label="Model" value={modelFilter()} onChange={(value) => update({ model: value })}
            options={[{ value: "", label: "All models" }, ...modelOptions().map((entry) => ({ value: entry, label: entry }))]} />
        </View>
        <View>
          <Choice chip label="Time" value={range().preset} onChange={(value) => {
            if (value === "custom") update({ range: { preset: "custom", from: customRange()[0], to: customRange()[1] } });
            else if (value in DATE_PRESETS) update({ range: { preset: value as DatePreset } });
          }} options={[...Object.entries(DATE_PRESETS).map(([value, label]) => ({ value, label })), { value: "custom", label: "Custom range…" }]} />
        </View>
        <If when={range().preset === "custom"}>
          <View class="min-w-56 flex-1 gap-1.5">
            <Text class="text-xs font-medium text-neutral-700 dark:text-neutral-300">Dates</Text>
            <DatePicker
              range
              value={customRange()}
              accessibilityLabel={`Usage dates, ${usageDateLabel(range())}`}
              onChange={({ value }) => {
                if (Array.isArray(value) && value[0] && value[1]) update({ range: { preset: "custom", from: value[0], to: value[1] } });
              }}
              class="min-h-9 flex-row items-center rounded-lg border border-neutral-300 bg-white px-3 dark:border-neutral-700 dark:bg-neutral-900"
            />
          </View>
        </If>
      </View>
      <UsageStats page={page()} />
      <Card>
        <CardHeader title="Usage over time" action={
          <Segmented<UsageMetric>
            label="Chart metric"
            value={metric()}
            options={[{ value: "tokens", label: "Tokens" }, { value: "cost", label: "Cost" }, { value: "requests", label: "Requests" }]}
            onChange={(value) => metric.set(value)}
          />
        } />
        <UsageChart page={page()} loading={loading()} metric={metric()} bounds={bounds()} />
      </Card>
      <Card>
        <CardHeader title="Usage history" description={loading() && !page() ? "Loading" : page() ? `${countOf(page()?.summary.requests ?? 0, "record", "records")} · kept on this device` : page.error() ? "Could not load usage" : "Unavailable"} />
        <If when={(page()?.items.length ?? 0) > 0} else={
          <If when={filtered()} else={<Empty text={`No requests in the ${usageDateLabel(range()).toLowerCase()}. Requests appear here once your agents or tools use the Local API with protection on.`} />}>
            <Empty text="No requests match these filters."><OutlineButton label="Clear Filters" onPress={clearFilters} /></Empty>
          </If>
        }>
          <View>
            <Each of={page()?.items ?? []} key={(item) => item.id}>
              {(item, index) => (
                <View>
                  <If when={index() > 0}><Divider /></If>
                  <UsageRow activity={item()} onOpen={() => receipt.open(item())} />
                </View>
              )}
            </Each>
          </View>
        </If>
        <View class="flex-row flex-wrap items-center justify-center gap-3 pt-1">
          <View class="w-36">
            <Choice label="Rows per page" value={String(pageSize())} disabled={loading()}
              options={USAGE_PAGE_SIZES.map((size) => ({ value: String(size), label: String(size) }))}
              onChange={(value) => { const size = USAGE_PAGE_SIZES.find((entry) => String(entry) === value); if (size) update({ rows: size }); }} />
          </View>
          <IconButton label="Previous usage page" icon={icons.chevronLeft} disabled={loading() || cursors().length === 1} onPress={() => cursors.update((stack) => stack.slice(0, -1))} />
          <Text role="status" class="min-w-32 text-center text-sm text-neutral-500 dark:text-neutral-400">{position()}</Text>
          <IconButton label="Next usage page" icon={icons.chevronRight} disabled={loading() || !page()?.nextCursor} onPress={() => {
            const next = page()?.nextCursor;
            if (next) cursors.update((stack) => [...stack, next]);
          }} />
        </View>
      </Card>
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
          <View class={`min-w-40 flex-1 ${SURFACE}`}>
            <Stat label={stat().label} value={stat().value} detail={stat().detail} />
          </View>
        )}
      </Each>
    </View>
  );
}
