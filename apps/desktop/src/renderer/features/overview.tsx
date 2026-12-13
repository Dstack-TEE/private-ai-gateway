import React, { memo, useSyncExternalStore } from "react";
import { ChevronDown, CircleHelp, Info, Plus, RefreshCw, RotateCw, Settings, TriangleAlert } from "lucide-react";
import { Link } from "@tanstack/react-router";
import { Button, buttonVariants } from "../components/ui/button";
import { StateLabel } from "../components/state-label";
import { formatMediaUsage, formatTokens } from "../lib/usage-presentation";
import { formatMoney } from "../lib/format";
import { Card, CardHeader, CardTitle, CardDescription, CardAction, CardContent } from "../components/ui/card";
import { Separator } from "../components/ui/separator";
import { IconButton } from "../components/controls";
import type { UsageSummary } from "../../shared/contracts";
import { useShell } from "../lib/shell";
import { LocalApiPanel } from "./local-api";
import { EmptyState } from "../components/detail";
import { AgentAccessNotice, AgentRow } from "./agents";
import { UsageRow } from "./usage";
import { ProtectedControl, ProtectionStatus } from "../components/protection";
import { ServiceLogo } from "../components/brand";
import { AccountBalanceValue } from "../components/account-tools";
import { toneTextClass } from "../lib/tone";
import { activeProfile, checkSubject } from "../lib/protection";
import { cn } from "../lib/utils";
import { brand } from "../brand/brand";

const TLS_TRACKS = [
  "17 03 03 00 f4   9f3a c1e0 7b42 d5a8 0e6f 2c91 4d17 e8b3 5a0c f9d2 61b7 a3e4 b8c5 0f2e 93d1 7a46 e5b0 1c8d",
  "17 03 03 03 1a   4d17 e8b3 5a0c f9d2 61b7 a3e4 b8c5 0f2e 93d1 7a46 e5b0 1c8d 2e7f a94b 6d03 c1e8 5f27 b6a9",
  "application_data   record_len 244   17 03 03 00 f4   6d03 c1e8 5f27 b6a9 70d2 3b8e c4f1 a90d 1e6c 8b35 e1a7 5c09 f38d 2b64",
  "17 03 03 01 6c   e1a7 5c09 f38d 2b64 d0e7 4a1f 6b0c 8e52 1d9f a7c3 3e08 f5b4 c3d6 4f81 b2a0 7e95 0d1b 9c6e",
  "17 03 03 00 5e   b2a0 7e95 0d1b 9c6e 18e4 a0f7 5b3c d29a 6c04 e7f1 8d2b f6c0 3a17 e94d b5c8 02a6 5f7e 1b93",
  "application_data   record_len 794   17 03 03 03 1a   b5c8 02a6 5f7e 1b93 c80a d4e2 76b1 3d0c 9e21 4fb7 a6d5 0c83 e2f9 71b4",
  "17 03 03 02 48   9e21 4fb7 a6d5 0c83 e2f9 71b4 5d0e 8ac6 3f92 b7e0 6a1d c95f 2d38 f04b 81c7 e6a2 5b9d 1f74",
  "17 03 03 00 91   81c7 e6a2 5b9d 1f74 c0e3 a8d6 4e27 9b1c d5f0 3c68 7e4a f2c4 0b9e 6d17 a3e8 5c02 e9b1 4d7f",
  "17 03 03 01 d0   a3e8 5c02 e9b1 4d7f 8a36 1e0c b5d9 7f23 c6a4 0e81 d3b7 2a5c 9f6e 4b10 c7d2 3e5a 90f4 1b6c",
  "application_data   record_len 152   17 03 03 00 98   c7d2 3e5a 90f4 1b6c 8d07 e2a9 5f31 b48e 7a0d 2c95 f6e3 41b8 d9c0 3f5e",
  "17 03 03 00 3c   7a0d 2c95 f6e3 41b8 d9c0 3f5e 8a2b 6e17 c4d8 0b93 5a6f e1d2 7c04 93ab 5e8f 21c6 d0a3 7b19",
];

