import { computed, resource, signal } from "nsh";
import { api, refresh, state } from "./session";

// The sheet and Overview can both be mounted when rotation succeeds. Invalidate
// both immediately, even if the state event or the following read fails.
const rotations = signal(0);

/** Only expose the key for the current service and revision. A resource keeps
 * its last value while reloading, which must not make an old key copyable. */
export function clientKeyView() {
  const revision = computed(() => {
    const current = state();
    if (current.backendConnected === false || current.clientKeyAvailable === false) return false;
    return JSON.stringify([current.backendInstance, current.clientKeyRevision, rotations()]);
  });
  const read = resource(revision, async (version) => ({ version, key: await api.getClientKey() }));
  const key = () => read()?.version === revision() && !read.loading() && !read.error() ? read()?.key : undefined;
  const revealed = signal<string | undefined>(undefined);
  const visible = () => Boolean(key()) && revealed() === key();
  return {
    key,
    visible,
    toggle: () => revealed.set(visible() ? undefined : key()),
    unavailable: () => !revision() || key() === "",
    error: read.error,
    async rotate() {
      const before = revision();
      revealed.set(await api.rotateClientKey());
      if (revision() === before) {
        rotations.update((count) => count + 1);
        await refresh();
      }
    },
  };
}
