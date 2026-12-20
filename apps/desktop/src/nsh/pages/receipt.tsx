// A usage record's row and its receipt: the evidence the verifier recorded and
// the signed receipt document, as the React renderer's `UsageProofDialog`.
import { computed, resource, Scroll, signal, Text, token, View, type JSX } from "nsh";
import type { RequestActivity } from "../../shared/contracts";
import { api, state } from "../session";
import { agentName, currency, formatAudioDuration, formatDay, formatMoney, formatTimestamp, hasMediaUsage, isStreamCancelled, outcomeOf, usageParts, usageTokens } from "./format";
import { AgentMark, Detail, Icon, IconButton, icons, ModelMark, Sheet, StateLabel, TONE_TEXT, toneColor, Value, PressTarget } from "../ui";
import { dayKey } from "./usage-data";
import { displayName } from "./models";
import { useCopy } from "./use-copy";

function usageRows(activity: RequestActivity) {
  const showTokens = !hasMediaUsage(activity) || Boolean(usageTokens(activity));
  const missing = !activity.leftDevice || activity.path === "/v1/messages/count_tokens" ? "Not applicable" : "Unavailable";
  const { imageCount, audioSeconds, speechCharacters, inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, costUsd } = activity;
  const rows: [string, string][] = [];
  if (imageCount !== undefined) rows.push(["Images", imageCount.toLocaleString()]);
  if (audioSeconds !== undefined) rows.push(["Audio", formatAudioDuration(audioSeconds)]);
  if (speechCharacters !== undefined) rows.push(["Characters", speechCharacters.toLocaleString()]);
  // A media request's zero token counts are left out, as on the RedPill web.
  if (showTokens) {
    rows.push(["Input tokens", inputTokens?.toLocaleString() ?? missing]);
    rows.push(["Output tokens", outputTokens?.toLocaleString() ?? missing]);
  }
  if (cacheReadTokens !== undefined) rows.push(["Cache read", cacheReadTokens.toLocaleString()]);
  if (cacheWriteTokens !== undefined) rows.push(["Cache write", cacheWriteTokens.toLocaleString()]);
  if (costUsd !== undefined) rows.push(["Cost", currency(costUsd)]);
  return rows;
}

// The first column groups local times by calendar day. Both pages keep the
// ordering from the service, even when a page starts halfway through a day.
const COLUMNS = "grid grid-cols-[94px_minmax(126px,1fr)_1.4fr_114px_84px_94px] items-center gap-x-3 px-2";
const HEADING = "text-xs font-medium text-muted-foreground @max-[720px]/records:hidden";

export function UsageList(props: { items: RequestActivity[]; onOpen: (activity: RequestActivity) => void }) {
  const names = computed(() => new Map(state().catalog?.models.map((model) => [model.id, displayName(model)])));
  function startsDay(index: number, at: number) {
    const previous = props.items[index - 1];
    return !previous || dayKey(new Date(at * 1_000)) !== dayKey(new Date(previous.at * 1_000));
  }
  return (
    <View class="@container/records">
      <Each of={props.items} key={(item) => item.id}>
        {(item, index) => (
          <View>
            <If when={startsDay(index(), item().at)} else={<View class="mx-2 h-px bg-border/50" />}>
              <View class={`${COLUMNS} rounded-lg bg-muted/60 py-2 @max-[720px]/records:flex`} classList={{ "mt-3": index() > 0 }}>
                <Text class="text-xs font-semibold text-foreground">{formatDay(item().at * 1_000)}</Text>
                <Text class={HEADING}>Agent</Text>
                <Text class={HEADING}>Model</Text>
                <Text class={HEADING}>Status</Text>
                <Text class={`${HEADING} text-right`}>Usage</Text>
                <Text class={`${HEADING} text-right`}>Cost</Text>
              </View>
            </If>
            <UsageRow activity={item()} modelName={names().get(item().model ?? "")} onOpen={() => props.onOpen(item())} />
          </View>
        )}
      </Each>
    </View>
  );
}

