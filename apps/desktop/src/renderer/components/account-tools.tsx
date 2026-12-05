import { useId } from "react";
import { ArrowLeftRight, Ellipsis, ExternalLink } from "lucide-react";
import type { AccountBalance, AccountBalanceTarget, AccountFunding, AccountImages, AccountScope, ServiceProvider } from "../../shared/contracts";
import { queryOptions, useMutation, useQuery } from "@tanstack/react-query";
import { currency } from "../lib/usage-presentation";
import { Avatar, AvatarFallback, AvatarImage } from "./ui/avatar";
import { Button } from "./ui/button";
import { Hint } from "./hint";
import { useReportFailure } from "./confirm";
import { Item, ItemActions, ItemContent, ItemTitle } from "./ui/item";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "./ui/dropdown-menu";

import { desktopApi, distributionCapabilities } from "../lib/environment";

/** Whose balance: the account behind a profile's credential, or behind a sign-in. */
type BalanceIdentity = {
  provider: ServiceProvider;
  target: AccountBalanceTarget;
  credentialRef?: string;
  gatewayUrl?: string;
};

type Props = {
  provider: ServiceProvider;
  balance?: AccountBalance | null;
  busy: boolean;
  funding?: AccountFunding;
  scope?: AccountScope;
  images?: AccountImages;
  onSignIn?(): void;
  /** Presents a failure to open an account page. */
  onError(error: unknown): void;
  disabled?: boolean;
};

export function balanceCacheKey({ provider, target, credentialRef, gatewayUrl }: BalanceIdentity) {
  const id = target.kind === "login" ? target.id : target.profileId;
  return `${provider}:${target.kind}:${id}:${credentialRef ?? ""}:${gatewayUrl ?? ""}`;
}

export function accountBalanceQuery(identity: BalanceIdentity) {
  return queryOptions({
    queryKey: ["account-balance", balanceCacheKey(identity)],
    queryFn: () => desktopApi.getAccountBalance(identity.target),
    staleTime: 30_000,
    retry: false,
    meta: { errorTitle: "Could not read the account balance" },
  });
}

export function useAccountBalance({ enabled, ...identity }: BalanceIdentity & { enabled: boolean }) {
  return useQuery({
    ...accountBalanceQuery(identity),
    enabled,
    refetchInterval: enabled ? 60_000 : false,
    // Returning from the billing page shows the balance it changed.
    refetchOnWindowFocus: "always",
  });
}

/** Compact account balance for a profile whose credential is already in active use. */
export function AccountBalanceValue(props: BalanceIdentity & { enabled: boolean; funding?: AccountFunding }) {
  const { data: balance, isFetching } = useAccountBalance(props);
  const reportFailure = useReportFailure();
  const { opening, openPage } = useAccountPage((error) => reportFailure("Could not open billing", error));
  if (!balance) return null;
  if (balance.subscriptionInactive) return <WeeklyUsage balance={balance} />;
  if (props.funding === "subscription" || balance.balanceUsd == null) {
    return balance.usedPercent != null ? <WeeklyUsage balance={balance} /> : null;
  }
  return <BillingBalanceButton balance={balance} provider={props.provider} busy={isFetching || opening} disabled={opening}
    onOpen={(scopeSlug) => openPage(() => desktopApi.openTopUp(props.provider, scopeSlug))} />;
}

export function AccountTools({ provider, balance, busy, funding, scope, images, onSignIn, onError, disabled = false }: Props) {
  const { opening, openPage } = useAccountPage(onError, disabled);
  const organizationSlug = balance?.scope.organizationSlug ?? scope?.organizationSlug;
  const manage = distributionCapabilities.accountPortalLinks && provider === "redpill" && organizationSlug ? () => void openPage(() => desktopApi.openOrganization(organizationSlug)) : undefined;
  const displayScope = provider === "redpill" ? scope ?? balance?.scope : balance?.scope ?? scope;
  const owner = displayScope?.organization ?? displayScope?.workspace;
  const name = owner ?? "Account";
  return <div aria-label="Account details">
    <Item variant="outline" size="sm" className="grid grid-cols-[2rem_minmax(0,_1fr)_auto] gap-x-3">
      <AccountAvatar name={name} src={images?.organization} />
      <ItemContent className="min-h-8 min-w-0 justify-center">
        <ItemTitle className="line-clamp-none wrap-anywhere">{name}</ItemTitle>
      </ItemContent>
      <ItemActions>
        {balance && funding !== "subscription" && <BillingBalanceButton balance={balance} provider={provider} busy={busy || opening} disabled={disabled || opening}
          onOpen={(scopeSlug) => openPage(() => desktopApi.openTopUp(provider, scopeSlug))} />}
        <AccountActions disabled={disabled || opening} onManage={manage} onSignIn={onSignIn} />
      </ItemActions>
      {balance?.usedPercent != null && <div className="col-start-2 col-span-2"><WeeklyUsage balance={balance} /></div>}
    </Item>
  </div>;
}

