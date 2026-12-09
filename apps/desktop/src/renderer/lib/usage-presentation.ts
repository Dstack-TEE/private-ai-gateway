import { Ban, CircleStop, Shield, ShieldCheck, ShieldX, TriangleAlert } from "lucide-react";
import { AGENTS, type RequestActivity, type Tone } from "../../shared/contracts";
import { formatCompact } from "./format";

export function isStreamCancelled(activity: RequestActivity): boolean {
  return activity.leftDevice && activity.verified === null && Boolean(activity.receiptId)
    && activity.responseInterruption === "clientCancelled";
}

export function outcomeOf(activity: RequestActivity): { label: string; tone: Tone; icon: typeof ShieldCheck } {
  if (!activity.leftDevice) return { label: "Blocked locally", tone: "neutral", icon: Ban };
  if (isStreamCancelled(activity)) return { label: "Cancelled", tone: "neutral", icon: CircleStop };
  if (activity.verified === false) return { label: "Verification failed", tone: "danger", icon: TriangleAlert };
  if (activity.status < 200 || activity.status >= 300) return { label: "Upstream failed", tone: "danger", icon: TriangleAlert };
  if (activity.verified === true) return { label: "Protected", tone: "success", icon: ShieldCheck };
  if (activity.receiptId) return { label: "Receipt not verified", tone: "warning", icon: Shield };
  return { label: "Receipt unavailable", tone: "warning", icon: ShieldX };
}

/** The client a usage record names: an agent, or the Local API's own key. */
export function agentName(id?: string): string {
  if (id === "local-tools") return "Local API";
  return AGENTS.find((agent) => agent.id === id)?.name ?? id ?? "Unknown client";
}

export function usageTokens(item: Pick<RequestActivity, "inputTokens" | "outputTokens">) {
  return item.inputTokens === undefined && item.outputTokens === undefined ? undefined : (item.inputTokens ?? 0) + (item.outputTokens ?? 0);
}

export function formatTokens(tokens: number): string {
  return formatCompact(tokens);
}

/** A billed audio duration such as "45s", "2m 05s" or "1h 02m 05s", as the RedPill web usage table writes it. */
export function formatAudioDuration(totalSeconds: number): string {
  const seconds = Math.max(Math.round(totalSeconds), 0);
  if (seconds < 60) return `${seconds}s`;
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const remainder = String(seconds % 60).padStart(2, "0");
  if (hours === 0) return `${minutes}m ${remainder}s`;
  return `${hours.toLocaleString()}h ${String(minutes).padStart(2, "0")}m ${remainder}s`;
}

type UsageFigures = Pick<RequestActivity, "inputTokens" | "outputTokens" | "imageCount" | "audioSeconds" | "speechCharacters">;

/** Whether a record or summary reports billed images or audio. */
export function hasMediaUsage(item: UsageFigures): boolean {
  return (item.imageCount ?? 0) > 0 || (item.audioSeconds ?? 0) > 0 || (item.speechCharacters ?? 0) > 0;
}

/**
 * What a record or summary used, each as a figure and its unit: billed
 * images and audio, then tokens. As on the RedPill web, a media request's
 * zero token counts are left out; nothing missing is estimated.
 */
export function usageParts(item: UsageFigures): { value: string; unit: string }[] {
  const parts: { value: string; unit: string }[] = [];
  if (item.imageCount) parts.push({ value: item.imageCount.toLocaleString(), unit: item.imageCount === 1 ? "image" : "images" });
  if (item.audioSeconds) parts.push({ value: formatAudioDuration(item.audioSeconds), unit: "audio" });
  if (item.speechCharacters) parts.push({ value: item.speechCharacters.toLocaleString(), unit: "characters" });
  const tokens = usageTokens(item);
  if (tokens !== undefined && (tokens > 0 || parts.length === 0)) parts.push({ value: formatTokens(tokens), unit: "tokens" });
  return parts;
}

/** The billed images and audio of a summary, such as "2 images · 1m 05s audio"; each figure stays on one line. */
export function formatMediaUsage(summary: Pick<UsageFigures, "imageCount" | "audioSeconds" | "speechCharacters">): string {
  return usageParts({ imageCount: summary.imageCount, audioSeconds: summary.audioSeconds, speechCharacters: summary.speechCharacters }).map((part) => `${part.value} ${part.unit}`.replaceAll(" ", "\u00a0")).join(" · ");
}

const cents = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 2 });
// Two significant digits, which below $0.0995 (where they would round to
// $0.1) always show at least cents.
const small = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", maximumSignificantDigits: 2 });

/** A US dollar amount: cents from $0.10, two significant digits below, so a small cost reads as itself ($0.015, $0.000035). */
export function currency(value: number): string {
  return value !== 0 && Math.abs(value) < 0.0995 ? small.format(value) : cents.format(value);
}
