import { AuthoredError } from "../shared/lib/error-message";

export function openAllowed(url: string | undefined): void {
  if (!url) throw new AuthoredError("This link is unavailable");
  const parsed = new URL(url);
  if (parsed.protocol !== "https:") throw new AuthoredError("Only secure external links are allowed");
  window.open(parsed.href, "_blank", "noopener,noreferrer");
}
