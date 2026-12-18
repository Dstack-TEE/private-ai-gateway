// The Usage page's date ranges and chart rows, as the React renderer's
// `lib/usage-dates.ts` and `usage-chart.tsx` compute them, on plain `Date`s.
import type { UsagePage } from "../../shared/contracts";

export const DATE_PRESETS = {
  "24h": "Today",
  "7d": "Last 7 days",
  "30d": "Last 30 days",
  "90d": "Last 90 days",
  all: "All time",
} as const;

export type DatePreset = keyof typeof DATE_PRESETS;
/** A preset, or a custom range of local days written `yyyy-mm-dd`. */
export type UsageRange = { preset: DatePreset } | { preset: "custom"; from: string; to: string };

export const USAGE_PAGE_SIZES = [20, 50, 100] as const;
export type PageSize = (typeof USAGE_PAGE_SIZES)[number];

const startOfDay = (date: Date) => new Date(date.getFullYear(), date.getMonth(), date.getDate());
const addDays = (date: Date, days: number) => new Date(date.getFullYear(), date.getMonth(), date.getDate() + days);
const pad = (value: number) => String(value).padStart(2, "0");
export const dayKey = (date: Date) => `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;

/** A `yyyy-mm-dd` local day, or undefined when it names no real day. */
export function parseDay(value: string): Date | undefined {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (!match) return undefined;
  const date = new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  return dayKey(date) === value ? date : undefined;
}

/** The first and last local day of the range, and the query's `since`/`until` in Unix seconds. */
export function usageDateBounds(range: UsageRange, now = new Date()): { start?: Date; end?: Date; since?: number; until?: number } {
  if (range.preset === "all") return {};
  const custom = range.preset === "custom" ? { from: parseDay(range.from), to: parseDay(range.to) } : undefined;
  const end = startOfDay(custom?.to ?? now);
  const days = range.preset === "24h" ? 1 : range.preset === "7d" ? 7 : range.preset === "30d" ? 30 : 90;
  const start = custom?.from ? startOfDay(custom.from) : addDays(end, -(days - 1));
  return { start, end, since: Math.floor(start.getTime() / 1000), until: Math.floor(addDays(end, 1).getTime() / 1000) };
}

const rangeDay = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", year: "numeric" });

export function usageDateLabel(range: UsageRange): string {
  if (range.preset !== "custom") return DATE_PRESETS[range.preset];
  const from = parseDay(range.from);
  const to = parseDay(range.to);
  return from && to ? `${rangeDay.format(from)} – ${rangeDay.format(to)}` : "Custom range";
}

export type UsageMetric = "tokens" | "cost" | "requests";

/** The theme's `chart-1`…`chart-10` tokens; unknown and other models take `chart-other`. */
const SERIES_COLORS = ["chart-1", "chart-2", "chart-3", "chart-4", "chart-5", "chart-6", "chart-7", "chart-8", "chart-9", "chart-10"] as const;
export type ChartColor = (typeof SERIES_COLORS)[number] | "chart-other";
const OTHER_COLOR: ChartColor = "chart-other";

export interface ChartSeries { key: string; label: string; color: ChartColor }
export type ChartRow = { period: string } & Record<string, number | string>;

/**
 * Rows of the stacked bar chart: one per day (per month beyond 90 days) in the
 * range, each with every series' value. The ten largest models get their own
 * series and the rest are Other; colors follow the sorted model names, so a
 * model keeps its color across filters.
 */
export function modelChartData(page: Pick<UsagePage, "modelSeries" | "series" | "models">, metric: UsageMetric, bounds: { start?: Date; end?: Date }): { rows: ChartRow[]; series: ChartSeries[]; monthly: boolean } {
  const amount = (point: UsagePage["modelSeries"][number]) => metric === "cost" ? point.costUsd : metric === "tokens" ? point.tokens : point.requests;
  const totals = new Map<string | null, number>();
  for (const point of page.modelSeries) totals.set(point.model, (totals.get(point.model) ?? 0) + amount(point));
  const models = [...totals.entries()]
    .filter(([, total]) => total > 0)
    .sort(([a, aTotal], [b, bTotal]) => bTotal - aTotal || (a ?? "").localeCompare(b ?? ""))
    .map(([model]) => model);
  const colorDomain = [...new Set([...page.models, ...models.filter((model): model is string => model !== null)])].sort();
  const series: ChartSeries[] = models.slice(0, 10).map((model, index) => ({
    key: `model${index}`,
    label: model ?? "Unknown model",
    color: model === null ? OTHER_COLOR : SERIES_COLORS[colorDomain.indexOf(model) % SERIES_COLORS.length],
  }));
  if (models.length > 10) series.push({ key: "other", label: "Other", color: OTHER_COLOR });
  const keyOf = new Map(models.map((model, index) => [model, index < 10 ? `model${index}` : "other"]));
  const today = startOfDay(new Date());
  // SQLite groups matching requests by the service's local day. At either
  // edge that can be a different date from the browser's date for the request.
  const first = parseDay(page.series[0]?.day ?? "");
  const last = parseDay(page.series.at(-1)?.day ?? "");
  let start = bounds.start ?? first ?? today;
  let end = bounds.end ?? today;
  if (first && first < start) start = first;
  if (last && last > end) end = last;
  const monthly = (end.getTime() - start.getTime()) / 86_400_000 >= 90;
  const rows = new Map<string, ChartRow>();
  const empty = () => Object.fromEntries(series.map((entry) => [entry.key, 0]));
  for (let day = start; day <= end; day = monthly ? new Date(day.getFullYear(), day.getMonth() + 1, 1) : addDays(day, 1)) {
    const period = monthly ? dayKey(day).slice(0, 7) : dayKey(day);
    if (!rows.has(period)) rows.set(period, { period, ...empty() });
  }
  for (const point of page.modelSeries) {
    const row = rows.get(monthly ? point.day.slice(0, 7) : point.day);
    const key = keyOf.get(point.model);
    if (!row || !key) continue;
    row[key] = Number(row[key] ?? 0) + amount(point);
  }
  return { rows: [...rows.values()], series, monthly };
}
