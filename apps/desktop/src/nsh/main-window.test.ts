import { expect, test } from "nsh/test";
import { createWindowPresentation } from "./main-window";

function windowActions() {
  const actions: string[] = [];
  const win = {
    focus() { actions.push("focus"); },
    hide() { actions.push("hide"); },
    minimize() { actions.push("minimize"); },
  };
  const dock = async (visible: boolean) => { actions.push(visible ? "regular" : "accessory"); };
  return { actions, win, dock };
}

test("close to the menu bar restores the Dock before focus, ordinary focus leaves it alone", async () => {
  const main = createWindowPresentation();
  const { actions, win, dock } = windowActions();
  await main.close(win, async () => true, dock);
  await main.focus(win);
  await main.focus(win);
  expect(actions).toEqual(["hide", "accessory", "regular", "focus", "focus"]);
});

test("reopen wins over a pending tray lookup, and a missing tray keeps the window reachable", async () => {
  const main = createWindowPresentation();
  const { actions, win, dock } = windowActions();
  const closing = main.close(win, async () => true, dock);
  await main.focus(win);
  await closing;
  expect(actions).toEqual(["focus"]);
  await main.close(win, async () => false, dock);
  expect(actions).toEqual(["focus", "minimize"]);
});

test("a rejected Dock restoration still shows the window and retries on the next open", async () => {
  const main = createWindowPresentation();
  const { actions, win, dock } = windowActions();
  const failure = new Error("Dock unavailable");
  let blocked = true;
  await main.close(win, async () => true, async (visible) => {
    if (visible && blocked) throw failure;
    await dock(visible);
  });
  expect(await main.focus(win).catch((error) => error)).toBe(failure);
  blocked = false;
  await main.focus(win);
  expect(actions).toEqual(["hide", "accessory", "focus", "regular", "focus"]);
});
