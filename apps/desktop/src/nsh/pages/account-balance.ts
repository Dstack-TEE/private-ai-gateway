import { computed, effect, lifecycle, type ResourceControls } from "nsh";
import type { AccountBalance, AccountFunding, ServiceProvider } from "../../shared/contracts";

const resetDate = new Intl.DateTimeFormat(undefined, {
  month: "short", day: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short",
});

/** Phala can report a plan or its reset time without usage; other providers' usage line needs the figure. */
export function weeklyUsage(balance: AccountBalance, provider: ServiceProvider): string | undefined {
  if (provider !== "phala" && !balance.subscriptionInactive && balance.usedPercent == null) return balance.planName ?? undefined;
  const used = balance.usedPercent == null ? undefined : `Weekly usage · ${balance.usedPercent}% used`;
  const usage = balance.subscriptionInactive ? "Subscription inactive" : [balance.planName, used].filter(Boolean).join(" · ");
  const reset = balance.resetsAt ? Date.parse(balance.resetsAt) : NaN;
  return [usage, Number.isFinite(reset) ? `Resets ${resetDate.format(reset)}` : undefined].filter(Boolean).join("\n") || undefined;
}

type ConfirmedBilling = { key: unknown; funding: AccountFunding; overflowToCredits?: boolean | null };

/**
 * The billing the account last reported for a credential. A key's billing never
 * changes, so a refresh that fails or omits it keeps the last report, and only
 * another credential starts over.
 */
export function confirmedBilling(credential: () => unknown, balance: () => AccountBalance | null | undefined) {
  return computed<ConfirmedBilling | undefined>((previous: ConfirmedBilling | undefined) => {
    const key = credential();
    const current = balance();
    const kept = previous?.key === key ? previous : undefined;
    return current?.funding
      ? { key, funding: current.funding, overflowToCredits: current.overflowToCredits ?? kept?.overflowToCredits }
      : kept;
  });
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
