// A usage record's row and its receipt: the evidence the verifier recorded and
// the signed receipt document, as the React renderer's `UsageProofDialog`.
import { resource, Scroll, signal, Text, View, type JSX } from "nsh";
import type { RequestActivity } from "../../shared/contracts";
import { api } from "../session";
import { agentName, currency, formatAudioDuration, formatDay, formatMoney, formatTimestamp, hasMediaUsage, isStreamCancelled, outcomeOf, usageParts, usageTokens } from "./format";
import { Detail, IconButton, Sheet, StateLabel, TONE_TEXT, useCopy, Value } from "./kit";
import { icons } from "./icons";

/** One request: client, outcome, model, usage, cost and time. Pressing it opens the receipt. */
export function UsageRow(props: { activity: RequestActivity; onOpen: () => void }): JSX.Element {
  const outcome = () => outcomeOf(props.activity);
  const usage = () => usageParts(props.activity)[0];
  const at = () => props.activity.at * 1_000;
  return (
    <View
      role="button"
      accessibilityLabel={`${agentName(props.activity.agent)}, ${outcome().label}, ${props.activity.model ?? props.activity.path}. View receipt`}
      onPress={props.onOpen}
      class="flex-row items-center gap-3 rounded-lg px-2 py-2.5 hover:bg-neutral-50 active:bg-neutral-100 dark:hover:bg-neutral-800/60 dark:active:bg-neutral-800"
    >
      <View class="min-w-0 flex-1 gap-0.5">
        <View class="flex-row flex-wrap items-center gap-x-2 gap-y-0.5">
          <Text class="text-sm font-medium text-neutral-900 dark:text-neutral-100">{agentName(props.activity.agent)}</Text>
          <StateLabel tone={outcome().tone} text={outcome().label} />
        </View>
        <Text class="truncate font-mono text-xs text-neutral-500 dark:text-neutral-400">{props.activity.model ?? props.activity.path}</Text>
      </View>
      <Figure value={usage()?.value ?? "—"} unit={usage()?.unit ?? "tokens"} />
      <View class="max-sm:hidden"><Figure value={props.activity.costUsd === undefined ? "—" : formatMoney(props.activity.costUsd)} unit="cost" /></View>
      <View class="w-16 items-end">
        <Text class="text-xs text-neutral-500 dark:text-neutral-400" style={{ fontVariant: ["tabular-nums"] }}>{formatDay(at())}</Text>
        <Text class="text-xs text-neutral-500 dark:text-neutral-400" style={{ fontVariant: ["tabular-nums"] }}>{formatTimestamp(at())}</Text>
      </View>
    </View>
  );
}

function Figure(props: { value: string; unit: string }): JSX.Element {
  return (
    <View class="w-18 items-end">
      <Text class="truncate text-sm font-medium text-neutral-900 dark:text-neutral-100" style={{ fontVariant: ["tabular-nums"] }}>{props.value}</Text>
      <Text class="text-xs text-neutral-500 dark:text-neutral-400">{props.unit}</Text>
    </View>
  );
}

/** The receipt sheet a page keeps open for the record it holds. */
export function receiptSheet() {
  const shown = signal<RequestActivity | undefined>(undefined);
  return {
    open: (activity: RequestActivity) => shown.set(activity),
    view: (): JSX.Element => (
      <If when={shown()}>
        {(activity) => <ReceiptSheet listed={activity()} onClose={() => shown.set(undefined)} />}
      </If>
    ),
  };
}

/** Refreshes the record on open: its receipt may have been verified since the list loaded. */
function ReceiptSheet(props: { listed: RequestActivity; onClose: () => void }): JSX.Element {
  const record = resource(() => props.listed.id, (id) => api.getUsageRecord(id), { initialValue: props.listed });
  const activity = () => record() ?? props.listed;
  return (
    <Sheet open title="Request receipt" description={formatTimestamp(activity().at * 1_000, true)} onClose={props.onClose}>
      <Scroll class="max-h-[480px] min-h-0 flex-1">
        <View class="gap-5 pb-2">
          <If when={record.error()}>
            <Text class="text-sm text-red-700 dark:text-red-400">Could not refresh this record. The list's copy is shown.</Text>
          </If>
          <Evidence activity={activity()} />
          <If when={activity().receiptId}>
            <SignedReceipt recordId={activity().id} />
          </If>
        </View>
      </Scroll>
    </Sheet>
  );
}

