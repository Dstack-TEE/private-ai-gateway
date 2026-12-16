// The Usage page's filters in the web UI's address, as the React web UI keeps
// them (`validateUsageSearch` in `renderer/lib/usage-dates.ts` on TanStack
// Router's search): `/usage?agent=…&model=…&range=30d&rows=50`, or a custom
// range as `from=yyyy-mm-dd&to=yyyy-mm-dd`. Defaults stay out of the address,
// so a deep link of the old web UI opens the same view.
import { DATE_PRESETS, dayKey, parseDay, USAGE_PAGE_SIZES, type DatePreset, type PageSize, type UsageRange } from "./usage-data";

export interface UsageFilters {
  agent: string;
  model: string;
  range: UsageRange;
  rows: PageSize;
}

export const DEFAULT_FILTERS: UsageFilters = { agent: "", model: "", range: { preset: "7d" }, rows: 20 };

/**
 * TanStack Router writes each search value as JSON when it would otherwise
 * read back as another type (`rows=50`, `agent=%22123%22`), and reads each one
 * by parsing it as JSON when it can.
 */
function decode(raw: string | null): unknown {
  if (raw === null) return undefined;
  try {
    return JSON.parse(raw) as unknown;
  } catch {
    return raw;
  }
}

function encode(value: string | number): string {
  if (typeof value === "number") return String(value);
  try {
    JSON.parse(value);
    return JSON.stringify(value);
  } catch {
    return value;
  }
}

// An identifier such as `123` arrives as a number once decoded.
function text(value: unknown): string {
  return typeof value === "string" ? value : typeof value === "number" && Number.isFinite(value) ? String(value) : "";
}

const isPreset = (value: unknown): value is DatePreset => typeof value === "string" && Object.hasOwn(DATE_PRESETS, value);

/** The filters a query string names; anything invalid falls back to its default. */
export function parseUsageSearch(search: string): UsageFilters {
  const params = new URLSearchParams(search);
  const read = (key: string) => decode(params.get(key));
  const from = text(read("from"));
  const to = text(read("to"));
  const fromDay = parseDay(from);
  const toDay = parseDay(to);
  const range = read("range");
  const rows = read("rows");
  return {
    agent: text(read("agent")),
    model: text(read("model")),
    range: fromDay && toDay && fromDay <= toDay
      ? { preset: "custom", from: dayKey(fromDay), to: dayKey(toDay) }
      : isPreset(range) ? { preset: range } : DEFAULT_FILTERS.range,
    rows: USAGE_PAGE_SIZES.find((size) => size === rows) ?? DEFAULT_FILTERS.rows,
  };
}

/** The query string of the filters, without the defaults; empty for the default view. */
export function formatUsageSearch(filters: UsageFilters): string {
  const params = new URLSearchParams();
  if (filters.agent) params.set("agent", encode(filters.agent));
  if (filters.model) params.set("model", encode(filters.model));
  if (filters.range.preset === "custom") {
    params.set("from", filters.range.from);
    params.set("to", filters.range.to);
  } else if (filters.range.preset !== DEFAULT_FILTERS.range.preset) {
    params.set("range", filters.range.preset);
  }
  if (filters.rows !== DEFAULT_FILTERS.rows) params.set("rows", encode(filters.rows));
  const query = params.toString();
  return query ? `?${query}` : "";
}

export const USAGE_PATH = "/usage";
