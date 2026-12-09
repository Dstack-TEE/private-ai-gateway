import React from "react";
import { cn } from "../lib/utils";

/** A labelled value in a two-column grid; `wide` spans both columns. */
export function Detail({
  label,
  value,
  mono = false,
  wide = false,
}: {
  label: string;
  value: string;
  mono?: boolean;
  wide?: boolean;
}): React.JSX.Element {
  return (
    <div className={cn("min-w-0", wide && "col-span-full")}>
      <span className="mb-0.5 block text-xs text-muted-foreground">{label}</span>
      <strong className={cn("block select-text", mono ? "font-mono text-xs font-medium wrap-anywhere" : "font-semibold")}>{value}</strong>
    </div>
  );
}

/** Says why a list is empty and, when there is one, offers the way to fill it (GNOME placeholder pages). */
export function EmptyState({ text, action, className }: { text: string; action?: React.ReactNode; className?: string }): React.JSX.Element {
  return <div className={cn("grid min-h-18 place-content-center place-items-center gap-2 p-3.25 text-center text-xs text-muted-foreground", className)}>{text}{action}</div>;
}

/** A term in a dialog's evidence list: a `dl` with a narrow term column, as in the request receipt. */
export function EvidenceTerm({ children }: React.PropsWithChildren): React.JSX.Element {
  return <dt className="font-semibold text-muted-foreground max-[440px]:mt-1.25">{children}</dt>;
}

export function EvidenceValue({ className, children }: React.PropsWithChildren<{ className?: string }>): React.JSX.Element {
  return <dd className={cn("min-w-0 select-text wrap-anywhere text-muted-foreground", className)}>{children}</dd>;
}

export function EvidenceCode({ children }: React.PropsWithChildren): React.JSX.Element {
  return <code className="mt-0.5 block text-muted-foreground">{children}</code>;
}
