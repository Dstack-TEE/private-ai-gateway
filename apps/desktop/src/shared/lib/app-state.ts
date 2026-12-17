import type { DesktopApi, AppState } from "../contracts";

/**
 * The newer of two states. Reads, events and command results arrive in any
 * order; the states of one backend instance carry increasing sequences. A
 * disconnected state keeps the last sequence it saw, so it always applies.
 */
export function newerState(current: AppState | undefined, next: AppState): AppState {
  return current && next.backendConnected !== false && current.backendInstance === next.backendInstance
    && current.sequence > next.sequence ? current : next;
}

/**
 * Reads the state. An event or command result that arrives during the read
 * may be newer than the reply, so the reply applies only through
 * `newerState`. A state from another backend that arrives during the read
 * means that backend replaced the one that replied; it is kept, and its
 * events carry later changes.
 */
export async function readState(snapshot: () => AppState, api: Pick<DesktopApi, "getState">): Promise<AppState> {
  const before = snapshot();
  const reply = await api.getState();
  const current = snapshot();
  if (current && current !== before && current.backendInstance !== reply.backendInstance) return current;
  return newerState(current, reply);
}
