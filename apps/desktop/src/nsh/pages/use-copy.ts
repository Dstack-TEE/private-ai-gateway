import { cleanup, signal } from "nsh";
import { api, report } from "../session";

/**
 * Copies `text` and says so for a moment. The desktop API keeps a secret out
 * of clipboard history where it can; the browser has only its clipboard.
 */
export function useCopy() {
  // The copied value (the Local API token too) lives only as long as its page.
  const copied = signal<string | undefined>(undefined);
  let timer: number | undefined;
  let revision = 0;
  cleanup(() => {
    revision++;
    clearTimeout(timer);
  });
  return {
    isCopied: (value: string | undefined) => value !== undefined && copied() === value,
    copy: async (text: string, secret = false) => {
      const started = ++revision;
      try {
        await api.copyText(text, secret);
        if (revision !== started) return;
        copied.set(text);
        clearTimeout(timer);
        timer = setTimeout(() => copied.set(undefined), 1_500);
      } catch (error) {
        if (revision === started) report(error);
      }
    },
  };
}
