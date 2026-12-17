import { resolve, sep } from "node:path";
import { expect, test } from "@playwright/test";
import { LOADING_STATE } from "../../src/shared/contracts.generated.ts";

test("closing the editor cancels delayed login and balance work", async ({ page }) => {
  const site = resolve(import.meta.dirname, "../../runtime/web-dist");
  const login = Promise.withResolvers();
  const balance = Promise.withResolvers();
  const cancelled = [];
  let starts = 0;
  let polls = 0;
  let reads = 0;
  let saves = 0;
  const state = {
    ...LOADING_STATE, backendConnected: true,
    protection: { ...LOADING_STATE.protection, phase: "stopped", title: "Not protected",
      action: { ...LOADING_STATE.protection.action, enabled: true } },
  };
  await page.route("https://pap.test/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/bootstrap") return route.fulfill({ json: { version: "0.15.0" } });
    if (pathname === "/api/events") return route.fulfill({ contentType: "text/event-stream", body: "retry: 60000\n\n" });
    if (!pathname.startsWith("/api/rpc/")) {
      const path = resolve(site, pathname === "/settings" ? "index.html" : pathname.slice(1));
      return path.startsWith(site + sep) ? route.fulfill({ path }) : route.abort();
    }
    const method = pathname.split("/").at(-1);
    const reply = (result) => route.fulfill({ json: { result } });
    switch (method) {
      case "get_state": return reply(state);
      case "get_appearance": return reply("system");
      case "get_launch_preferences": return reply({});
      case "get_update_notice": return reply({ installation: "manual", currentVersion: "0.15.0", version: null, commands: [] });
      case "begin_account_login": {
        const id = ++starts;
        if (id === 1) await login.promise;
        return reply({ id: String(id), url: "https://pap.test/login", userCode: null });
      }
      case "cancel_account_login":
        cancelled.push(route.request().postDataJSON().id);
        return reply(null);
      case "poll_account_login":
        polls++;
        return reply({ auth: { kind: "oauth", accountId: "test", accountName: "Example" }, workspaces: [] });
      case "get_account_balance":
        reads++;
        await balance.promise;
        return reply({ usedPercent: null, balanceUsd: "2", scope: {} });
      case "save_account_login":
        saves++;
        return reply(null);
      default: return route.abort();
    }
  });

  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.goto("https://pap.test/settings?section=profile-setup");
  await button("Sign In to RedPill").click();
  await expect.poll(() => starts).toBe(1);
  await button("Close").click();
  login.resolve();
  await expect.poll(() => cancelled).toEqual(["1"]);

  await expect(page.getByRole("dialog")).toHaveCount(0);
  await button("Add Profile…").click();
  await button("Sign In to RedPill").click();
  await expect.poll(() => reads).toBe(1);
  await button("Close").click();
  const completed = page.waitForResponse("**/get_account_balance");
  balance.resolve();
  await (await completed).finished();
  await expect.poll(() => cancelled).toEqual(["1", "2"]);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await button("Add Profile…").click();
  await expect(button("Sign In to RedPill")).toBeVisible();
  expect(polls).toBe(1);
  expect(saves).toBe(0);
});