const resetDate = new Intl.DateTimeFormat(undefined, {
  month: "short", day: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short",
});

function WeeklyUsage({ balance }: { balance: AccountBalance }) {
  const reset = balance.resetsAt ? new Date(balance.resetsAt) : undefined;
  const plan = balance.planName ? `${balance.planName} · ` : "";
  return <div className="text-xs">
    <p className="font-medium">{balance.subscriptionInactive ? "Subscription inactive" : `${plan}Weekly subscription usage · ${balance.usedPercent}% used`}</p>
    {reset && Number.isFinite(reset.getTime()) && <p className="text-muted-foreground">Resets <time dateTime={balance.resetsAt ?? undefined}>{resetDate.format(reset)}</time></p>}
  </div>;
}

function BillingBalanceButton({ balance, provider, busy, disabled = false, onOpen }: {
  balance: AccountBalance;
  provider: ServiceProvider;
  busy: boolean;
  disabled?: boolean;
  onOpen(scopeSlug: string): void;
}) {
  const promoId = useId();
  if (balance.balanceUsd == null) return null;
  const scopeSlug = provider === "phala" ? balance.scope.workspaceSlug : balance.scope.organizationSlug;
  const amount = currency(Number(balance.balanceUsd));
  const canOpen = balance.canTopUp && Boolean(scopeSlug);
  const promo = balance.grantedUsd != null && Number(balance.grantedUsd) > 0 ? `${currency(Number(balance.grantedUsd))} promo credits` : undefined;
  const button = <Button type="button" variant="outline" size="sm" className="tabular-nums"
    aria-label={canOpen ? `Current balance: ${amount}. Open billing` : `Current balance: ${amount}`}
    aria-describedby={promo ? promoId : undefined} aria-busy={busy} disabled={disabled || !canOpen}
    onClick={() => { if (scopeSlug) onOpen(scopeSlug); }}>{amount}</Button>;
  // A disabled button gets no pointer events, so a wrapper takes the hint;
  // the hint is for pointer users, and the hidden text describes the button.
  return promo ? <Hint content={promo}><span className="inline-flex">{button}<span id={promoId} className="sr-only">{promo}</span></span></Hint> : button;
}

function useAccountPage(onError: (error: unknown) => void, disabled = false) {
  const open = useMutation({ mutationFn: (action: () => Promise<void>) => action(), onError });
  return {
    opening: open.isPending,
    openPage: (action: () => Promise<void>) => {
      if (!open.isPending && !disabled) open.mutate(action);
    },
  };
}

function AccountAvatar({ name, src }: { name: string; src?: string | null }) {
  const initials = name.trim().split(/\s+/).slice(0, 2).map((part) => part.charAt(0)).join("").toUpperCase();
  return <Avatar>
    {src && <AvatarImage src={src} alt={`${name} avatar`} referrerPolicy="no-referrer" />}
    <AvatarFallback>{initials}</AvatarFallback>
  </Avatar>;
}

function AccountActions({ disabled, onSignIn, onManage }: {
  disabled: boolean;
  onSignIn?(): void;
  onManage?(): void;
}) {
  return <DropdownMenu>
    <DropdownMenuTrigger render={<Button type="button" size="icon-sm" variant="ghost" aria-label="Account actions" disabled={disabled} />}><Ellipsis aria-hidden /></DropdownMenuTrigger>
    <DropdownMenuContent align="end">
      {onManage && <DropdownMenuItem onClick={onManage}><ExternalLink aria-hidden />Manage</DropdownMenuItem>}
      {onSignIn && <DropdownMenuItem onClick={onSignIn}><ArrowLeftRight aria-hidden />Switch</DropdownMenuItem>}
    </DropdownMenuContent>
  </DropdownMenu>;
}
