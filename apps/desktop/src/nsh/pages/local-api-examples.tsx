// The Local API examples dialog of the React renderer (`local-api-examples.tsx`),
// on NSH's native Dialog: an example per kind the catalog serves, its model,
// and JavaScript, Python or cURL code from the renderer's own generator.
import { computed, Scroll, signal, Text, View, type JSX } from "nsh";
import { exampleModels, localApiExample, type ExampleKind, type ExampleLanguage } from "../../renderer/lib/local-api-example";
import { api, state } from "../session";
import { Choice, IconButton, Segmented, Sheet, useCopy } from "./kit";
import { icons } from "./icons";
import type { ListenConfig } from "../../shared/contracts";

// From `renderer/lib/format.ts`, which NSH can't load whole: it builds an
// `Intl.PluralRules`, which NSH's engine lacks.
function maskClientKey(key: string): string {
  if (!key) return "Unavailable";
  return `${key.startsWith("sk-pap-") ? "sk-pap-" : ""}${"•".repeat(12)}`;
}

function localEndpoint(config: ListenConfig): string | undefined {
  const host = config.clientHost?.trim() || config.listenAddress.trim();
  if (!host || !Number.isInteger(config.port) || config.port < 1 || config.port > 65_535) return undefined;
  return `http://${host.includes(":") && !host.startsWith("[") ? `[${host}]` : host}:${config.port}`;
}

const KINDS: { value: ExampleKind; label: string }[] = [
  { value: "chat", label: "Chat" },
  { value: "images", label: "Images" },
  { value: "transcription", label: "Transcription" },
  { value: "embeddings", label: "Embeddings" },
  { value: "decisions", label: "Decisions" },
  { value: "speech", label: "Speech" },
  { value: "rerank", label: "Rerank" },
];

/** `token` is the Local API key; the code shows it masked until `visible`, and Copy takes it in full. */
export function LocalApiExamples(props: { token?: string; visible: boolean; onClose: () => void }): JSX.Element {
  const tab = signal<ExampleKind>("chat");
  const language = signal<ExampleLanguage>("javascript");
  const selection = signal("");
  const { copy, isCopied } = useCopy((text, secret) => api.copyText(text, secret));
  const catalog = () => state().catalog?.models ?? [];
  // Chat is always offered; the other kinds only when the catalog has a model for them.
  const kinds = () => KINDS.filter((entry) => entry.value === "chat" || exampleModels(entry.value, catalog()).length > 0);
  const kind = (): ExampleKind => kinds().some((entry) => entry.value === tab()) ? tab() : "chat";
  const models = () => exampleModels(kind(), catalog());
  const model = () => models().some((entry) => entry.id === selection()) ? selection() : models()[0]?.id ?? "";
  const examples = computed(() => {
    const endpoint = state().proxyUrl ?? localEndpoint(state().localApi);
    const key = props.token;
    if (!endpoint || !key) return undefined;
    try {
      const example = (shownKey: string) => localApiExample(kind(), language(), endpoint, model() || "MODEL_ID", shownKey);
      const copied = example(key);
      return { copied, shown: props.visible ? copied : example(maskClientKey(key)) };
    } catch {
      return undefined;
    }
  });
  return (
    <Sheet open title="Local API examples" onClose={props.onClose}>
      <View class="min-h-0 flex-1 gap-4">
        <Scroll horizontal class="flex-none">
          <Segmented<ExampleKind> label="Example" value={kind()} options={kinds()} onChange={(value) => tab.set(value)} />
        </Scroll>
        <Choice
          label="Model"
          value={model()}
          disabled={models().length === 0}
          options={models().length ? models().map((entry) => ({ value: entry.id, label: entry.name || entry.id })) : [{ value: "", label: "No verified models" }]}
          onChange={(value) => selection.set(value)}
        />
        <View class="flex-row items-center justify-between gap-2">
          <Segmented<ExampleLanguage>
            label="Code language"
            value={language()}
            options={[{ value: "javascript", label: "JavaScript" }, { value: "python", label: "Python" }, { value: "curl", label: "cURL" }]}
            onChange={(value) => language.set(value)}
          />
          <IconButton
            label="Copy example"
            icon={isCopied(examples()?.copied) ? icons.check : icons.copy}
            disabled={!examples()}
            onPress={() => { const code = examples()?.copied; if (code) void copy(code, true); }}
          />
        </View>
        <Scroll class="max-h-[360px] min-h-0 rounded-2xl border border-neutral-200 bg-neutral-100/50 dark:border-white/10 dark:bg-white/5">
          <Text class="select-text p-4 font-mono text-xs leading-relaxed text-neutral-950 dark:text-neutral-50">{examples()?.shown ?? "Local API example unavailable."}</Text>
        </Scroll>
        <If when={!props.token}>
          <Text class="text-sm text-red-700 dark:text-red-400">The Local API token is unavailable.</Text>
        </If>
      </View>
    </Sheet>
  );
}
