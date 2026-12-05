import { queryOptions } from "@tanstack/react-query";
import type { AccountBalanceTarget, DesktopApi, ServiceProvider } from "../../shared/contracts";

/** The account behind a profile's credential, or behind a sign-in. */
export type BalanceIdentity = {
  provider: ServiceProvider;
  target: AccountBalanceTarget;
  credentialRef?: string;
  gatewayUrl?: string;
};

export function balanceCacheKey({ provider, target, credentialRef, gatewayUrl }: BalanceIdentity) {
  const id = target.kind === "login" ? target.id : target.profileId;
  return `${provider}:${target.kind}:${id}:${credentialRef ?? ""}:${gatewayUrl ?? ""}`;
}

export function accountBalanceQuery(identity: BalanceIdentity, getAccountBalance: DesktopApi["getAccountBalance"]) {
  return queryOptions({
    queryKey: ["account-balance", balanceCacheKey(identity)],
    queryFn: () => getAccountBalance(identity.target),
    staleTime: 30_000,
    retry: false,
    meta: identity.gatewayUrl === undefined ? { errorTitle: "Could not read the account balance" } : undefined,
  });
}