export function OverviewPage(): React.JSX.Element {
  const shell = useShell();
  const { state, agents } = shell;
  const protectedNow = state.protection.phase === "protected";
  const localAvailable = protectedNow && Boolean(state.proxyUrl);
  const backendDown = state.backendConnected === false;
  const sessionShown = protectedNow || state.sessionActive || state.reconnecting;
  const recent = sessionShown ? state.activity.slice(0, 10) : [];
  const previewAgents = agents.agents.filter((agent) => agent.installed).slice(0, 4);
  return (
    <div className="mx-auto flex min-h-full max-w-240 flex-col @container/overview">
      <div className="grid grid-cols-2 items-stretch gap-4 @max-[600px]/overview:grid-cols-1">
      <StatusSurface />
      {state.profiles.length === 0 && !backendDown ? <GettingStarted /> : <SessionSummary summary={state.sessionUsage} active={sessionShown} />}
      </div>
      {/* Local API and Agents fill the first column beside Recent usage; one column stacks them in order. */}
      <div className="mt-4 grid grid-cols-2 grid-rows-[auto_auto] gap-4 @max-[600px]/overview:grid-cols-1">
        <OverviewModule title="Local API" description="Use private AI in your tools." titleAdornment={<IconButton variant="ghost" size="icon-xs" label="Local API examples" aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "local-api-example" })}><CircleHelp aria-hidden="true" /></IconButton>} status={<StateLabel tone={localAvailable ? "success" : "neutral"} text={localAvailable ? "Available" : "Unavailable"} />} action={<IconButton label="Local API settings" aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "local-api" })}><Settings size={16} /></IconButton>}>
          <LocalApiPanel />
        </OverviewModule>
        <OverviewModule stretch={false} title="Agents" description="Use private AI in your agents." action={<Link to="/agents" className={cn(buttonVariants({ variant: "outline", size: "sm" }), "min-w-20")}>View All</Link>}>
          {/* Room for four compact agent rows: a 2rem mark, 1.25rem of padding and the border. */}
          <div className="grid grid-rows-[repeat(4,minmax(calc(2rem+1.25rem+2px),auto))] gap-3">
            {/* Explains Home access before the system asks for it, as the Agents page does. */}
            {agents.accessStatus !== "authorized" ? <AgentAccessNotice className="row-span-full self-start" status={agents.accessStatus} busy={agents.authorizing} onAuthorize={agents.requestAccess} />
              : !agents.agents.some((agent) => agent.installed) ? <EmptyState className="row-span-full" text={agents.problem ? "Agent detection unavailable" : agents.detecting ? "Detecting agents…" : "No agents detected"} />
              : previewAgents.map((agent) => (
              <AgentRow
                key={agent.id}
                agent={agent}
                compact
                detectionLabel={agents.detectionLabel}
                disabled={shell.applying || agents.controlsLocked || Boolean(agents.detectionLabel)}
              />
            ))}
          </div>
        </OverviewModule>
        <OverviewModule
          title="Recent usage"
          description="Latest requests in this session."
          action={<Link to="/usage" className={cn(buttonVariants({ variant: "outline", size: "sm" }))}>View All</Link>}
          scrollable
          className="col-start-2 row-[1/span_2] @max-[600px]/overview:col-auto @max-[600px]/overview:row-auto"
        >
          <div className="min-h-0 flex-1 overflow-y-auto overscroll-contain" role="region" tabIndex={0} aria-label="Recent requests">
            {recent.length === 0 && (
              <EmptyState text={backendDown ? "Requests appear here once the background service is running." : state.protection.action.operation === "stop" || state.sessionActive ? "No requests in this session yet." : "Start protection to begin a new session."} />
            )}
            {recent.map((item) => (
              <React.Fragment key={item.id}><UsageRow activity={item} onOpen={() => shell.openDialog({ kind: "usage-proof", activity: item })} /><Separator className="last:hidden" /></React.Fragment>
            ))}
          </div>
        </OverviewModule>
      </div>
    </div>
  );
}