function UsageRow(props: { activity: RequestActivity; modelName?: string; onOpen: () => void }): JSX.Element {
  const client = () => agentName(props.activity.agent);
  const target = () => props.activity.model || props.activity.path;
  const outcome = () => outcomeOf(props.activity);
  const usage = computed(() => usageParts(props.activity));
  const cost = () => props.activity.costUsd === undefined ? "—" : formatMoney(props.activity.costUsd);
  const at = () => props.activity.at * 1_000;
  const summary = () => usage().map(({ value, unit }) => [value, unit].join(" ")).join(", ");
  return (
    <PressTarget
      accessibilityLabel={[client(), outcome().label, target(), summary(), cost(), formatTimestamp(at(), true)].filter(Boolean).join(", ") + ". View receipt"}
      onPress={props.onOpen}
      class="rounded-lg py-2.5 hover:bg-accent/60 active:bg-accent"
    >
      <View class={`${COLUMNS} gap-y-2 @max-[720px]/records:grid-cols-[1fr_1.3fr_112px] @max-[480px]/records:grid-cols-[1fr_auto] @max-[480px]/records:px-0 @max-[280px]/records:gap-x-1.5`}>
        <Text class="text-xs text-muted-foreground @max-[720px]/records:col-start-3 @max-[720px]/records:row-start-2 @max-[720px]/records:text-right @max-[480px]/records:col-start-2" style={{ fontVariant: ["tabular-nums"] }}>{formatTimestamp(at())}</Text>
        <View class="min-w-0 flex-row items-center gap-2">
          <AgentMark compact id={props.activity.agent} name={client()} />
          <Text class="min-w-0 shrink text-sm font-semibold text-foreground">{client()}</Text>
        </View>
        <View class="min-w-0 flex-row items-center gap-2 @max-[480px]/records:col-start-1 @max-[480px]/records:row-start-2">
          <If when={props.activity.model} else={<View class="size-6 items-center justify-center"><Icon source={icons.network} muted /></View>}>
            {(id) => <ModelMark id={id()} />}
          </If>
          <Text class="min-w-0 flex-1 line-clamp-2 text-sm text-foreground" tooltip={target()}>{props.modelName || target()}</Text>
        </View>
        <View class="min-w-0 flex-row items-center gap-1.5 @max-[720px]/records:justify-end">
          <If when={outcome().tone === "success"} else={
            <Text class={`shrink text-xs font-medium @max-[720px]/records:text-right @max-[480px]/records:max-w-24 @max-[280px]/records:max-w-20 ${TONE_TEXT[outcome().tone]}`}>{outcome().label}</Text>
          }>
            <Icon source={icons.shieldCheck} size={14} color={token("success")} />
            <Text class="text-xs text-muted-foreground">{outcome().label}</Text>
          </If>
        </View>
        <View class="min-w-0 items-end gap-0.5 @max-[720px]/records:items-start"
          tooltip={usageRows(props.activity).map(([label, value]) => `${label}: ${value}`).join("\n")}>
          <If when={!usage().length}><Text class="text-xs text-muted-foreground">—</Text></If>
          <Each of={usage()} key={(part) => part.unit}>
            {(part) => <Text class="text-sm text-foreground" style={{ fontVariant: ["tabular-nums"] }}>
              <Text>{part().value}</Text>
              <Text class="text-xs text-muted-foreground">{` ${part().unit}`}</Text>
            </Text>}
          </Each>
        </View>
        <Text class="text-right text-sm font-medium text-foreground @max-[720px]/records:text-left @max-[480px]/records:text-right @max-[280px]/records:text-xs" style={{ fontVariant: ["tabular-nums"] }}>{cost()}</Text>
      </View>
    </PressTarget>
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
      <View class="gap-5 pb-2">
        <If when={record.error()}>
          <Text class="text-sm text-destructive">Could not refresh this record. The list's copy is shown.</Text>
        </If>
        <Evidence activity={activity()} />
        <If when={activity().receiptId}>
          <SignedReceipt recordId={activity().id} />
        </If>
      </View>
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
  const icon = cancelled ? icons.circleStop : !activity.leftDevice ? icons.ban : receiptVerified ? icons.shieldCheck : icons.shieldX;
  return { icon, tone, title, detail } as const;
}

function Evidence(props: { activity: RequestActivity }): JSX.Element {
  const a = () => props.activity;
  const result = computed(() => verdict(a()));
  const outcome = () => outcomeOf(a());
  const failed = () => a().leftDevice && (a().status < 200 || a().status >= 300);
  const deliveryUnconfirmed = () => a().leftDevice && a().verified !== false && !a().receiptId && (a().status === 502 || a().status === 504);
  const notes = () => [
    a().streamed ? "Streamed response." : undefined,
    a().localPolicyApplied ? "The verifier applied its routing policy before sending; the receipt binds those bytes." : undefined,
    a().rewritten ? "The service rewrote the request before inference; the receipt records it." : undefined,
  ].filter(Boolean).join(" ");
  const detailIsPlain = () => a().leftDevice && [402, 403, 429].includes(a().status);
  return (
    <View class="gap-4">
      <View class={`gap-1 rounded-xl border p-3 ${result().tone === "success" ? "border-success/30 bg-success/10" : result().tone === "danger" ? "border-destructive/30 bg-destructive/10" : "border-border bg-muted/40"}`}>
        <View class="flex-row items-center gap-2">
          <Icon source={result().icon} color={toneColor(result().tone)} />
          <Text class={`min-w-0 flex-1 text-sm font-semibold ${TONE_TEXT[result().tone]}`}>{result().title}</Text>
        </View>
        <Text class="select-text text-xs text-muted-foreground">{result().detail}</Text>
      </View>
      <View class="gap-3">
        <Detail term="Agent">
          <View class="flex-row items-center gap-2">
            <AgentMark compact id={a().agent} name={agentName(a().agent)} />
            <View class="min-w-0 flex-1"><Value text={agentName(a().agent)} /></View>
          </View>
        </Detail>
        <Detail term="Request"><Value mono text={a().method + " " + a().path} /></Detail>
        <If when={a().model}>{(id) => <Detail term="Model">
          <View class="flex-row items-center gap-2">
            <ModelMark id={id()} />
            <View class="min-w-0 flex-1"><Value mono text={id()} /></View>
          </View>
        </Detail>}</If>
        <Detail term="Outcome">
          <View class="flex-row items-center gap-2">
            <StateLabel tone={outcome().tone} text={outcome().label} />
            <If when={failed()}><Text class="text-xs text-muted-foreground">{`HTTP ${a().status}`}</Text></If>
          </View>
        </Detail>
        <Detail term="Network">
          <Value text={!a().leftDevice ? "Blocked locally; request content did not leave this device."
            : deliveryUnconfirmed() ? "The request entered upstream delivery; whether the service received it could not be confirmed."
            : "Forwarded to the attested service."} />
        </Detail>
        <Detail term="Usage">
          <View class="gap-1.5">
            <Each of={usageRows(a())} key="index">
              {(row) => (
                <View class="flex-row justify-between gap-4">
                  <Text class="text-sm text-muted-foreground">{row()[0]}</Text>
                  <Text class="text-sm text-foreground" style={{ fontVariant: ["tabular-nums"] }}>{row()[1]}</Text>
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
          <Text class="select-text text-sm text-foreground">{a().detail}</Text>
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
    <View class="gap-1.5 border-t border-border pt-3">
      <Text role="header" class="text-xs font-semibold text-foreground">{props.title}</Text>
      <Text class="select-text text-xs text-muted-foreground">{props.text}</Text>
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
  const { copy, isCopied } = useCopy();
  return (
    <View class="gap-2 border-t border-border pt-3">
      <If when={!receipt.error()} else={<Text class="text-sm text-destructive">Could not load the signed receipt.</Text>}>
        <If when={receipt()} else={<Text class="text-xs text-muted-foreground">Loading the signed receipt…</Text>}>
          {(document) => (
            <View class="gap-2">
              <View class="flex-row items-start justify-between gap-3">
                <View class="min-w-0 flex-1 gap-0.5">
                  <Text role="header" class="text-xs font-semibold text-foreground">Signed receipt</Text>
                  <Text class="text-xs text-muted-foreground">Indented for reading; Copy gives the original document. It holds hashes and verification metadata, not request or response content.</Text>
                </View>
                <IconButton size="sm" label="Copy signed receipt" icon={isCopied(document()) ? icons.check : icons.copy} onPress={() => void copy(document())} />
              </View>
              <Scroll horizontal class="rounded-xl bg-muted/50">
                <Text class="select-text p-3 font-mono text-xs text-foreground">{readableReceipt(document())}</Text>
              </Scroll>
            </View>
          )}
        </If>
      </If>
    </View>
  );
}
