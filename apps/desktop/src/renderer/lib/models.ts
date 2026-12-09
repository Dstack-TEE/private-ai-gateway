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
  const rates = [[model.inputPricePerMillion, "in"], [model.outputPricePerMillion, "out"]] as const;
  const listed = rates.flatMap(([price, side]) => price === undefined ? [] : [`${usd.format(price)} ${side}`]);
  return listed.length ? `${listed.join(" · ")} / 1M tokens` : undefined;
}

/** Whether a token context window applies: image and transcription models take a prompt or a file. */
export function hasContextWindow(model: ModelSummary): boolean {
  return model.kind !== "image" && model.kind !== "transcription";
}
