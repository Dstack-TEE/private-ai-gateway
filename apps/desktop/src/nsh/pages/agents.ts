// Overview and Agents share a live list. Only Enable requests access to Home.
import { cleanup, computed, effect, signal, untracked } from "nsh";
import { agentIntegrationsLocked, completeAgentStatuses, readAgentIntegrations, supportedAgentStatuses } from "../../shared/lib/agent-integrations";
import type { AgentAccessStatus, AgentStatus } from "../../shared/contracts";
import { api, capabilities, notify, report, state } from "../session";

/** The agent whose background service keeps the settings it started with. */
export const SERVICE_AGENT = "codex";

const agents = signal<AgentStatus[]>(supportedAgentStatuses());
const access = signal<AgentAccessStatus | undefined>(undefined);
const loaded = signal(false);
const failures = signal(0);
const authorizing = signal(false);
/** Connection changes under way, by agent: what each asks for. */
const pending = signal<Record<string, boolean>>({});
/** Codex's service still runs with its old settings and the user may stop it. */
const serviceStopOffered = signal(false);
let generation = 0;
/** Changes when the shared list is cleared, so a change finishing afterwards writes nothing. */
let epoch = 0;
let followers = 0;

/** Forgets what was read, as a sign-out or the last page leaving must. */
function reset(): void {
  generation++;
  epoch++;
  agents.set(supportedAgentStatuses());
  access.set(undefined);
  loaded.set(false);
  failures.set(0);
  authorizing.set(false);
  pending.set({});
  serviceStopOffered.set(false);
}

const requiresAuthorization = () => capabilities.sandboxHomeAccess;

async function read(enable = false): Promise<void> {
  const run = ++generation;
  try {
    const result = await readAgentIntegrations(api, requiresAuthorization(), enable);
    if (run !== generation) return;
    access.set(result.accessStatus);
    agents.set(completeAgentStatuses(result.agents));
    failures.set(0);
  } catch (error) {
    if (run !== generation) return;
    failures.update((count) => count + 1);
    if (enable) report(error);
  } finally {
    if (run === generation) loaded.set(true);
  }
}

/**
 * Starts following the backend for as long as the calling page shows. The
 * pages share one list; once none shows (a sign-out unmounts them all) it is
 * cleared. A page switch mounts the next page right after the last one goes,
 * so the check waits a microtask and keeps the list across it.
 */
export function followAgents(): void {
  followers++;
  cleanup(() => {
    followers--;
    queueMicrotask(() => {
      if (followers === 0) reset();
    });
  });
  const revision = computed(() => {
    const current = state();
    if (current.backendConnected === false) return undefined;
    return JSON.stringify([current.backendInstance, current.agentsRevision, current.catalog?.revision, current.protection.phase === "protected"]);
  });
  effect(() => {
    if (revision() !== undefined) untracked(() => void read());
  });
  effect(() => {
    const attempts = failures();
    if (!attempts || revision() === undefined) return;
    const delay = Math.min(1000 * 2 ** (attempts - 1), 30_000);
    const timer = setTimeout(() => void read(), delay);
    return () => clearTimeout(timer);
  });
  cleanup(api.onAgentsChange(() => void read()));
}

export const agentsView = {
  agents: () => agents(),
  access: () => (requiresAuthorization() ? access() : "authorized") as AgentAccessStatus | undefined,
  authorizing: () => authorizing(),
  pending: () => pending(),
  serviceStopOffered: () => serviceStopOffered(),
  /** Why the agents can't be listed yet: access is being checked, required or granted. */
  detectionLabel: (): string | undefined => {
    const status = agentsView.access();
    return status === "authorized" ? undefined : authorizing() ? "Waiting for access" : status ? "Access required" : "Checking access";
  },
  /** No detection result has arrived yet, and none has failed. */
  detecting: () => !loaded() && !failures() && state().backendConnected !== false,
  problem: () => failures() > 0 || state().backendConnected === false,
  locked: () => agentIntegrationsLocked(agentsView.access(), authorizing()) || state().backendConnected === false,
};

export function setServiceStopOffer(show: boolean) {
  serviceStopOffered.set(show);
}

/** The only action that requests Home access. */
export async function requestAccess(): Promise<void> {
  if (!requiresAuthorization() || authorizing()) return;
  const started = epoch;
  authorizing.set(true);
  try {
    await read(true);
  } finally {
    if (started === epoch) authorizing.set(false);
  }
}

/** Connects or disconnects one agent with the backend's own preview; one change per agent at a time. */
export async function setConnection(agent: AgentStatus, connect: boolean): Promise<void> {
  if (agent.id in pending()) return;
  pending.update((current) => ({ ...current, [agent.id]: connect }));
  const started = epoch;
  try {
    const status = await api.setAgentConnection(agent.id, connect);
    if (started !== epoch) return;
    agents.update((list) => list.map((entry) => entry.id === status.id ? status : entry));
    notify(`${agent.name} ${connect ? "connected" : "disconnected"}.`);
    if (agent.id === SERVICE_AGENT && await api.agentServiceRunning(agent.id).catch(() => false) && started === epoch) serviceStopOffered.set(true);
  } catch (error) {
    if (started === epoch) report(error);
  } finally {
    // After a reset the list is someone else's: leave it as it is.
    if (started === epoch) {
      pending.update((current) => {
        const next = { ...current };
        delete next[agent.id];
        return next;
      });
      void read();
    }
  }
}

/** Stops Codex's background service, ending its running sessions; the next Codex run starts it with the new settings. */
export async function stopService(): Promise<void> {
  serviceStopOffered.set(false);
  try {
    await api.stopAgentService(SERVICE_AGENT);
    notify("Codex's background service stopped.");
  } catch (error) {
    report(error);
  }
}

export async function openWebsite(agent: AgentStatus): Promise<void> {
  try {
    await api.openAgentWebsite(agent.id);
  } catch (error) {
    report(error);
  }
}

/** The state a row shows, from the change under way to the agent's own. */
export function presence(agent: AgentStatus, detectionLabel: string | undefined): { label: string; tone: "success" | "warning" | "danger" | "neutral" } {
  const change = pending()[agent.id];
  if (detectionLabel) return { label: detectionLabel, tone: "neutral" };
  if (change !== undefined) return { label: change ? "Connecting…" : "Disconnecting…", tone: "neutral" };
  if (!agent.installed) return { label: "Not detected", tone: "neutral" };
  if (agent.attention) return { label: "Needs attention", tone: "warning" };
  if (agent.error) return { label: "Error", tone: "danger" };
  if (agent.connected) return { label: "Connected", tone: "success" };
  // Saved, its own configuration restored until protection resumes.
  if (agent.recorded) return { label: "Inactive", tone: "neutral" };
  return { label: "Not connected", tone: "neutral" };
}
