// Usage over time by model: stacked bars per day or month (`nsh/base/plot`),
// the hovered period's figures over the plot, and a legend under it.
import { computed, signal, Text, View, type JSX } from "nsh";
import { Bar, Grid, Plot, PlotAxis } from "nsh/base/plot";
import type { UsagePage } from "../../shared/contracts";
import { formatCompact, formatCount, formatMoney } from "./format";
import { modelChartData, parseDay, type ChartRow, type UsageMetric } from "./usage-data";

const shortDay = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const shortMonth = new Intl.DateTimeFormat(undefined, { month: "short", year: "numeric" });

export function formatUsageValue(metric: UsageMetric, value: number): string {
  return metric === "cost" ? formatMoney(value) : formatCount(value);
}

function periodLabel(period: string, monthly: boolean): string {
  const date = parseDay(monthly ? `${period}-01` : period);
  return date ? (monthly ? shortMonth : shortDay).format(date) : period;
}

/** The x axis' tick, as the React renderer's recharts axis writes it. */
const axisLabel = (period: string, monthly: boolean) => monthly ? period : period.slice(5);

/** Grid values at a "nice" step (1, 2 or 5 × 10^k) up to `top`. */
function ticks(top: number): number[] {
  if (top <= 0) return [];
  const raw = top / 4;
  const magnitude = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * magnitude).find((s) => s >= raw) ?? raw;
  const values: number[] = [];
  for (let value = step; value <= top + step / 1e6; value += step) values.push(Number(value.toPrecision(12)));
  return values;
}

export function UsageChart(props: { page?: UsagePage; loading: boolean; metric: UsageMetric; bounds: { start?: Date; end?: Date } }): JSX.Element {
  const hover = signal<number | null>(null);
  const chart = computed(() => modelChartData(props.page ?? { modelSeries: [], series: [], models: [] }, props.metric, props.bounds));
  const empty = () => props.page?.summary.requests === 0;
  const total = (row: ChartRow) => chart().series.reduce((sum, entry) => sum + Number(row[entry.key] ?? 0), 0);
  const top = computed(() => {
    const highest = Math.max(0, ...chart().rows.map(total));
    const grid = ticks(highest);
    return grid.length ? grid[grid.length - 1] : 1;
  });
  // Label about six periods so the axis stays readable at any width.
  const every = () => Math.max(1, Math.ceil(chart().rows.length / 7));
  const shown = () => chart().rows[hover() ?? chart().rows.length - 1];
  const yLabel = (value: number) => props.metric === "cost" ? `$${formatCompact(value)}` : formatCompact(value);
  const summary = () => {
    const row = shown();
    if (!row) return "";
    return `${periodLabel(row.period, chart().monthly)} · ${formatUsageValue(props.metric, total(row))}`;
  };
  return (
    <View class="gap-3">
      <If when={props.page} else={<View class="h-72 items-center justify-center"><Text class="text-sm text-neutral-500 dark:text-neutral-400">{props.loading ? "Loading usage…" : "Usage data unavailable."}</Text></View>}>
        <If when={!empty()}><Text class="text-xs text-neutral-500 dark:text-neutral-400" style={{ fontVariant: ["tabular-nums"] }}>{summary()}</Text></If>
        <Plot
          data={chart().rows}
          xScale={{ type: "band", paddingInner: 0.3, paddingOuter: 0.15, maxBandWidth: 48 }}
          yScale={{ type: "linear", domain: [0, top()] }}
          accessibilityLabel={`${props.metric} usage by model${chart().monthly ? " per month" : " per day"}`}
          accessibilityValue={{ text: summary() }}
          onHoverChange={({ index }) => hover.set(index)}
          class="mb-5 ml-12 h-[250px]"
        >
          <Grid y={empty() ? [0, 1] : ticks(top())} class="stroke-neutral-100 dark:stroke-neutral-800" />
          <Each of={chart().series} key={(entry) => entry.key}>
            {(entry) => (
              <Bar
                value={(row: ChartRow) => Number(row[entry().key] ?? 0)}
                stack="models"
                inactiveOpacity={0.45}
                style={{ fill: entry().color }}
              />
            )}
          </Each>
          <If when={!empty()}><PlotAxis placement="left" tickValues={ticks(top())} format={(value) => yLabel(value)} labelClass="w-12 pr-2 text-right text-xs text-neutral-500 dark:text-neutral-400" /></If>
          <PlotAxis format={(_, index) => index % every() === 0 ? axisLabel(chart().rows[index]?.period ?? "", chart().monthly) : ""} labelClass="pt-2 text-xs text-neutral-500 dark:text-neutral-400" />
        </Plot>
        <If when={empty()}>
          <Text class="text-sm text-neutral-500 dark:text-neutral-400">No usage in this range.</Text>
        </If>
        <If when={chart().series.length > 0}><View class="max-h-24 flex-row flex-wrap gap-x-4 gap-y-1.5 overflow-hidden">
          <Each of={chart().series} key={(entry) => entry.key}>
            {(entry) => (
              <View class="max-w-full flex-row items-center gap-1.5">
                <View class="size-2 rounded-full" style={{ backgroundColor: entry().color }} />
                <Text class="truncate text-xs text-neutral-600 dark:text-neutral-300">{entry().label}</Text>
                <If when={shown()}>
                  <Text class="text-xs text-neutral-900 dark:text-neutral-100" style={{ fontVariant: ["tabular-nums"] }}>{formatUsageValue(props.metric, Number(shown()?.[entry().key] ?? 0))}</Text>
                </If>
              </View>
            )}
          </Each>
        </View></If>
      </If>
    </View>
  );
}