function StatusSurface(): React.JSX.Element {
  const shell = useShell();
  const { state } = shell;
  const protection = state.protection;
  const protectedNow = protection.phase === "protected";
  const profile = activeProfile(state);
  // The card names the failed check and its reason; the privacy dialog has every check.
  const failedCheck = protection.phase === "verificationFailed" ? state.checks.find((check) => check.status === "fail") : undefined;
  // A check can pass with a caveat, such as a TCB status that needs attention.
  const warning = protectedNow ? state.checks.find((check) => check.status === "pass" && check.warning)?.warning : undefined;
  const backendDown = state.backendConnected === false;
  // A newer backend replaced the one this app started with: only a relaunch catches up.
  const appUpdated = state.appOutdated === true;
  return (
    <Card size="sm" role="region" className={cn(
      "relative isolate min-h-36 min-w-0 transition-colors duration-200 ease-out motion-reduce:transition-none",
      protectedNow && "ring-primary shadow-primary/10 dark:ring-primary",
    )} aria-label="Protection status">
      <TrackLayer active={protectedNow} />
      <CardContent className="relative z-2 grid w-full flex-1 grid-cols-[minmax(0,1fr)_44px] grid-rows-[auto_1fr] gap-x-3 gap-y-2">
        <div className={cn("col-start-1 row-start-1 min-w-0 transition-colors duration-200 ease-out motion-reduce:transition-none", toneTextClass[protection.tone])}>
          <ProtectionStatus state={state} variant="card" />
          {failedCheck && <div className="mt-1 grid gap-0.5 text-xs text-muted-foreground wrap-anywhere">
            <p className="font-medium text-foreground">Check did not pass: {checkSubject(failedCheck)}</p>
            <p className="select-text">{failedCheck.detail}</p>
          </div>}
          {warning && <p className="mt-1 flex items-start gap-1.5 text-xs text-warning wrap-anywhere"><TriangleAlert size={14} className="flex-none" aria-hidden="true" /><span><span className="sr-only">Warning: </span>{warning}</span></p>}
          {/* The problem is the title; the cause and the way out follow it (Windows' error message guidelines). */}
          {backendDown && state.error && <div className="mt-1 grid gap-0.5 text-xs text-muted-foreground wrap-anywhere">
            {appUpdated ? <>
              <p className="font-medium text-foreground">{brand.productName} was updated.</p>
              <p>Restart the app to use the new version. The background service keeps running.</p>
            </> : <>
              <p>Details: {state.error}</p>
              <p>Start the background service to continue. If it keeps stopping, export diagnostics from Settings and report the problem.</p>
            </>}
          </div>}
        </div>
        {/* Before the row below in the DOM, so focus follows the visual order. */}
        <ProtectedControl variant="card" className="col-start-2 row-start-1 min-h-8 self-start justify-self-end" state={state} pending={shell.protectionPending} onToggle={shell.toggleProtection} />
        <div className="col-span-full row-start-2 flex min-w-0 items-center gap-2 self-end">
        {appUpdated && shell.relaunch ? <Button variant="outline" size="sm" onClick={shell.relaunch}><RotateCw aria-hidden="true" />Restart App</Button>
        : backendDown ? <Button variant="outline" size="sm" disabled={shell.startingBackend} onClick={shell.startBackend}><RefreshCw className={shell.startingBackend ? "animate-control-spin" : undefined} aria-hidden="true" />{shell.startingBackend ? "Starting…" : "Start Background Service"}</Button> : <>
        {/* On the card's surface in both themes, without the outline button's light hover fill. */}
        <Button id="overview-profile" variant="outline" size="sm" className="w-[min(140px,100%)] min-w-0 bg-card hover:bg-card dark:bg-card" aria-label={profile ? `Profiles: ${profile.name}` : "Add Profile…"} aria-haspopup="dialog" onClick={shell.openProfiles}>
          {profile ? <ServiceLogo provider={profile.provider} className="size-5" /> : <Plus aria-hidden="true" />}
          <span className="min-w-0 flex-1 truncate text-left">{profile?.name ?? "Add Profile…"}</span>
          {profile && <ChevronDown aria-hidden="true" />}
        </Button>
        {profile && (profile.auth.kind === "oauth" || (protectedNow && profile.credentialSaved)) && <AccountBalanceValue
          provider={profile.provider} target={{ kind: "profile", profileId: profile.id }} credentialRef={profile.credentialRef}
          funding={profile.auth.kind === "oauth" ? profile.auth.funding : undefined}
          gatewayUrl={profile.auth.kind === "apiKey" ? profile.remoteUrl : undefined} enabled={protectedNow} />}
        <IconButton size="icon-sm" label="Privacy verification" aria-haspopup="dialog" onClick={() => shell.openDialog({ kind: "privacy" })}><Info aria-hidden="true" /></IconButton>
        </>}
        </div>
      </CardContent>
    </Card>
  );
}

/**
 * Encrypted records drifting behind the protected status, alternate rows in
 * opposite directions. Only transform moves; the stream pauses while the
 * window is hidden or protection is off. Under reduced motion it stands still
 * with alternate rows ending at the right edge, and forced colors hide it.
 */
const TrackLayer = memo(function TrackLayer({ active }: { active: boolean }): React.JSX.Element {
  const visible = useSyncExternalStore(subscribeVisibility, () => !document.hidden);
  return (
    <div className={cn("pointer-events-none absolute inset-0 z-1 grid grid-rows-11 forced-colors:hidden items-center overflow-hidden py-2 text-[color-mix(in_srgb,var(--muted-foreground)_5%,var(--card))] [mask-image:linear-gradient(to_right,transparent,#000_12%,#000_88%,transparent)] transition-opacity duration-500 motion-reduce:transition-none", active ? "opacity-100" : "opacity-0")} aria-hidden="true">
      {TLS_TRACKS.map((line, index) => <TrackRow key={line} text={line} reverse={index % 2 === 1} running={active && visible} />)}
    </div>
  );
});

function subscribeVisibility(onChange: () => void): () => void {
  document.addEventListener("visibilitychange", onChange);
  return () => document.removeEventListener("visibilitychange", onChange);
}

