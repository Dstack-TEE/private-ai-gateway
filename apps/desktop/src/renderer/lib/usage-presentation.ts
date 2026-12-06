import { Ban, CircleStop, Shield, ShieldCheck, ShieldX, TriangleAlert } from "lucide-react";
import { AGENTS, type RequestActivity, type Tone } from "../../shared/contracts";
import { formatCompact } from "./format";

export function isStreamCancelled(activity: RequestActivity): boolean {
  // Existing usage records persist the verifier's cancellation detail.
  return activity.leftDevice && activity.verified === null && Boolean(activity.receiptId)
    && activity.detail === "Response stream was canceled or protection stopped; no complete response receipt was recorded.";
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

export function usageTokens(item: RequestActivity) {
  return item.inputTokens === undefined && item.outputTokens === undefined ? undefined : (item.inputTokens ?? 0) + (item.outputTokens ?? 0);
}

export function formatTokens(tokens: number): string {
  return formatCompact(tokens);
}

export function currency(value: number): string {
  const digits = value > 0 && value < 0.01 ? 4 : 2;
  return new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: digits, maximumFractionDigits: digits }).format(value);
}
