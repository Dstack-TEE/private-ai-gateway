import React from "react";
import { useMutation } from "@tanstack/react-query";
import { Check, LockOpen, RefreshCw, ShieldCheck, ShieldX } from "lucide-react";
import { AppDialog, AppDialogBody, DoneFooter, type DialogControl } from "../components/app-dialog";
import { Alert, AlertDescription, AlertTitle } from "../components/ui/alert";
import { Button } from "../components/ui/button";
import { useConfirm } from "../components/confirm";
import { desktopApi } from "../lib/environment";
import { errorMessage } from "../lib/error-message";
import { useSetAppState } from "../lib/use-app-state";
import type { AppState, Tone, VerificationCheck } from "../../shared/contracts";
import { checkTitle, hasLiveVerification } from "../lib/protection";
import { useShell } from "../lib/shell";
import { formatTimestamp, hardwareName, shorten, trustName } from "../lib/format";
import { Detail } from "../components/detail";
import { VerificationVerdict } from "../components/verification-verdict";
import { cn } from "../lib/utils";
import { toneTextClass } from "../lib/tone";

const CHECK_ICON_CLASS = "grid size-4.5 flex-none place-items-center rounded-full";
const CHECK_PRESENTATION: Record<VerificationCheck["status"], { iconClass: string; tone: Tone }> = {
  pass: { iconClass: "bg-primary text-primary-foreground", tone: "success" },
  fail: { iconClass: "bg-destructive/10 text-destructive", tone: "danger" },
  skip: { iconClass: "bg-warning/10 text-warning", tone: "warning" },
  info: { iconClass: "bg-warning/10 text-warning", tone: "warning" },
};

export function PrivacyDialog(control: DialogControl): React.JSX.Element {
  const { state } = useShell();
  // Why protection failed; the window shows only the title. A stopped
  // background service is the problem, and its error the cause.
  const failure = state.protection.tone === "danger" ? state.endpointError ?? state.error : undefined;
  const cause = state.backendConnected === false && state.error !== failure ? state.error : undefined;
  return <AppDialog {...control} title="Privacy verification" className="sm:max-w-2xl">
    {failure && <Alert variant="destructive"><AlertTitle>{state.protection.title}</AlertTitle><AlertDescription className="wrap-anywhere"><p>{failure}</p>{cause && <p>Details: {cause}</p>}{state.gatewayIdentityChanged && <TrustNewIdentity profileId={state.activeProfileId} />}</AlertDescription></Alert>}
    <AppDialogBody label="Privacy verification details"><PrivacyVerification state={state} /></AppDialogBody>
    <DoneFooter />
  </AppDialog>;
}

/**
 * The explicit way past a changed gateway identity, as SSH asks the user to
 * remove the old `known_hosts` entry: the next verification pins whatever
 * identity the gateway presents then.
 */
function TrustNewIdentity({ profileId }: { profileId: string }): React.JSX.Element {
  const confirm = useConfirm();
  const setState = useSetAppState();
  const trust = useMutation({
    mutationFn: async () => {
      if (!await confirm({
        title: "Trust the new gateway identity?",
        message: "Do this only if you expected the gateway to change, for example after its operator redeployed it. The identity the gateway presents at the next verification is pinned, and your API key is sent to it.",
        confirmLabel: "Trust New Identity",
        destructive: true,
      })) return;
      setState(await desktopApi.trustGatewayIdentity(profileId));
    },
  });
  return <div className="mt-2 grid justify-items-start gap-1">
    <Button variant="outline" size="sm" disabled={trust.isPending} onClick={() => trust.mutate()}>Trust New Identity…</Button>
    {trust.error && <p>{errorMessage(trust.error)}</p>}
  </div>;
}

