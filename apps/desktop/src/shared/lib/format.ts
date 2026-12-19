import type { ListenConfig } from "../contracts";

export function maskClientKey(key: string): string {
  if (!key) return "Unavailable";
  const prefix = key.startsWith("sk-pap-") ? "sk-pap-" : "";
  return `${prefix}${"•".repeat(12)}`;
}

export function localEndpoint(config: ListenConfig): string | undefined {
  const host = config.clientHost?.trim() || config.listenAddress.trim();
  if (!host || !Number.isInteger(config.port) || config.port < 1 || config.port > 65_535) return undefined;
  const wrapped = host.includes(":") && !host.startsWith("[") ? `[${host}]` : host;
  return `http://${wrapped}:${config.port}`;
}


/** A count with its noun in the matching form: "1 record", "2,048 records". */
export function countOf(count: number, one: string, other: string): string {
  return `${count.toLocaleString()} ${Math.abs(count) === 1 ? one : other}`;
}

export function serviceHost(value: string): string {
  try {
    return new URL(value).host;
  } catch {
    return value;
  }
}

export function hardwareName(value: string): string {
  return value.toLowerCase() === "tdx" ? "Intel TDX" : value.toUpperCase();
}

export function trustName(value: string): string {
  return value === "hardware_verified" ? "Hardware verified" : value.replaceAll("_", " ");
}

export function shorten(value: string, length: number): string {
  if (value.length <= length) {
    return value;
  }
  const half = Math.floor((length - 3) / 2);
  return `${value.slice(0, half)}...${value.slice(-half)}`;
}

export function parentDirectory(value: string): string {
  const separator = Math.max(value.lastIndexOf("/"), value.lastIndexOf("\\"));
  return separator > 0 ? value.slice(0, separator) : value;
}

// One formatter of each kind, in the user's locale, for the dates, times and
// abbreviated figures the window shows, so a list, a table and a chart agree.
const dayFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", year: "numeric" });
const utcDateFormat = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" });
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dateTimeFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
const compactFormat = new Intl.NumberFormat(undefined, { notation: "compact" });
const countFormat = new Intl.NumberFormat();
const currencyFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 6 });
const centsFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD" });
const significantFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumSignificantDigits: 4 });

/** A time of day, or with `date` the day and time, of a millisecond timestamp. */
export function formatTimestamp(value: number, date = false): string {
  return (date ? dateTimeFormat : timeFormat).format(value);
}

/** The local date of a millisecond timestamp, including the year. */
export function formatDay(value: number): string {
  return dayFormat.format(value);
}

/** The calendar date a UTC-midnight millisecond timestamp names, such as a model's deprecation date, in any time zone. */
export function formatCalendarDate(value: number): string {
  return utcDateFormat.format(value);
}

/** A figure abbreviated for a summary or an axis, to two significant digits: 0.02, 950, 9K, 1.5M. */
export function formatCompact(value: number): string {
  return compactFormat.format(value);
}

/** A price or one request's cost, exact to six decimals and at least two: $0.40, $0.000035. The CLI's `usd` writes the same figures. */
export function currency(value: number): string {
  return currencyFormat.format(value);
}

/**
 * A US dollar amount for a balance or a total, short enough for a button or a
 * card: cents from $1 up ($14,022.58), and below $1 up to four significant
 * digits but never fewer than two decimals ($0.2146, $0.000123, $0.50). The
 * CLI's `usd_amount` writes the same figures.
 */
export function formatMoney(value: number): string {
  // Four significant digits only where cents would lose a sub-dollar amount.
  const fraction = significantFormat.formatToParts(value).find((part) => part.type === "fraction")?.value ?? "";
  return Math.abs(value) < 1 && fraction.length > 2 ? significantFormat.format(value) : centsFormat.format(value);
}

/** What the usage chart plots. */
export type UsageMetric = "tokens" | "cost" | "requests";

/** A value of the usage chart's metric, as its tooltip and table show it: a cost as the Cost card writes it, a count in full. */
export function formatCount(value: number): string {
  return countFormat.format(value);
}

export function formatUsageValue(metric: UsageMetric, value: number): string {
  return metric === "cost" ? formatMoney(value) : formatCount(value);
}