function verdict(activity: RequestActivity) {
  const cancelled = isStreamCancelled(activity);
  const receiptVerified = activity.leftDevice && activity.verified === true && Boolean(activity.receiptId);
  const tone = cancelled ? "neutral" : receiptVerified ? "success" : activity.leftDevice && activity.verified === false ? "danger" : "neutral";
  const title = cancelled ? "Response stream cancelled" : !activity.leftDevice ? "Request kept on this device" : receiptVerified ? "Signed receipt verified" : activity.verified === false ? "Receipt verification failed" : "No verified receipt";
  const detail = cancelled ? activity.detail
    : !activity.leftDevice ? "Nothing was sent to the provider. No remote receipt is needed."
    : activity.verified === false ? "Receipt audit failed. Content may already have reached the client and cannot be retracted. See the recorded reason below."
    : receiptVerified ? "The signed receipt matches the request and response bytes recorded by the verifier."
    : "No successful verification result is recorded for this request.";
  return { tone, title, detail } as const;
}

function Evidence(props: { activity: RequestActivity }): JSX.Element {
  const a = () => props.activity;
  const outcome = () => outcomeOf(a());
  const failed = () => a().leftDevice && (a().status < 200 || a().status >= 300);
  const deliveryUnconfirmed = () => a().leftDevice && a().verified !== false && !a().receiptId && (a().status === 502 || a().status === 504);
  const notes = () => [
    a().streamed ? "Streamed response." : undefined,
    a().localPolicyApplied ? "The verifier applied its routing policy before sending; the receipt binds those bytes." : undefined,
    a().rewritten ? "The service rewrote the request before inference; the receipt records it." : undefined,
  ].filter(Boolean).join(" ");
  const showTokens = () => !hasMediaUsage(a()) || Boolean(usageTokens(a()));
  const missing = () => !a().leftDevice || a().path === "/v1/messages/count_tokens" ? "Not applicable" : "Unavailable";
  const usageRows = () => {
    const { imageCount, audioSeconds, speechCharacters, inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, costUsd } = a();
    const rows: [string, string][] = [];
    if (imageCount !== undefined) rows.push(["Images", imageCount.toLocaleString()]);
    if (audioSeconds !== undefined) rows.push(["Audio", formatAudioDuration(audioSeconds)]);
    if (speechCharacters !== undefined) rows.push(["Characters", speechCharacters.toLocaleString()]);
    // A media request's zero token counts are left out, as on the RedPill web.
    if (showTokens()) {
      rows.push(["Input tokens", inputTokens?.toLocaleString() ?? missing()]);
      rows.push(["Output tokens", outputTokens?.toLocaleString() ?? missing()]);
    }
    if (cacheReadTokens !== undefined) rows.push(["Cache read", cacheReadTokens.toLocaleString()]);
    if (cacheWriteTokens !== undefined) rows.push(["Cache write", cacheWriteTokens.toLocaleString()]);
    if (costUsd !== undefined) rows.push(["Cost", currency(costUsd)]);
    return rows;
  };
  const detailIsPlain = () => a().leftDevice && [402, 403, 429].includes(a().status);
  return (
    <View class="gap-4">
      <View class={`gap-1 rounded-xl border p-3 ${verdict(a()).tone === "success" ? "border-lime-200 bg-lime-50 dark:border-lime-900 dark:bg-lime-950/40" : verdict(a()).tone === "danger" ? "border-red-200 bg-red-50 dark:border-red-900 dark:bg-red-950/40" : "border-neutral-200 bg-neutral-50 dark:border-neutral-800 dark:bg-neutral-800/40"}`}>
        <Text class={`text-sm font-semibold ${TONE_TEXT[verdict(a()).tone]}`}>{verdict(a()).title}</Text>
        <Text class="select-text text-xs text-neutral-600 dark:text-neutral-300">{verdict(a()).detail}</Text>
      </View>
      <View class="gap-3">
        <Detail term="Request"><Value text={`${agentName(a().agent)} · ${a().method} ${a().path}`} /></Detail>
        <If when={a().model}><Detail term="Model"><Value mono text={a().model ?? ""} /></Detail></If>
        <Detail term="Outcome">
          <View class="flex-row items-center gap-2">
            <StateLabel tone={outcome().tone} text={outcome().label} />
            <If when={failed()}><Text class="text-xs text-neutral-500 dark:text-neutral-400">{`HTTP ${a().status}`}</Text></If>
          </View>
        </Detail>
        <Detail term="Network">
          <Value text={!a().leftDevice ? "Blocked locally; request content did not leave this device."
            : deliveryUnconfirmed() ? "The request entered upstream delivery; whether the service received it could not be confirmed."
            : "Forwarded to the attested service."} />
        </Detail>
        <Detail term="Usage">
          <View class="gap-1.5">
            <Each of={usageRows()} key="index">
              {(row) => (
                <View class="flex-row justify-between gap-4">
                  <Text class="text-sm text-neutral-500 dark:text-neutral-400">{row()[0]}</Text>
                  <Text class="text-sm text-neutral-900 dark:text-neutral-100" style={{ fontVariant: ["tabular-nums"] }}>{row()[1]}</Text>
                </View>
              )}
            </Each>
          </View>
        </Detail>
        <If when={a().receiptId}><Detail term="Receipt ID"><Value mono text={a().receiptId ?? ""} /></Detail></If>
        <If when={notes()}><Detail term="Notes"><Value text={notes()} /></Detail></If>
      </View>
      <If when={!isStreamCancelled(a()) && a().detail}>
        <If when={detailIsPlain()} else={<Note title="Verification details" text={a().detail} />}>
          <Text class="select-text text-sm text-neutral-900 dark:text-neutral-100">{a().detail}</Text>
        </If>
      </If>
      <If when={a().leftDevice}>
        <Note title="What verification checks" text="The verifier checks the request digest, the service signature against its attested keyset, and the response digest. This verifies the exchanged data, not answer accuracy." />
      </If>
    </View>
  );
}

