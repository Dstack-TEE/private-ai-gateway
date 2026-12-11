import { createContext, useContext } from "react";
import type { AboutLink, AppState, RequestActivity } from "../../shared/contracts";
import type { useAgents } from "../hooks/use-agents";
import type { useUpdates } from "../updates";

/** The pages in sidebar order, which Ctrl+1–5 (⌘1–5 on macOS) show in the desktop app. */
export const PAGE_SHORTCUTS = ["overview", "agents", "usage", "models", "settings"] as const;

export type AppDialog =
  | { kind: "profiles"; repair: boolean }
  | { kind: "setup-profile" | "privacy" | "local-api" | "local-api-example" | "notifications" | "web-ui" }
  | { kind: "usage-proof"; activity: RequestActivity };

/** What the window around the pages (`AppLayout`) shares with its pages and dialogs. */
export interface Shell {
  state: AppState;
  agents: ReturnType<typeof useAgents>;
  updates: ReturnType<typeof useUpdates>;
  /** Undefined until it has been read; empty while it is unavailable. */
  clientKey: string | undefined;
  clientKeyVisible: boolean;
  toggleClientKey(): void;
  /** Replaces the key and shows the new one; the caller presents a failure. */
  rotateClientKey(): Promise<void>;
  /** A settings change is applying; controls that change settings wait. */
  applying: boolean;
  startingBackend: boolean;
  startBackend(): void;
  /** Restarts the desktop app; absent in the web UI. */
  relaunch: (() => void) | undefined;
  /** Protection is starting or stopping at the window's request. */
  protectionPending: boolean;
  toggleProtection(): void;
  /** Asks first when protection must stop. */
  resetSettings(): void;
  /** A dialog request never replaces an open dialog, only one that is animating out. */
  openDialog(dialog: AppDialog): void;
  /** Profiles, or a new profile when there is none. */
  openProfiles(): void;
  openAboutLink(target: AboutLink): void;
}

export const ShellContext = createContext<Shell | null>(null);

export function useShell(): Shell {
  const shell = useContext(ShellContext);
  if (!shell) throw new Error("Pages render inside AppLayout");
  return shell;
}
