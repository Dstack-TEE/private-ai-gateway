// The catalog's kinds, price columns and labels, as the React renderer's
// `lib/models.ts` defines them.
import type { ModelKind, ModelSummary } from "../../shared/contracts";
import { icons, type IconSource } from "../ui/icons";
import { currency, formatCompact } from "./format";

export const MODEL_KINDS: { value: ModelKind; label: string; icon: IconSource }[] = [
  { value: "chat", label: "Text", icon: icons.type },
  { value: "embeddings", label: "Embeddings", icon: icons.database },
  { value: "decisions", label: "Decisions", icon: icons.listChecks },
  { value: "image", label: "Images", icon: icons.image },
  { value: "transcription", label: "Transcription", icon: icons.mic },
  { value: "speech", label: "Speech", icon: icons.audioLines },
  { value: "rerank", label: "Rerank", icon: icons.scanSearch },
];

/** A figure column in a kind's models table; the header carries the unit. */
export interface ModelColumn {
  label: string;
  value(model: ModelSummary): string | undefined;
  /** Shown only while a model in the table has a value. */
  optional?: boolean;
  /** Left out of a narrow table, which keeps the price columns. */
  secondary?: boolean;
}

const rate = (label: string, price: (model: ModelSummary) => number | undefined, options: Partial<ModelColumn> = {}): ModelColumn => ({
  label,
  value: (model) => {
    const amount = price(model);
    return amount === undefined ? undefined : currency(amount);
  },
  ...options,
});
const context: ModelColumn = { label: "Context", value: (model) => model.contextLength ? formatCompact(model.contextLength) : undefined, secondary: true };
const input = rate("Input/M", (model) => model.inputPricePerMillion);
const output = rate("Output/M", (model) => model.outputPricePerMillion);
// A zero cache rate means the service does not price the cache, as on the RedPill web.
const cacheRead = rate("Cache read/M", (model) => model.cacheReadPricePerMillion || undefined, { optional: true, secondary: true });
const cacheWrite = rate("Cache write/M", (model) => model.cacheWritePricePerMillion || undefined, { optional: true, secondary: true });

const KIND_COLUMNS: Record<ModelKind, ModelColumn[]> = {
  chat: [context, input, output, cacheRead, cacheWrite],
  embeddings: [context, input],
  rerank: [context, input],
  decisions: [input, output],
  image: [rate("Price / image", (model) => model.imagePrice)],
  transcription: [rate("Price / min", (model) => model.audioPricePerSecond === undefined ? undefined : model.audioPricePerSecond * 60)],
  speech: [rate("Price / 1M characters", (model) => model.speechPricePerCharacter === undefined ? undefined : model.speechPricePerCharacter * 1_000_000)],
};

export function modelColumns(kind: ModelKind, models: ModelSummary[]): ModelColumn[] {
  return KIND_COLUMNS[kind].filter((column) => !column.optional || models.some((model) => column.value(model) !== undefined));
}

/** Every price that applies to the model's kind, labelled for a details list. */
export function modelPrices(model: ModelSummary): { label: string; value: string }[] {
  const unit = (price: number | undefined, label: string, text: (price: number) => string) => price === undefined ? [] : [{ label, value: text(price) }];
  switch (model.kind) {
    case "image": return unit(model.imagePrice, "Image", (price) => `${currency(price)} / image`);
    case "transcription": return unit(model.audioPricePerSecond, "Audio", (price) => `${currency(price * 60)} / min`);
    case "speech": return unit(model.speechPricePerCharacter, "Speech", (price) => `${currency(price * 1_000_000)} / 1M characters`);
    default: {
      const perMillion = (column: ModelColumn, label: string, price: number | undefined) =>
        price === undefined || !KIND_COLUMNS[model.kind].includes(column) ? [] : [{ label, value: `${currency(price)} / 1M tokens` }];
      return [
        ...perMillion(input, "Input", model.inputPricePerMillion),
        ...perMillion(output, "Output", model.outputPricePerMillion),
        ...perMillion(cacheRead, "Cache read", model.cacheReadPricePerMillion || undefined),
        ...perMillion(cacheWrite, "Cache write", model.cacheWritePricePerMillion || undefined),
      ];
    }
  }
}

export function modelLifecycle(model: ModelSummary, now = Date.now()): { status: "deprecated" | "deprecating"; date: number } | undefined {
  if (!model.deprecationDate) return undefined;
  const date = model.deprecationDate * 1_000;
  return { status: date > now ? "deprecating" : "deprecated", date };
}

export function modelMatches(model: ModelSummary, search: string): boolean {
  const text = search.trim().toLowerCase();
  return !text || model.name.toLowerCase().includes(text) || model.id.toLowerCase().includes(text);
}

const CAPABILITY_LABELS: Record<string, string> = {
  tools: "Tool use",
  reasoning: "Reasoning",
  structured_outputs: "Structured outputs",
  json_mode: "JSON mode",
  logprobs: "Log probabilities",
};

/** A catalog feature or modality as a label: `tools` is "Tool use", `image` is "Image". */
export function catalogLabel(value: string): string {
  const label = CAPABILITY_LABELS[value] ?? value.replaceAll("_", " ");
  return label.charAt(0).toUpperCase() + label.slice(1);
}

export function hasContextWindow(model: ModelSummary): boolean {
  return model.kind !== "image" && model.kind !== "transcription";
}

export function hasOutputTokens(model: ModelSummary): boolean {
  return KIND_COLUMNS[model.kind].includes(output);
}

/** The service marks TEE models in the name; the TEE badge says it once. */
export function displayName(model: ModelSummary): string {
  return model.isTee ? model.name.replace(/ \[TEE\]$/, "") : model.name;
}