/** Two copies of the record side by side, so a shift by half the width loops seamlessly. */
function TrackRow({ text, reverse, running }: { text: string; reverse: boolean; running: boolean }): React.JSX.Element {
  return (
    <div className={cn("flex min-w-0 items-center overflow-hidden font-mono text-xs leading-4.5 whitespace-nowrap", reverse && "motion-reduce:justify-end")}>
      <div className={cn("flex w-max motion-reduce:animate-none", reverse ? "animate-track-right" : "animate-track-left", running ? "[animation-play-state:running]" : "[animation-play-state:paused]")}>
        <span className="flex-none pr-8 motion-reduce:pr-0">{text}</span><span className="flex-none pr-8 motion-reduce:hidden">{text}</span>
      </div>
    </div>
  );
}

function OverviewModule({
  title,
  description,
  titleAdornment,
  status,
  action,
  scrollable = false,
  stretch = true,
  className,
  children,
}: React.PropsWithChildren<{
  title: string;
  description?: string;
  titleAdornment?: React.ReactNode;
  status?: React.ReactNode;
  action?: React.ReactNode;
  scrollable?: boolean;
  stretch?: boolean;
  className?: string;
}>): React.JSX.Element {
  return (
    <Card size="sm" className={cn("flex min-h-0 min-w-0 flex-col", stretch ? "h-full" : "h-auto self-start", className)}>
      <CardHeader className="flex-none items-center">
        <CardTitle className="flex flex-wrap items-center gap-2"><h2 className="text-base font-medium">{title}</h2>{titleAdornment}{status}</CardTitle>
        {description && <CardDescription>{description}</CardDescription>}
        {action && <CardAction>{action}</CardAction>}
      </CardHeader>
      <CardContent className={cn("flex min-w-0 flex-1 flex-col @container", scrollable ? "min-h-0 [contain:size] @max-[600px]/overview:h-80 @max-[600px]/overview:flex-none" : "shrink-0")}>{children}</CardContent>
    </Card>
  );
}

/**
 * First-run steps in place of the empty session summary: what to do, in order,
 * beside the status card's Add Profile… button (HIG Onboarding; Tailscale's
 * and Docker Desktop's first-run guidance). It gives way once a profile exists.
 */
function GettingStarted(): React.JSX.Element {
  const steps = [
    ["Add a profile", "Choose RedPill, Phala or a custom endpoint, then sign in or add an API key."],
    ["Start protection", "The app verifies the provider's hardware and opens a protected session."],
    ["Connect an agent", "Route your coding agents or tools through the Local API."],
  ];
  return (
    <Card size="sm" role="region" className="min-h-36 min-w-0" aria-labelledby="getting-started-heading">
      <CardHeader>
        <CardTitle><h2 id="getting-started-heading" className="text-base font-medium">Get started</h2></CardTitle>
      </CardHeader>
      <CardContent>
        <ol className="grid gap-2 text-xs">
          {steps.map(([title, detail], index) => <li key={title} className="grid grid-cols-[1.25rem_minmax(0,1fr)] gap-x-1.5">
            <span className="font-semibold tabular-nums text-muted-foreground" aria-hidden="true">{index + 1}.</span>
            <span><strong className="font-medium">{title}.</strong> <span className="text-muted-foreground">{detail}</span></span>
          </li>)}
        </ol>
      </CardContent>
    </Card>
  );
}

function SessionSummary({ summary, active }: { summary: UsageSummary; active: boolean }): React.JSX.Element {
  const totalTokens = summary.inputTokens + summary.outputTokens;
  return (
    <Card size="sm" role="region" className="min-h-36 min-w-0" aria-labelledby="session-usage-heading">
      <CardHeader><CardTitle><h2 id="session-usage-heading" className="text-base font-medium">Current session</h2></CardTitle></CardHeader>
    <CardContent className="mt-auto flex min-w-0 items-stretch gap-3" role="group" aria-label="Usage in this session">
      {[
        // Billed media, once the session has some, goes under the requests, as on the RedPill web.
        ["Requests", active ? summary.requests.toLocaleString() : "—", active ? formatMediaUsage(summary) : ""],
        ["Tokens", active ? formatTokens(totalTokens) : "—"],
        ["Cost", active ? formatMoney(summary.costUsd) : "—"],
      ].map(([label, value, detail], index) => <React.Fragment key={label}>
        {index > 0 && <Separator orientation="vertical" className="h-auto self-stretch" />}
        <div className="flex min-w-0 flex-1 flex-col gap-2">
          <span className="text-xs text-muted-foreground">{label}</span>
          <span className="grid gap-0.5">
            <strong className="truncate text-xl font-semibold tabular-nums">{value}</strong>
            {detail && <small className="text-xs text-muted-foreground">{detail}</small>}
          </span>
        </div>
      </React.Fragment>)}
    </CardContent>
    </Card>
  );
}
