import React, { useEffect, useState } from "react";
import { LoaderCircle, RefreshCw, ShieldCheck, ShieldX } from "lucide-react";
import { SwitchControl } from "./controls";
import { Button } from "./ui/button";
import type { AppState } from "../../shared/contracts";
import { cn } from "../lib/utils";

/** The protection title with the session's elapsed time, or a retry under way: large in the overview card, small in the page header. */
export function ProtectionStatus({ state, variant }: { state: AppState; variant: "card" | "header" }): React.JSX.Element {
  const { phase, title } = state.protection;
  const active = phase === "protected";
  const retrying = phase === "verificationFailed" && state.reconnecting;
  const verifying = phase === "verifying" || phase === "verifyingConfiguration";
  const since = active ? state.protectedSince : undefined;
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (since === undefined) return;
    let timer: number | undefined;
    const syncVisibility = () => {
      window.clearInterval(timer);
      if (document.hidden) return;
      setNow(Date.now());
      timer = window.setInterval(() => setNow(Date.now()), 1_000);
    };
    document.addEventListener("visibilitychange", syncVisibility);
    syncVisibility();
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", syncVisibility);
    };
  }, [since]);
  const seconds = since === undefined ? undefined : Math.max(0, Math.floor(now / 1_000) - since);
  const elapsed = seconds === undefined ? undefined : elapsedTime(seconds);
  const card = variant === "card";
  const iconSize = card ? 24 : 14;
  return (
    <span className={cn("grid max-w-full items-center", card
      ? "grid-cols-[24px_minmax(0,1fr)] justify-start gap-x-1.5 gap-y-1 text-2xl font-semibold"
      : "grid-cols-[14px_auto] justify-center justify-items-end gap-x-1.25")}>
      {/* Work under way spins (still under reduced motion); only an outcome shows a shield. */}
      {active ? <ShieldCheck size={iconSize} aria-hidden="true" />
        : phase === "reconnecting" ? <RefreshCw size={iconSize} className="animate-control-spin" aria-hidden="true" />
        : verifying ? <LoaderCircle size={iconSize} className="animate-control-spin" aria-hidden="true" />
        : <ShieldX size={iconSize} aria-hidden="true" />}
      <span aria-live="polite">{title}</span>
      {retrying && card && <span className="col-start-2 text-xs leading-4.5 font-normal text-muted-foreground">Retrying…</span>}
      {/* What verification is doing now, as Windows' progress text names the current step. */}
      {verifying && state.progress && card && <span className="col-start-2 text-xs leading-4.5 font-normal text-muted-foreground">{state.progress}…</span>}
      {elapsed !== undefined && <time className={cn("min-w-[8ch] font-mono text-xs leading-4.5 whitespace-nowrap text-muted-foreground tabular-nums", card ? "col-start-2 font-normal" : "col-span-full text-right font-medium")} dateTime={`PT${seconds}S`} aria-label={`Session elapsed ${elapsed.spoken}`}>{elapsed.shown}</time>}
    </span>
  );
}

/**
 * The protection switch; its action is the tray's protection item. Its name
 * stays "Protection" and its state says whether protection is on or being
 * established, which turning it off stops or cancels (WAI-ARIA APG switch
 * pattern). When protection needs a profile set up first there is nothing to
 * switch on: the header offers the setup as a button, and the card leaves it
 * to its profile button.
 */
export function ProtectedControl({
  state,
  pending,
  variant,
  className,
  onToggle,
}: {
  state: AppState;
  /** A start or stop is in flight. */
  pending: boolean;
  variant: "card" | "header";
  className?: string;
  onToggle(): void;
}): React.JSX.Element | null {
  const { action } = state.protection;
  const card = variant === "card";
  if (action.operation === "setUpProfile" && action.enabled) {
    return card ? null : <Button variant="outline" size="sm" className={className} aria-haspopup="dialog" onClick={onToggle}>{action.label}</Button>;
  }
  return (
    <div className={cn("flex items-center gap-2.5 text-xs font-semibold", !card && "max-[440px]:gap-1.5 max-[440px]:pl-1.75", className)}>
      {/* Until protection can be toggled, as while the first state loads, the switch is a locked placeholder; a new one replaces it, so protection already on shows on without sliding from off. */}
      <SwitchControl
        key={action.operation === "setUpProfile" ? "placeholder" : "toggle"}
        size="default"
        className={card ? "transition-colors duration-200 ease-out" : undefined}
        checked={action.operation === "stop"}
        label="Protection"
        disabled={!action.enabled || pending}
        aria-busy={pending}
        onToggle={onToggle}
      />
    </div>
  );
}

/** Elapsed time as hh:mm:ss, with whole days ahead of it from 24 hours on ("12d 18:31:35"). */
function elapsedTime(seconds: number): { shown: string; spoken: string } {
  const days = Math.floor(seconds / 86_400);
  const clock = [Math.floor(seconds / 3600) % 24, Math.floor(seconds / 60) % 60, seconds % 60].map((value) => String(value).padStart(2, "0")).join(":");
  if (days === 0) return { shown: clock, spoken: clock };
  return { shown: `${days}d ${clock}`, spoken: `${days} ${days === 1 ? "day" : "days"} ${clock}` };
}