function PrivacyVerification({ state }: { state: AppState }): React.JSX.Element {
  const verified = hasLiveVerification(state);
  const identity = state.identity;
  const checks = state.checks;
  const passed = (id: string) => checks.some((check) => check.id === id && check.status === "pass");
  const proofs = state.activity.filter((item) => item.receiptId);
  const provenProofs = proofs.filter((item) => item.verified === true).length;
  const failedProofs = proofs.filter((item) => item.verified === false).length;
  const facts: { ok: boolean; title: string; detail: string }[] = [
    {
      ok: verified && passed("id-6"),
      title: "Attested encrypted channel",
      detail: verified
        ? "Requests leave this device only over an SPKI-pinned TLS channel whose key is bound to the verified service identity."
        : "No verified connection is active.",
    },
    {
      ok: verified && identity?.trustLevel === "hardware_verified" && passed("id-5"),
      title: "Service identity",
      detail: verified && identity
        ? `Hardware attestation checked: ${hardwareName(identity.teeType)}, ${trustName(identity.trustLevel).toLowerCase()}. ${passed("id-5") ? "The gateway proved the dstack app-id and KMS root this profile trusts." : "The gateway's app identity was not checked."} The source it declares${identity.source.repoCommit ? ` (${shorten(identity.source.repoCommit, 11)})` : ""} is published by the service, not rebuilt here.`
        : "No current identity verification. Any retained evidence below is historical.",
    },
    {
      ok: proofs.length > 0 && provenProofs === proofs.length,
      title: "Individual response receipts",
      detail: proofs.length
        ? `${provenProofs} verified · ${failedProofs} failed · ${proofs.length - provenProofs - failedProofs} unknown. Recent receipts only; open Usage for individual requests.`
        : "No recent receipts. Each request is verified separately in Usage.",
    },
  ];
  const verdictTone = verified ? "success" : state.status === "error" ? "danger" : "neutral";
  const VerdictIcon = verified ? ShieldCheck : state.status === "verifying" ? RefreshCw : ShieldX;
  return (
    <section aria-label="Privacy">
      <VerificationVerdict
        tone={verdictTone}
        icon={VerdictIcon}
        title={verified ? "Service identity and connection verified" : state.status === "verifying" ? "Checking the service" : "No verified live connection"}
        detail={verified ? "This app checked the service’s hardware evidence and bound the encrypted connection to its attested key." : "A saved profile is not evidence of a currently protected connection. Protection must establish a new verified session."}
      />
      <div className="mt-4">
        {facts.map((fact) => (
          <div className="flex min-h-12.5 items-start gap-3 border-b border-border p-3.5 last:border-b-0" key={fact.title}>
            <span className={cn(CHECK_ICON_CLASS, CHECK_PRESENTATION[fact.ok ? "pass" : "skip"].iconClass)} aria-hidden="true">
              {fact.ok ? <Check size={12} /> : <LockOpen size={11} />}
            </span>
            <span className="grid min-w-0 flex-auto gap-1.25">
              <span className="font-medium">{fact.title}</span>
              <span className="text-xs text-muted-foreground wrap-anywhere">{fact.detail}</span>
            </span>
          </div>
        ))}
      </div>
      <p className="mt-3 mb-4.5 text-xs text-muted-foreground">{passed("id-5") ? "The receipt key is held under the dstack KMS by the trusted gateway app." : "The gateway's app identity and key custody are not established by these checks."} Responses are forwarded immediately; receipts are audited afterward and cannot retract delivered content. This summary does not verify upstream inference or answer accuracy. This app does not check whether the gateway uses a production or development dstack OS image. Development images allow operator access. For OS assurance, use an independent dstack verifier.</p>
      {identity && (
        <section className="mt-6" aria-labelledby="verified-identity-title">
          <SectionHeading id="verified-identity-title" title={verified ? "Current service identity" : "Last reported identity"} summary={`${checkCount(checks)} checks passed`} />
          <div className="grid grid-cols-2 gap-x-5 gap-y-4 p-3.5">
            <Detail label="Hardware" value={hardwareName(identity.teeType)} />
            <Detail label="Trust" value={trustName(identity.trustLevel)} />
            <Detail label="Declared source commit" value={identity.source.repoCommit ?? "Unknown"} mono wide />
            <Detail label="Valid until" value={formatTimestamp(identity.keysetNotAfter * 1_000, true)} />
            <Detail label="Serving mode" value={identity.serving} />
            <Detail label="Channel" value={verified && passed("id-6") ? "SPKI-pinned attested TLS" : "Not established"} />
            <Detail label="Keyset digest" value={identity.keysetDigest} mono wide />
            {identity.tlsSpki && <Detail label="TLS public key" value={identity.tlsSpki} mono wide />}
            {identity.source.repoUrl && <Detail label="Declared source repository" value={identity.source.repoUrl} mono wide />}
            {identity.source.imageDigest && <Detail label="Declared image digest" value={identity.source.imageDigest} mono wide />}
          </div>
        </section>
      )}
      {checks.length > 0 && (
        <section className="mt-6" aria-labelledby="verification-checks-title">
          <SectionHeading id="verification-checks-title" title="Verification checks" summary={`${checks.length} total`} />
          <div>{checks.map((check) => <CheckRow key={check.id} check={check} />)}</div>
        </section>
      )}
    </section>
  );
}

function CheckRow({ check }: { check: VerificationCheck }): React.JSX.Element {
  const title = checkTitle(check);
  const presentation = CHECK_PRESENTATION[check.status];
  return (
    <div className="grid min-h-9 grid-cols-[18px_minmax(0,_1fr)_auto] items-start gap-3 border-b border-border px-3.5 py-3 last:border-b-0">
      <span className={cn(CHECK_ICON_CLASS, presentation.iconClass)} aria-hidden="true">
        {check.status === "pass" && <Check size={12} />}
      </span>
      <span className="grid min-w-0 gap-1.25"><span className="font-medium">{title}</span><span className="select-text text-xs text-muted-foreground wrap-anywhere">{check.detail}</span></span>
      <span className={cn("flex-none text-xs font-semibold", toneTextClass[presentation.tone])}>{checkStatusLabel(check.status)}</span>
    </div>
  );
}

function SectionHeading({ id, title, summary }: { id: string; title: string; summary: string }): React.JSX.Element {
  return <div className="flex min-h-9 flex-wrap items-center justify-between gap-x-4 gap-y-1 px-0.5 pb-2"><h3 id={id} className="text-sm font-semibold text-foreground">{title}</h3><span className="text-xs text-muted-foreground">{summary}</span></div>;
}

function checkStatusLabel(status: VerificationCheck["status"]): string {
  switch (status) {
    case "pass": return "Pass";
    case "fail": return "Fail";
    case "skip": return "Skipped";
    case "info": return "Note";
  }
}

function checkCount(checks: VerificationCheck[]): string {
  return `${checks.filter((check) => check.status === "pass").length}/${checks.length}`;
}
