import type { DownloadEvent } from "../../shared/contracts";

/**
 * Follows an update download's events (`DownloadEvent`) and reports the whole
 * percent received each time it changes, or `null` when the server sent no
 * size.
 */
export function trackDownload(report: (percent: number | null) => void): (event: DownloadEvent) => void {
  let total: number | null = null;
  let received = 0;
  let reported: number | null | undefined;
  return (event) => {
    if (event.event === "Started") {
      total = event.data.contentLength || null;
      received = 0;
    } else if (event.event === "Progress") {
      received += event.data.chunkLength;
    } else return;
    const percent = total ? Math.min(100, Math.floor(received * 100 / total)) : null;
    if (percent !== reported) report(reported = percent);
  };
}