function Note(props: { title: string; text: string }): JSX.Element {
  return (
    <View class="gap-1.5 border-t border-neutral-200 pt-3 dark:border-neutral-800">
      <Text role="header" class="text-xs font-semibold text-neutral-900 dark:text-neutral-100">{props.title}</Text>
      <Text class="select-text text-xs text-neutral-500 dark:text-neutral-400">{props.text}</Text>
    </View>
  );
}

/**
 * A receipt document indented for reading. Parsing keeps every string and
 * safe integer exactly, so only whitespace changes; a document with any other
 * number, or one that is not valid JSON, is shown as returned.
 */
export function readableReceipt(receipt: string): string {
  let exact = true;
  let document: unknown;
  try {
    document = JSON.parse(receipt, (_key, value: unknown) => {
      if (typeof value === "number" && !Number.isSafeInteger(value)) exact = false;
      return value;
    });
  } catch {
    return receipt;
  }
  return exact ? JSON.stringify(document, null, 2) : receipt;
}

/** The receipt document the audit checked. Copy takes it as the service returned it, ready for `pap audit --receipt`. */
function SignedReceipt(props: { recordId: string }): JSX.Element {
  const receipt = resource(() => props.recordId, (id) => api.getUsageReceipt(id));
  const { copy, isCopied } = useCopy((text, secret) => api.copyText(text, secret));
  return (
    <View class="gap-2 border-t border-neutral-200 pt-3 dark:border-neutral-800">
      <If when={!receipt.error()} else={<Text class="text-sm text-red-700 dark:text-red-400">Could not load the signed receipt.</Text>}>
        <If when={receipt()} else={<Text class="text-xs text-neutral-500 dark:text-neutral-400">Loading the signed receipt…</Text>}>
          {(document) => (
            <View class="gap-2">
              <View class="flex-row items-start justify-between gap-3">
                <View class="min-w-0 flex-1 gap-0.5">
                  <Text role="header" class="text-xs font-semibold text-neutral-900 dark:text-neutral-100">Signed receipt</Text>
                  <Text class="text-xs text-neutral-500 dark:text-neutral-400">Indented for reading; Copy gives the original document. It holds hashes and verification metadata, not request or response content.</Text>
                </View>
                <IconButton size="sm" label="Copy signed receipt" icon={isCopied(document()) ? icons.check : icons.copy} onPress={() => void copy(document())} />
              </View>
              <Scroll horizontal class="rounded-xl border border-neutral-200 bg-neutral-50 dark:border-neutral-800 dark:bg-neutral-950">
                <Text class="select-text p-3 font-mono text-xs text-neutral-800 dark:text-neutral-200">{readableReceipt(document())}</Text>
              </Scroll>
            </View>
          )}
        </If>
      </If>
    </View>
  );
}
