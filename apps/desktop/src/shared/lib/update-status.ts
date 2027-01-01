/** An update operation under way: a channel change, an installation, or a check, which may be downloading. */
export type UpdateActivity = "changing" | "restarting" | "checking" | undefined;

/**
 * Whether Restart to Update shows: only for a prepared release, and then it
 * stays clickable. A check under way, even one downloading a newer release,
 * leaves the prepared one installable, as VS Code's `Ready` state does; only
 * a channel change or the installation itself replaces the button with
 * status text.
 */
export function offersRestart(ready: boolean, activity: UpdateActivity): boolean {
  return ready && activity !== "changing" && activity !== "restarting";
}

/** The status text of an operation under way; `downloaded` is the percent of a download, `null` when its size is unknown. */
export function activityLabel(activity: UpdateActivity, downloaded: number | null | undefined): string | undefined {
  switch (activity) {
    case "changing": return "Saving update channel…";
    case "restarting": return "Restarting to update…";
    case "checking": return downloaded === undefined ? "Checking for updates…" : downloaded === null ? "Downloading…" : `Downloading… ${downloaded}%`;
    default: return undefined;
  }
}
