/** What the `pap-tui` native module's `snapshot()` returns, and how the screen presents it. */

export type Tone = "success" | "warning" | "danger" | "neutral";

export type Agent = {
  id: string;
  name: string;
  installed: boolean;
  connected: boolean;
  needsAttention: boolean;
};

export type Model = {
  id: string;
  name: string;
  kind: string;
  contextLength: number | null;
  tee: boolean;
};

export type Status = {
  protection: { phase: string; title: string; tone: Tone; protectedSince: number | null; verificationFailed: boolean };
  profile: { name: string; provider: string; serviceHost: string; credentialSaved: boolean } | null;
  endpoint: { localUrl: string | null; available: boolean };
  usage: {
    requests: number;
    inputTokens: number;
    outputTokens: number;
    costUsd: number;
    protected: number;
    blockedLocally: number;
    failedProof: number;
  };
  agents: Agent[] | null;
  models: Model[];
};

export type Snapshot = { service: "offline" } | { service: "unavailable" } | ({ service: "connected" } & Status);

/** Parses the module's JSON; anything unexpected reads as an unavailable service. */
export function parseSnapshot(json: string): Snapshot {
  try {
    const value = JSON.parse(json) as Snapshot;
    if (value.service === "offline" || value.service === "unavailable" || value.service === "connected") return value;
  } catch {
    // Fall through.
  }
  return { service: "unavailable" };
}

/** Models whose id, name or kind contain every word of the query, case-insensitively. */
export function filterModels(models: readonly Model[], query: string): Model[] {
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

export function formatContext(tokens: number | null): string {
  if (tokens === null) return "";
  return tokens >= 1000 ? `${Math.round(tokens / 1000)}k ctx` : `${tokens} ctx`;
}

export function agentState(agent: Agent): { label: string; tone: Tone } {
  if (agent.needsAttention) return { label: "Needs attention", tone: "warning" };
  if (agent.connected) return { label: "Connected", tone: "success" };
  if (agent.installed) return { label: "Not connected", tone: "neutral" };
  return { label: "Not installed", tone: "neutral" };
}

/** "since 14:05" for a Unix time in seconds, in the machine's time zone. */
export function formatSince(seconds: number | null): string {
  if (seconds === null) return "";
  const at = new Date(seconds * 1000);
  return `since ${at.toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit", hour12: false })}`;
}
