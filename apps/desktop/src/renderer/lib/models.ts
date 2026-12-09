import { AudioLines, Database, ImageIcon, ListChecks, Mic, ScanSearch, Type, type LucideIcon } from "lucide-react";
import type { ModelKind, ModelSummary } from "../../shared/contracts";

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

const usd = new Intl.NumberFormat(undefined, { style: "currency", currency: "USD", minimumFractionDigits: 2, maximumFractionDigits: 6 });

/**
 * A model's price in its kind's unit, as the RedPill web shows it: per image,
 * per minute of audio, or per million input and output tokens. Image and
 * transcription models bill by their unit, so their token rates are not shown.
 */
export function modelPrice(model: ModelSummary): string | undefined {
  const unit = unitPrice(model);
  if (unit) return unit.value;
  const rates = [[model.inputPricePerMillion, "in"], [model.outputPricePerMillion, "out"]] as const;
  const listed = rates.flatMap(([price, side]) => price === undefined ? [] : [`${usd.format(price)} ${side}`]);
  return listed.length ? `${listed.join(" · ")} / 1M tokens` : undefined;
}

/**
 * The Models table's price columns, as on the RedPill web: the header carries
 * the unit and a cell only the amount. Token rates apply to models billed by
 * tokens, a unit price to its kind. An `optional` column shows only while a
 * listed model has its price; a zero cache rate means none, as on the web.
 */
export const PRICE_COLUMNS: { label: string; optional: boolean; price(model: ModelSummary): number | undefined }[] = [
  { label: "Input/M", optional: false, price: (model) => tokenRate(model, model.inputPricePerMillion) },
  { label: "Output/M", optional: false, price: (model) => tokenRate(model, model.outputPricePerMillion) },
  { label: "Cache read/M", optional: true, price: (model) => tokenRate(model, model.cacheReadPricePerMillion || undefined) },
  { label: "Cache write/M", optional: true, price: (model) => tokenRate(model, model.cacheWritePricePerMillion || undefined) },
  { label: "Image", optional: true, price: (model) => model.kind === "image" ? model.imagePrice : undefined },
  { label: "Audio/min", optional: true, price: (model) => model.kind === "transcription" && model.audioPricePerSecond !== undefined ? model.audioPricePerSecond * 60 : undefined },
  { label: "Speech/M chars", optional: true, price: (model) => model.kind === "speech" && model.speechPricePerCharacter !== undefined ? model.speechPricePerCharacter * 1_000_000 : undefined },
];

function tokenRate(model: ModelSummary, price: number | undefined): number | undefined {
  return unitPrice(model) ? undefined : price;
}

/** An amount in US dollars, with two to six decimals. */
export function formatUsd(value: number): string {
  return usd.format(value);
}

/** Every price that applies to the model's kind, labelled for a details list. */
export function modelPrices(model: ModelSummary): { label: string; value: string }[] {
  const unit = unitPrice(model);
  if (unit) return unit.value === undefined ? [] : [{ label: unit.label, value: unit.value }];
  const perMillion = (label: string, price: number | undefined) => price === undefined ? [] : [{ label, value: `${usd.format(price)} / 1M tokens` }];
  return [
    ...perMillion("Input", model.inputPricePerMillion),
    ...perMillion("Output", model.outputPricePerMillion),
    ...perMillion("Cache read", model.cacheReadPricePerMillion || undefined),
    ...perMillion("Cache write", model.cacheWritePricePerMillion || undefined),
  ];
}

/**
 * The price of a model billed per image, minute of audio or speech character,
 * labelled; undefined for a model billed by tokens.
 */
function unitPrice(model: ModelSummary): { label: string; value: string | undefined } | undefined {
  const format = (price: number | undefined, text: (price: number) => string) => price === undefined ? undefined : text(price);
  switch (model.kind) {
    case "image": return { label: "Image", value: format(model.imagePrice, (price) => `${usd.format(price)} / image`) };
    case "transcription": return { label: "Audio", value: format(model.audioPricePerSecond, (price) => `${usd.format(price * 60)} / min`) };
    case "speech": return { label: "Speech", value: format(model.speechPricePerCharacter, (price) => `${usd.format(price * 1_000_000)} / 1M characters`) };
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
