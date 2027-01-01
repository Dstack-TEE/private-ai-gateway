import type { WindowRef } from "nsh/desktop";

type MainWindow = Pick<WindowRef, "hide" | "minimize" | "focus">;
type DockVisibility = (visible: boolean) => Promise<void>;

/** Finder, menus and sign-in can all reopen the window during an asynchronous close. */
export function createWindowPresentation() {
  let revision = 0;
  let dock: DockVisibility | undefined;

  async function focus(win: MainWindow) {
    const request = ++revision;
    try {
      if (dock) await dock(true);
      if (request === revision) dock = undefined;
    } finally {
      // A failed Dock change must never strand the window in the menu bar.
      if (request === revision) win.focus();
    }
  }

  async function close(win: MainWindow, trayAvailable: () => Promise<boolean>, setDockVisible?: DockVisibility) {
    const request = ++revision;
    const tray = await trayAvailable();
    if (request !== revision) return;
    if (!tray) {
      win.minimize();
      return;
    }
    win.hide();
    dock = setDockVisible;
    await dock?.(false);
  }

  return { focus, close, requested: () => revision !== 0 };
}

export const mainWindow = createWindowPresentation();
