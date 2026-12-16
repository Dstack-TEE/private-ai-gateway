// Formatting shared by the pages, as the React renderer's `lib/format.ts` and
// `lib/usage-presentation.ts` write figures, so both UIs agree.
import { AGENTS, type RequestActivity, type Tone } from "../../shared/contracts";

const dayFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const utcDateFormat = new Intl.DateTimeFormat(undefined, { year: "numeric", month: "short", day: "numeric", timeZone: "UTC" });
const timeFormat = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const dateTimeFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
const compactFormat = new Intl.NumberFormat(undefined, { notation: "compact" });
const countFormat = new Intl.NumberFormat();
const currencyFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 6 });
const centsFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD" });
const significantFormat = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumSignificantDigits: 4 });

/**
 * A count with its noun in the matching form: "1 record", "2,048 records".
 * English only, as the UI is; NSH's engine has no `Intl.PluralRules`.
 */
export function countOf(count: number, one: string, other: string): string {
  return `${count.toLocaleString()} ${count === 1 ? one : other}`;
}

/** A time of day, or with `date` the day and time, of a millisecond timestamp. */
export function formatTimestamp(value: number, date = false): string {
  return (date ? dateTimeFormat : timeFormat).format(value);
}

export function formatDay(value: number): string {
  return dayFormat.format(value);
}

/** The calendar date a UTC-midnight millisecond timestamp names. */
export function formatCalendarDate(value: number): string {
  return utcDateFormat.format(value);
}

export function formatCompact(value: number): string {
  return compactFormat.format(value);
}

export function formatCount(value: number): string {
  return countFormat.format(value);
}

/** A price or one request's cost, exact to six decimals and at least two. */
export function currency(value: number): string {
  return currencyFormat.format(value);
}

/** A balance or a total: cents from $1 up, four significant digits below. */
export function formatMoney(value: number): string {
  const fraction = significantFormat.formatToParts(value).find((part) => part.type === "fraction")?.value ?? "";
  return Math.abs(value) < 1 && fraction.length > 2 ? significantFormat.format(value) : centsFormat.format(value);
}

export function formatTokens(tokens: number): string {
  return formatCompact(tokens);
}

/** Elapsed time of a session as `h:mm:ss`. */
export function elapsed(seconds: number): string {
  const h = Math.floor(seconds / 3600);
  const m = String(Math.floor((seconds % 3600) / 60)).padStart(2, "0");
  const s = String(seconds % 60).padStart(2, "0");
  return `${h}:${m}:${s}`;
}

/** A billed audio duration such as "45s", "2m 05s" or "1h 02m 05s". */
export function formatAudioDuration(totalSeconds: number): string {
  const seconds = Math.max(Math.round(totalSeconds), 0);
  if (seconds < 60) return `${seconds}s`;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const remainder = String(seconds % 60).padStart(2, "0");
  if (hours === 0) return `${minutes}m ${remainder}s`;
  return `${hours.toLocaleString()}h ${String(minutes).padStart(2, "0")}m ${remainder}s`;
}

export function isStreamCancelled(activity: RequestActivity): boolean {
  return activity.leftDevice && activity.verified === null && Boolean(activity.receiptId)
    && activity.responseInterruption === "clientCancelled";
}

export function outcomeOf(activity: RequestActivity): { label: string; tone: Tone } {
  if (!activity.leftDevice) return { label: "Blocked locally", tone: "neutral" };
  if (isStreamCancelled(activity)) return { label: "Cancelled", tone: "neutral" };
  if (activity.verified === false) return { label: "Verification failed", tone: "danger" };
  if (activity.status < 200 || activity.status >= 300) return { label: "Upstream failed", tone: "danger" };
  if (activity.verified === true) return { label: "Protected", tone: "success" };
  if (activity.receiptId) return { label: "Receipt not verified", tone: "warning" };
  return { label: "Receipt unavailable", tone: "warning" };
}

/** The client a usage record names: an agent, or the Local API's own key. */
export function agentName(id?: string): string {
  if (id === "local-tools") return "Local API";
  return AGENTS.find((agent) => agent.id === id)?.name ?? id ?? "Unknown client";
}

type UsageFigures = Pick<RequestActivity, "inputTokens" | "outputTokens" | "imageCount" | "audioSeconds" | "speechCharacters">;

export function usageTokens(item: Pick<RequestActivity, "inputTokens" | "outputTokens">): number | undefined {
  return item.inputTokens === undefined && item.outputTokens === undefined ? undefined : (item.inputTokens ?? 0) + (item.outputTokens ?? 0);
}

export function hasMediaUsage(item: UsageFigures): boolean {
  return (item.imageCount ?? 0) > 0 || (item.audioSeconds ?? 0) > 0 || (item.speechCharacters ?? 0) > 0;
}

/** Billed images and audio, then tokens, each as a figure and its unit. */
export function usageParts(item: UsageFigures): { value: string; unit: string }[] {
  const parts: { value: string; unit: string }[] = [];
  if (item.imageCount) parts.push({ value: item.imageCount.toLocaleString(), unit: item.imageCount === 1 ? "image" : "images" });
  if (item.audioSeconds) parts.push({ value: formatAudioDuration(item.audioSeconds), unit: "audio" });
  if (item.speechCharacters) parts.push({ value: item.speechCharacters.toLocaleString(), unit: "characters" });
  const tokens = usageTokens(item);
  if (tokens !== undefined && (tokens > 0 || parts.length === 0)) parts.push({ value: formatTokens(tokens), unit: "tokens" });
  return parts;
}

/** The billed media of a summary, such as "2 images · 1m 05s audio". */
export function formatMediaUsage(summary: Pick<UsageFigures, "imageCount" | "audioSeconds" | "speechCharacters">): string {
  return usageParts({ imageCount: summary.imageCount, audioSeconds: summary.audioSeconds, speechCharacters: summary.speechCharacters })
    .map((part) => `${part.value} ${part.unit}`).join(" · ");
}
