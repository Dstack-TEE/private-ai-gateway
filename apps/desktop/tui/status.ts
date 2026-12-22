import type { AgentStatus, ModelSummary, Tone } from "../src/shared/contracts.generated";

export function serviceHost(url: string): string {
  const authority = url.replace(/^.*?:\/\//, "").split(/[/?#]/)[0];
  return authority.slice(authority.lastIndexOf("@") + 1);
}

/** Models whose id, name or kind contain every word of the query, case-insensitively. */
export function filterModels(models: readonly ModelSummary[], query: string): ModelSummary[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return [...models];
  return models.filter((model) => {
    const text = `${model.id} ${model.name} ${model.kind}`.toLowerCase();
    return words.every((word) => text.includes(word));
  });
}

export function formatCount(value: number): string {
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}M`;
  if (value >= 10_000) return `${Math.round(value / 1000)}k`;
  return value.toLocaleString("en-US");
}

export function formatCost(value: number): string {
  return value > 0 && value < 0.01 ? "<$0.01" : `$${value.toFixed(2)}`;
}

export function formatContext(tokens?: number): string {
  if (tokens == null) return "";
  return tokens >= 1000 ? `${Math.round(tokens / 1000)}k ctx` : `${tokens} ctx`;
}

export function agentState(agent: AgentStatus): { label: string; tone: Tone } {
  if (agent.attention || agent.error) return { label: "Needs attention", tone: "warning" };
  if (agent.authorized) return { label: "Authorized", tone: "success" };
  if (agent.connected) return { label: "Connected", tone: "success" };
  if (agent.recorded) return { label: "Suspended", tone: "warning" };
  if (agent.installed) return { label: "Not connected", tone: "neutral" };
  return { label: "Not installed", tone: "neutral" };
}

/** "since 14:05" for a Unix time in seconds, in the machine's time zone. */
export function formatSince(seconds?: number): string {
  if (seconds == null) return "";
  const at = new Date(seconds * 1000);
  return `since ${at.toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit", hour12: false })}`;
}
