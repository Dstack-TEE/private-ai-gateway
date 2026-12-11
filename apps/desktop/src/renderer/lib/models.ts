import { AudioLines, Database, ImageIcon, ListChecks, Mic, ScanSearch, Type, type LucideIcon } from "lucide-react";
import type { ModelKind, ModelSummary } from "../../shared/contracts";
import { currency, formatCompact } from "./format";

/** The model kinds in the RedPill web models page's order, with its labels and icons. */
export const MODEL_KINDS: { value: ModelKind; label: string; icon: LucideIcon }[] = [
  { value: "chat", label: "Text", icon: Type },
  { value: "embeddings", label: "Embeddings", icon: Database },
  { value: "decisions", label: "Decisions", icon: ListChecks },
  { value: "image", label: "Images", icon: ImageIcon },
  { value: "transcription", label: "Transcription", icon: Mic },
  { value: "speech", label: "Speech", icon: AudioLines },
  { value: "rerank", label: "Rerank", icon: ScanSearch },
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

/**
 * Each kind's columns, as the RedPill web pricing table groups models by kind
 * so every price in a column shares its unit. Image and transcription models
 * take a prompt or a file, so they have no context window.
 */
const KIND_COLUMNS: Record<ModelKind, ModelColumn[]> = {
  chat: [context, input, output, cacheRead, cacheWrite],
  embeddings: [context, input],
  rerank: [context, input],
  decisions: [input, output],
  image: [rate("Price / image", (model) => model.imagePrice)],
  transcription: [rate("Price / min", (model) => model.audioPricePerSecond === undefined ? undefined : model.audioPricePerSecond * 60)],
  speech: [rate("Price / 1M characters", (model) => model.speechPricePerCharacter === undefined ? undefined : model.speechPricePerCharacter * 1_000_000)],
};

/** The columns of a table of one kind's models. */
export function modelColumns(kind: ModelKind, models: ModelSummary[]): ModelColumn[] {
  return KIND_COLUMNS[kind].filter((column) => !column.optional || models.some((model) => column.value(model) !== undefined));
}

/** Every price that applies to the model's kind, labelled for a details list. */
export function modelPrices(model: ModelSummary): { label: string; value: string }[] {
  const unit = unitPrice(model);
  if (unit) return unit.value === undefined ? [] : [{ label: unit.label, value: unit.value }];
  // The rates the kind's table shows: embeddings and rerank models return no output tokens.
  const perMillion = (column: ModelColumn, label: string, price: number | undefined) =>
    price === undefined || !KIND_COLUMNS[model.kind].includes(column) ? [] : [{ label, value: `${currency(price)} / 1M tokens` }];
  return [
    ...perMillion(input, "Input", model.inputPricePerMillion),
    ...perMillion(output, "Output", model.outputPricePerMillion),
    ...perMillion(cacheRead, "Cache read", model.cacheReadPricePerMillion || undefined),
    ...perMillion(cacheWrite, "Cache write", model.cacheWritePricePerMillion || undefined),
  ];
}

/**
 * The price of a model billed per image, minute of audio or speech character,
 * labelled; undefined for a model billed by tokens.
 */
function unitPrice(model: ModelSummary): { label: string; value: string | undefined } | undefined {
  const format = (price: number | undefined, text: (price: number) => string) => price === undefined ? undefined : text(price);
  switch (model.kind) {
    case "image": return { label: "Image", value: format(model.imagePrice, (price) => `${currency(price)} / image`) };
    case "transcription": return { label: "Audio", value: format(model.audioPricePerSecond, (price) => `${currency(price * 60)} / min`) };
    case "speech": return { label: "Speech", value: format(model.speechPricePerCharacter, (price) => `${currency(price * 1_000_000)} / 1M characters`) };
    default: return undefined;
  }
}

/**
 * Whether the service has retired the model or will, from its deprecation
 * date, as the RedPill web's `getModelLifecycle` decides.
 */
export function modelLifecycle(model: ModelSummary, now = Date.now()): { status: "deprecated" | "deprecating"; date: number } | undefined {
  if (!model.deprecationDate) return undefined;
  const date = model.deprecationDate * 1_000;
  return { status: date > now ? "deprecating" : "deprecated", date };
}

/** Whether the model's name or id contains the search text, ignoring case. */
export function modelMatches(model: ModelSummary, search: string): boolean {
  const text = search.trim().toLowerCase();
  return !text || model.name.toLowerCase().includes(text) || model.id.toLowerCase().includes(text);
}

// Labels for the catalog's supported features; the first three are the RedPill web's capability filters.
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

/** Whether a token context window applies: image and transcription models take a prompt or a file. */
export function hasContextWindow(model: ModelSummary): boolean {
  return model.kind !== "image" && model.kind !== "transcription";
}

/** Whether the model returns tokens, as its kind's table has an output rate. */
export function hasOutputTokens(model: ModelSummary): boolean {
  return KIND_COLUMNS[model.kind].includes(output);
}
