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
  if (model.kind === "image") return model.imagePrice === undefined ? undefined : `${usd.format(model.imagePrice)} / image`;
  if (model.kind === "transcription") return model.audioPricePerSecond === undefined ? undefined : `${usd.format(model.audioPricePerSecond * 60)} / min`;
  if (model.kind === "speech") return model.speechPricePerCharacter === undefined ? undefined : `${usd.format(model.speechPricePerCharacter * 1_000_000)} / 1M characters`;
  return tokenRates(model, [[model.inputPricePerMillion, "in"], [model.outputPricePerMillion, "out"]]);
}

/**
 * A token-priced model's cache rates per million tokens. A zero rate means
 * the service does not price the cache, so the RedPill web leaves it out.
 */
export function modelCachePrice(model: ModelSummary): string | undefined {
  if (!hasTokenPrices(model)) return undefined;
  const rates = tokenRates(model, [[model.cacheReadPricePerMillion || undefined, "read"], [model.cacheWritePricePerMillion || undefined, "write"]]);
  return rates && `Cache ${rates}`;
}

function tokenRates(model: ModelSummary, rates: [number | undefined, string][]): string | undefined {
  const listed = rates.flatMap(([price, side]) => price === undefined ? [] : [`${usd.format(price)} ${side}`]);
  return listed.length ? `${listed.join(" · ")} / 1M tokens` : undefined;
}

/** Every price that applies to the model's kind, labelled for a details list. */
export function modelPrices(model: ModelSummary): { label: string; value: string }[] {
  const unit = (label: string, price: number | undefined, value: (price: number) => string) => price === undefined ? [] : [{ label, value: value(price) }];
  const perMillion = (label: string, price: number | undefined) => unit(label, price, (price) => `${usd.format(price)} / 1M tokens`);
  if (model.kind === "image") return unit("Image", model.imagePrice, (price) => `${usd.format(price)} / image`);
  if (model.kind === "transcription") return unit("Audio", model.audioPricePerSecond, (price) => `${usd.format(price * 60)} / min`);
  if (model.kind === "speech") return unit("Speech", model.speechPricePerCharacter, (price) => `${usd.format(price * 1_000_000)} / 1M characters`);
  return [
    ...perMillion("Input", model.inputPricePerMillion),
    ...perMillion("Output", model.outputPricePerMillion),
    ...perMillion("Cache read", model.cacheReadPricePerMillion || undefined),
    ...perMillion("Cache write", model.cacheWritePricePerMillion || undefined),
  ];
}

/** Whether the model bills by tokens rather than by image, minute or character. */
function hasTokenPrices(model: ModelSummary): boolean {
  return model.kind !== "image" && model.kind !== "transcription" && model.kind !== "speech";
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
