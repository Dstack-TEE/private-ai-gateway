import { resolve, sep } from "node:path";
import { expect, test } from "@playwright/test";
import { LOADING_STATE, UNAVAILABLE_STATE } from "../../src/shared/contracts.generated.ts";

async function serveApp(page, overrides = {}) {
  const site = resolve(import.meta.dirname, "../../runtime/web-dist");
  const state = {
    ...LOADING_STATE, backendConnected: true,
    protection: { ...LOADING_STATE.protection, phase: "stopped", title: "Not protected",
      action: { ...LOADING_STATE.protection.action, enabled: true } },
    ...overrides,
  };
  await page.route("https://pap.test/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/bootstrap") return route.fulfill({ json: { version: "0.15.0" } });
    if (pathname === "/api/events") return route.fulfill({ contentType: "text/event-stream", body: "retry: 60000\n\n" });
    if (!pathname.startsWith("/api/rpc/")) {
      const path = resolve(site, ["/", "/settings", "/usage"].includes(pathname) ? "index.html" : pathname.slice(1));
      return path.startsWith(site + sep) ? route.fulfill({ path }) : route.abort();
    }
    const method = pathname.split("/").at(-1);
    const reply = (result) => route.fulfill({ json: { result } });
    switch (method) {
      case "get_state": return reply(state);
      case "list_agents": return reply([]);
      case "query_usage": return reply({ items: [], nextCursor: null, summary: state.sessionUsage, series: [], modelSeries: [], agents: [], models: [] });
      case "get_client_key": return reply("");
      case "get_appearance": return reply("system");
      case "get_launch_preferences": return reply({});
      case "get_update_notice": return reply({ installation: "manual", currentVersion: "0.15.0", version: null, commands: [] });
      default: return route.fallback();
    }
  });
}

test("workspace dialogs retain the originating page and its filters", async ({ page }) => {
  await serveApp(page);
  const button = (name) => page.getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");
  await page.goto("https://pap.test/");
  await button("Privacy verification").click();
  await expect(dialog).toHaveAccessibleName("Privacy verification");
  await expect(page).toHaveURL("https://pap.test/?section=privacy");
  await button("Done").click();
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveURL("https://pap.test/");
  await button("Local API settings").click();
  await expect(dialog).toHaveAccessibleName("Local API settings");
  await page.goBack();
  await expect(dialog).toHaveCount(0);
  await expect(button("Privacy verification")).toBeVisible();

  const usage = "https://pap.test/usage?range=30d&rows=50";
  await page.goto(usage);
  await button("Add Profile…").click();
  await expect(button("Sign In to RedPill")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveURL(usage);
  await expect(page.getByText("Last 30 days", { exact: true })).toBeVisible();
  await button("Add Profile…").click();
  await page.keyboard.press("ControlOrMeta+,");
  await expect(button("Sign In to RedPill")).toBeVisible();
  await button("Close").click();
  await expect(page).toHaveURL("https://pap.test/settings");
});

test("service recovery actions appear on failure and stay hidden during startup", async ({ page }) => {
  await serveApp(page, LOADING_STATE);
  await page.goto("https://pap.test/settings");
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  await expect(page.getByText(LOADING_STATE.protection.title, { exact: true })).toBeVisible();
  const reconnect = page.getByRole("button", { name: "Reconnect", exact: true });
  const start = page.getByRole("button", { name: "Start Background Service" });
  await expect(reconnect).toHaveCount(0);
  await expect(start).toHaveCount(0);
  await expect(page.getByText("Detecting agents…", { exact: true })).toBeVisible();

  await serveApp(page, UNAVAILABLE_STATE);
  await page.goto("https://pap.test/settings");
  await expect(reconnect).toBeVisible();
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  await expect(start).toBeVisible();
});

test("changing pages resets scroll and keeps every model filter reachable on a phone", async ({ page }) => {
  const endpoints = {
    chat: "/v1/chat/completions", image: "/v1/images/generations", embeddings: "/v1/embeddings",
    speech: "/v1/audio/speech", transcription: "/v1/audio/transcriptions", rerank: "/v1/rerank", decisions: "/v1/systemone",
  };
  const models = Object.entries(endpoints).map(([kind, path]) => ({
    supportedEndpoints: [path],
    id: "example/" + kind, name: kind, kind, inputModalities: ["text"], outputModalities: ["text"], capabilities: [],
  }));
  await serveApp(page, { catalog: { revision: "one", fetchedAt: 1, models, removed: [] } });
  await page.setViewportSize({ width: 390, height: 650 });
  await page.goto("https://pap.test/settings");
  const general = page.getByText("General", { exact: true });
  await expect(general).toBeInViewport();
  await page.mouse.move(240, 360);
  await page.mouse.wheel(0, 1200);
  await expect(general).not.toBeInViewport();
  await page.getByRole("button", { name: "Models", exact: true }).click();
  await expect(page.getByText("Catalog", { exact: true })).toBeInViewport();
  const rerank = page.getByRole("radio", { name: "Rerank", exact: true });
  await expect(rerank).toBeInViewport({ ratio: 1 });
  await rerank.click();
  await expect(page.getByRole("table")).toHaveCount(1);
  await expect(page.getByRole("button", { name: "Copy example/rerank" })).toBeVisible();

  await page.getByRole("button", { name: "Overview", exact: true }).click();
  await page.getByRole("button", { name: "Local API examples" }).click();
  const example = page.getByRole("dialog").getByRole("radio", { name: "Rerank", exact: true });
  await expect(example).toBeInViewport({ ratio: 1 });
  await example.click();
  await expect(example).toBeChecked();
});

test("closing the editor cancels delayed login and balance work", async ({ page }) => {
  const login = Promise.withResolvers();
  const balance = Promise.withResolvers();
  const cancelled = [];
  let starts = 0;
  let polls = 0;
  let reads = 0;
  let saves = 0;
  await page.route("https://pap.test/api/rpc/*", async (route) => {
    const method = new URL(route.request().url()).pathname.split("/").at(-1);
    const reply = (result) => route.fulfill({ json: { result } });
    switch (method) {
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

  await serveApp(page);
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
