import { effect, lifecycle, type ResourceControls } from "nsh";
import type { AccountBalance } from "../../shared/contracts";

const resetDate = new Intl.DateTimeFormat(undefined, {
  month: "short", day: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short",
});

export function weeklyUsage(balance: AccountBalance): string | undefined {
  if (!balance.subscriptionInactive && balance.usedPercent == null) return balance.planName ?? undefined;
  const plan = balance.planName ? `${balance.planName} · ` : "";
  const usage = balance.subscriptionInactive ? "Subscription inactive" : `${plan}Weekly usage · ${balance.usedPercent}% used`;
  const reset = balance.resetsAt ? Date.parse(balance.resetsAt) : NaN;
  return Number.isFinite(reset) ? `${usage}\nResets ${resetDate.format(reset)}` : usage;
}

/** Refresh after returning from billing and once a minute while the account is visible. */
export function followBalance<T>(enabled: () => boolean, balances: ResourceControls<T>) {
  let active = lifecycle() === "active";
  effect(() => {
    const wasActive = active;
    active = lifecycle() === "active";
    if (!active || !enabled() || balances.loading()) return;
    if (!wasActive) {
      balances.refetch();
      return;
    }
    const timer = setTimeout(balances.refetch, 60_000);
    return () => clearTimeout(timer);
  });
}
