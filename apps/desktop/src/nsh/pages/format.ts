import { AGENTS, type RequestActivity, type Tone } from "../../shared/contracts";

import { formatCompact } from "../../shared/lib/format";
export { countOf, currency, formatCalendarDate, formatCompact, formatCount, formatDay, formatMoney, formatTimestamp } from "../../shared/lib/format";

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
