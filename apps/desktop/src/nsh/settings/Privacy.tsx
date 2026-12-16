import { Text, View } from "nsh";
import type { JSX } from "nsh";
import { navigate, state } from "../session";
import { Action, Card } from "../ui";
import type { AppState, VerificationCheck } from "../../shared/contracts";
import { checkTitle, detailWithoutWarning, hasLiveVerification } from "../../renderer/lib/protection";
import { formatTimestamp, hardwareName, shorten, trustName } from "../../renderer/lib/format";
import { List, Notice, Row, SectionTitle } from "./controls";

const STATUS_LABEL: Record<VerificationCheck["status"], string> = { pass: "Pass", fail: "Fail", skip: "Skipped", info: "Note" };
const STATUS_CLASS = {
  success: "text-emerald-700 dark:text-emerald-300",
  danger: "text-red-700 dark:text-red-300",
  warning: "text-amber-700 dark:text-amber-300",
} as const;

function checkTone(check: VerificationCheck): keyof typeof STATUS_CLASS {
  if (check.status === "pass") return check.warning ? "warning" : "success";
  return check.status === "fail" ? "danger" : "warning";
}

function facts(current: AppState): Array<{ ok: boolean; title: string; detail: string }> {
  const verified = hasLiveVerification(current);
  const identity = current.identity;
  const passed = (id: string) => current.checks.some((check) => check.id === id && check.status === "pass");
  const proofs = current.activity.filter((item) => item.receiptId);
  const proven = proofs.filter((item) => item.verified === true).length;
  const failed = proofs.filter((item) => item.verified === false).length;
  return [
    {
      ok: verified && passed("id-6"),
      title: "Attested encrypted channel",
      detail: verified
        ? "Requests leave this device only over an SPKI-pinned TLS channel whose key is bound to the verified service identity."
        : "No verified connection is active.",
    },
    {
      ok: verified && identity?.trustLevel === "hardware_verified",
      title: "Service identity",
      detail: verified && identity
        ? `Hardware attestation checked: ${hardwareName(identity.teeType)}, ${trustName(identity.trustLevel).toLowerCase()}; the service reports source commit ${identity.source.repoCommit ? shorten(identity.source.repoCommit, 11) : "(unknown)"}.`
        : "No current identity verification. Any retained evidence below is historical.",
    },
    {
      ok: proofs.length > 0 && proven === proofs.length,
      title: "Individual response receipts",
      detail: proofs.length
        ? `${proven} verified · ${failed} failed · ${proofs.length - proven - failed} unknown. Recent receipts only; open Usage for individual requests.`
        : "No recent receipts. Each request is verified separately in Usage.",
    },
  ];
}

/** What protection proves about the service and this connection, and the checks behind it. */
export function Privacy(): JSX.Element {
  const verified = () => hasLiveVerification(state());
  // Why protection failed; a stopped background service is the problem, and its error the cause.
  const failureText = () => {
    const current = state();
    const failure = current.protection.tone === "danger" ? current.endpointError ?? current.error : undefined;
    if (!failure) return undefined;
    const cause = current.backendConnected === false && current.error !== failure ? `\nDetails: ${current.error}` : "";
    return `${current.protection.title}: ${failure}${cause}`;
  };
  const identity = () => state().identity;
  const passed = (id: string) => state().checks.some((check) => check.id === id && check.status === "pass");
  return <View>
    <SectionTitle title="Privacy" detail="How this app verifies the service before any request leaves this device." />
    <Notice text={failureText()} />
    <Notice
      tone={verified() ? "success" : state().status === "error" ? "danger" : "neutral"}
      text={verified() ? "Service identity and connection verified. This app checked the service’s hardware evidence and bound the encrypted connection to its attested key."
        : state().status === "verifying" ? "Checking the service…"
        : "No verified live connection. A saved profile is not evidence of a currently protected connection. Protection must establish a new verified session."}
    />
    <List>
      <Each of={facts(state())} key={(fact) => fact.title}>
        {(fact) => <Row title={`${fact().ok ? "✓" : "○"} ${fact().title}`} description={fact().detail} />}
      </Each>
    </List>
    <Text class="mt-3 text-xs text-slate-500 dark:text-slate-400">{`${passed("id-5") ? "Key custody evidence passed." : "Key custody is not independently established by these checks."} Responses are forwarded immediately; receipts are audited afterward and cannot retract delivered content. This summary does not verify upstream inference or answer accuracy. This app does not check whether the gateway uses a production or development dstack OS image. Development images allow operator access. For OS assurance, use an independent dstack verifier.`}</Text>
    <View class="mt-3 flex-row justify-end">
      <Action label="Open Usage" onPress={() => navigate("usage")} />
    </View>
    <If when={identity()}>
      {(current) => <View class="mt-4">
        <Card title={verified() ? "Current service identity" : "Last reported identity"}>
          <List>
            <Row title="Hardware" description={hardwareName(current().teeType)} />
            <Row title="Trust" description={trustName(current().trustLevel)} />
            <Row title="Reported source commit" description={current().source.repoCommit ?? "Unknown"} />
            <Row title="Valid until" description={formatTimestamp(current().keysetNotAfter * 1_000, true)} />
            <Row title="Serving mode" description={current().serving} />
            <Row title="Channel" description={verified() && passed("id-6") ? "SPKI-pinned attested TLS" : "Not established"} />
            <Row title="Keyset digest" description={current().keysetDigest} />
            <If when={current().tlsSpki}>{(spki) => <Row title="TLS public key" description={spki()} />}</If>
            <If when={current().source.repoUrl}>{(url) => <Row title="Reported repository" description={url()} />}</If>
            <If when={current().source.imageDigest}>{(digest) => <Row title="Reported image digest" description={digest()} />}</If>
          </List>
        </Card>
      </View>}
    </If>
    <If when={state().checks.length > 0}>
      <View class="mt-4">
        <Card title={`Verification checks · ${state().checks.filter((check) => check.status === "pass").length}/${state().checks.length} passed`}>
          <List>
            <Each of={state().checks} key={(check) => check.id}>
              {(check) => <Row
                title={checkTitle(check())}
                description={[
                  check().status === "pass" && check().warning ? `Warning: ${check().warning}` : "",
                  check().status === "pass" && check().warning ? detailWithoutWarning(check().detail, check().warning ?? "") : check().detail,
                ].filter(Boolean).join("\n")}
              >
                <Text class={`text-xs font-semibold ${STATUS_CLASS[checkTone(check())]}`}>{check().status === "pass" && check().warning ? "Pass with warning" : STATUS_LABEL[check().status]}</Text>
              </Row>}
            </Each>
          </List>
        </Card>
      </View>
    </If>
  </View>;
}
