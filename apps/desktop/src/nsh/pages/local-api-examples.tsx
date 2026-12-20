// The Local API examples dialog of the React renderer (`local-api-examples.tsx`),
// on NSH's native Dialog: an example per kind the catalog serves, its model,
// and JavaScript, Python or cURL code from the renderer's own generator.
import { computed, signal, Text, View, type JSX } from "nsh";
import { exampleModels, localApiExample, type ExampleKind, type ExampleLanguage } from "../../shared/lib/local-api-example";
import { state } from "../session";
import { IconButton, icons, type IconSource, ModelMark, Segmented, Select, Sheet } from "../ui";
import { useCopy } from "./use-copy";
import { localEndpoint, maskClientKey } from "../../shared/lib/format";

const KINDS: { value: ExampleKind; label: string; icon: IconSource }[] = [
  { value: "chat", label: "Chat", icon: icons.type },
  { value: "images", label: "Images", icon: icons.image },
  { value: "transcription", label: "Transcription", icon: icons.mic },
  { value: "embeddings", label: "Embeddings", icon: icons.database },
  { value: "decisions", label: "Decisions", icon: icons.listChecks },
  { value: "speech", label: "Speech", icon: icons.audioLines },
  { value: "rerank", label: "Rerank", icon: icons.scanSearch },
];

/** `token` is the Local API key; the code shows it masked until `visible`, and Copy takes it in full. */
export function LocalApiExamples(props: { token?: string; visible: boolean; onClose: () => void }): JSX.Element {
  const tab = signal<ExampleKind>("chat");
  const language = signal<ExampleLanguage>("javascript");
  const selection = signal("");
  const { copy, isCopied } = useCopy();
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
      <View class="gap-4">
        <Segmented<ExampleKind> label="Example" value={kind()} options={kinds()} onChange={(value) => tab.set(value)} />
        <Select
          label="Model" renderMark={(id) => <ModelMark id={id()} />}
          value={model()}
          disabled={models().length === 0}
          searchable={models().length > 8}
          options={models().length ? models().map((entry) => ({ value: entry.id, label: entry.name || entry.id })) : [{ value: "", label: "No verified models" }]}
          onChange={(value) => selection.set(value)}
        />
        <View class="flex-row flex-wrap items-center justify-between gap-2">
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
        <View class="rounded-(--radius-group) bg-muted/50">
          <Text class="select-text p-4 font-mono text-xs leading-relaxed text-foreground">{examples()?.shown ?? "Local API example unavailable."}</Text>
        </View>
        <If when={!props.token}>
          <Text class="text-sm text-destructive">The Local API token is unavailable.</Text>
        </If>
      </View>
    </Sheet>
  );
}
