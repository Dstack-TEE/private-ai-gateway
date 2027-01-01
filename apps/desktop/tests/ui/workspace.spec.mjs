import { createServer } from "node:http";
import { resolve, sep } from "node:path";
import { expect, test } from "@playwright/test";
import { LOADING_STATE, STATE_EVENT, UNAVAILABLE_STATE } from "../../src/shared/contracts.generated.ts";
import app from "../../nsh.json" with { type: "json" };

async function serveApp(page, overrides = {}, origin = "https://pap.test") {
  const site = resolve(import.meta.dirname, "../../runtime/web-dist");
  const state = {
    ...LOADING_STATE, backendConnected: true,
    protection: { ...LOADING_STATE.protection, phase: "stopped", title: "Not protected",
      action: { ...LOADING_STATE.protection.action, enabled: true } },
    ...overrides,
  };
  await page.route(origin + "/**", async (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname === "/api/bootstrap") return route.fulfill({ json: { version: app.version } });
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
      case "get_launch_preferences": return reply({ openAtLogin: false, backgroundAtLogin: false, connectOnLaunch: false });
      case "get_update_notice": return reply({ installation: "manual", currentVersion: "0.15.0", version: null, commands: [], canInstall: false });
      default: return route.fallback();
    }
  });
}

test("workspace dialogs retain the originating page and its filters", async ({ page }) => {
  await serveApp(page);
  const button = (name) => page.getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");
  await page.goto("https://pap.test/");
  await expect(page).toHaveTitle("Overview · Private AI Proxy");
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
  await button("Privacy verification").click();
  await button("Open Usage").click();
  await expect(page).toHaveURL("https://pap.test/usage");
  await page.goBack();
  await expect(page).toHaveURL("https://pap.test/");
  await expect(dialog).toHaveCount(0);

  await page.goto("https://pap.test/settings?section=privacy");
  await button("Open Usage").click();
  await expect(page).toHaveURL("https://pap.test/usage");
  await page.goBack();
  await expect(page).toHaveURL("https://pap.test/settings");
  await expect(dialog).toHaveCount(0);
  await expect(page).toHaveTitle("Settings · Private AI Proxy");
  await page.goForward();
  await expect(page).toHaveURL("https://pap.test/usage");
  await expect(page).toHaveTitle("Usage · Private AI Proxy");

  const usage = "https://pap.test/usage?range=30d&rows=50";
  await page.goto(usage);
  await button("Usage").click();
  await expect(page).toHaveURL(usage);
  await button("Models").click();
  await button("Usage").click();
  await expect(page).toHaveURL(usage);
  await expect(page.getByText("Last 30 days", { exact: true })).toBeVisible();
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

test("settings links respond across both side gutters of the group", async ({ page }) => {
  await serveApp(page);
  await page.goto("https://pap.test/settings");
  const link = page.getByRole("button", { name: "Local API", exact: true });
  await expect(link).toBeInViewport({ ratio: 1 });
  const label = await link.getByText("Local API", { exact: true }).boundingBox();
  const signOut = await page.getByRole("button", { name: "Sign Out" }).boundingBox();
  const y = label.y + label.height / 2;
  const background = () => link.evaluate((row) => getComputedStyle(row).backgroundColor);
  const resting = await background();
  for (const x of [label.x - 8, signOut.x + signOut.width + 8]) {
    await page.mouse.move(x, y);
    await expect.poll(background).not.toBe(resting);
    await page.mouse.move(x, 0);
    await expect.poll(background).toBe(resting);
  }
  await page.mouse.click(label.x - 8, y);
  await expect(page.getByRole("dialog")).toHaveAccessibleName("Local API settings");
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
  let updateChecks = 0;
  await page.route("**/api/rpc/get_update_notice", (route) => {
    updateChecks++;
    return route.fallback();
  });
  await page.goto("https://pap.test/settings");
  await expect(reconnect).toBeVisible();
  expect(updateChecks).toBe(0);
  await page.getByRole("button", { name: "Local API", exact: true }).click();
  await expect(page.getByRole("button", { name: "Rotate" })).toBeDisabled();
  await expect(page.getByText(/Rotate it to restore access/)).toHaveCount(0);
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  await expect(start).toBeVisible();
  await expect(reconnect).toHaveCount(0);
  const service = Promise.withResolvers();
  await page.route("**/api/rpc/start_backend_service", async (route) => {
    await service.promise;
    await route.fulfill({ json: { result: { ...LOADING_STATE, backendConnected: true, sequence: 1 } } });
  });
  await start.click();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await expect(reconnect).toBeDisabled();
  const launch = page.getByRole("switch", { name: "Protect on launch" });
  await expect(page.getByText("Protect on launch", { exact: true })).toBeVisible();
  await expect(launch).toHaveCount(0);
  service.resolve();
  await expect(reconnect).toHaveCount(0);
  await expect(launch).toBeEnabled();
  await expect(launch).not.toBeChecked();
  await expect(page.getByRole("radio", { name: "System" })).toBeChecked();
  await expect.poll(() => updateChecks).toBe(1);
});

test("Settings shows the saved launch switch directly on each visit", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "no-preference" });
  await serveApp(page);
  await page.goto("https://pap.test/");
  const launch = page.getByRole("switch", { name: "Protect on launch" });
  const appearance = page.getByText("Appearance", { exact: true });
  for (const enabled of [true, false]) {
    const read = Promise.withResolvers();
    await page.route("**/api/rpc/get_launch_preferences", async (route) => {
      await read.promise;
      await route.fulfill({ json: { result: { openAtLogin: false, backgroundAtLogin: false, connectOnLaunch: enabled } } });
    }, { times: 1 });
    await page.getByRole("button", { name: "Settings", exact: true }).click();
    const before = await appearance.boundingBox();
    await expect(launch).toHaveCount(0);
    read.resolve();
    await expect(launch).toBeChecked({ checked: enabled });
    expect(await appearance.boundingBox()).toEqual(before);
    await page.getByRole("button", { name: "Overview", exact: true }).click();
  }
});

test("a pending protection change cannot lock the next sign-in", async ({ page }) => {
  await serveApp(page, {
    profiles: [{ id: "work", name: "Work", provider: "custom", remoteUrl: "https://example.test", auth: { kind: "apiKey" }, credentialSaved: true }],
    activeProfileId: "work",
    protection: { phase: "protected", title: "Protected", tone: "success", action: { operation: "stop", enabled: true, label: "Stop" } },
  });
  const stop = Promise.withResolvers();
  await page.route("**/api/session", (route) => route.fulfill({ json: { result: null } }));
  await page.route("**/api/rpc/stop", async (route) => {
    await stop.promise;
    await route.fulfill({ status: 401, json: {} });
  });
  await page.goto("https://pap.test/settings");
  const toggle = page.getByRole("switch", { name: "Protection", exact: true });
  await toggle.click();
  await expect(toggle).toBeDisabled();
  await page.getByRole("button", { name: "Sign Out" }).click();
  await page.getByRole("textbox", { name: "Password" }).fill("test");
  await page.getByRole("button", { name: "Sign In" }).click();
  await expect(toggle).toBeEnabled();
  const lateAnswer = page.waitForResponse("**/api/rpc/stop");
  stop.resolve();
  await lateAnswer;
  await expect(toggle).toBeChecked();
});

test("a page open across an upgrade reloads once, and not after a restart of the same version", async ({ page }) => {
  await serveApp(page);
  let version = app.version;
  let documents = 0;
  let streams = 0;
  page.on("request", (request) => {
    if (request.isNavigationRequest() && request.frame() === page.mainFrame()) documents++;
  });
  await page.route("**/api/bootstrap", (route) => route.fulfill({ json: { version } }));
  // Each stream ends at once, so EventSource keeps reconnecting by itself.
  await page.route("**/api/events", (route) => {
    streams++;
    return route.fulfill({ contentType: "text/event-stream", body: "retry: 50\n\n" });
  });
  const reconnected = async () => {
    const seen = streams;
    await expect.poll(() => streams).toBeGreaterThan(seen + 5);
  };
  await page.goto("https://pap.test/settings");
  await reconnected();
  expect(documents).toBe(1);
  version = "999.0.0";
  await expect.poll(() => documents).toBe(2);
  // The served page is still the old build here; it must not reload again.
  await reconnected();
  expect(documents).toBe(2);
  await expect(page).toHaveURL("https://pap.test/settings");
  await expect(page).toHaveTitle("Settings · Private AI Proxy");
});

test("a failed version check is retried while the reconnected stream stays open", async ({ page }) => {
  const streams = [];
  // A routed answer always ends, so the open streams come from a real server.
  const server = createServer((_, response) => {
    response.writeHead(200, { "Content-Type": "text/event-stream" });
    response.write("retry: 50\n\n");
    streams.push(response);
  });
  await new Promise((listening) => server.listen(0, "127.0.0.1", listening));
  try {
    const origin = `http://127.0.0.1:${server.address().port}`;
    await serveApp(page, {}, origin);
    let documents = 0;
    page.on("request", (request) => {
      if (request.isNavigationRequest() && request.frame() === page.mainFrame()) documents++;
    });
    await page.route("**/api/events", (route) => route.continue());
    await page.goto(origin + "/");
    await expect(page.getByRole("region", { name: "Protection status" })).toBeVisible();
    await expect.poll(() => streams.length).toBe(1);
    let checks = 0;
    await page.route("**/api/bootstrap", (route) =>
      ++checks === 1 ? route.abort() : route.fulfill({ json: { version: "999.0.0" } }));
    streams[0].end();
    await expect.poll(() => checks).toBe(1);
    expect(streams.length).toBe(2);
    expect(documents).toBe(1);
    await expect.poll(() => documents, { timeout: 10_000 }).toBe(2);
  } finally {
    server.closeAllConnections();
    server.close();
  }
});

test("signing in on a page left open across an upgrade reloads it", async ({ page }) => {
  await serveApp(page);
  let signedIn = false;
  let documents = 0;
  page.on("request", (request) => {
    if (request.isNavigationRequest() && request.frame() === page.mainFrame()) documents++;
  });
  await page.route("**/api/bootstrap", (route) => route.fulfill(signedIn ? { json: { version: "999.0.0" } } : { status: 401, json: {} }));
  await page.route("**/api/session", (route) => {
    signedIn = true;
    return route.fulfill({ status: 204 });
  });
  await page.goto("https://pap.test/");
  await page.getByRole("textbox", { name: "Password" }).fill("test");
  await page.getByRole("button", { name: "Sign In" }).click();
  await expect(page).toHaveTitle("Overview · Private AI Proxy");
  expect(documents).toBe(2);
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
  await page.keyboard.press("ControlOrMeta+,");
  await expect(example).toBeChecked();
  await page.keyboard.press("Escape");
  await expect(page).toHaveURL("https://pap.test/settings");
});

test("long model names keep badges together and leave the ID and price columns aligned", async ({ page }) => {
  const models = [
    ["phala/deepseek-v4.1-flash-1214-uncensored", "Phala: DeepSeek V4.1 Flash 1214 Uncensored"],
    ["phala/kimi-k3.1-pro-uncensored", "Phala: Kimi K3.1 Pro Uncensored"],
    ["qwen/coder", "Qwen Coder"],
  ].map(([id, name]) => ({
    id, name, kind: "chat", isTee: true, uncensored: name.endsWith("Uncensored"),
    inputPricePerMillion: 0.3, outputPricePerMillion: 1, cacheReadPricePerMillion: 0.1,
    inputModalities: ["text"], outputModalities: ["text"], capabilities: [], supportedEndpoints: ["/v1/chat/completions"],
  }));
  await serveApp(page, { catalog: { revision: "one", fetchedAt: 1, models, removed: [] } });
  await page.setViewportSize({ width: 1052, height: 844 });
  await page.goto("https://pap.test/");
  await page.getByRole("button", { name: "Models", exact: true }).click();
  const rows = page.getByRole("row").filter({ hasText: "TEE" });
  await expect(rows).toHaveCount(3);
  const heights = await rows.evaluateAll((items) => items.map((row) => row.getBoundingClientRect().height));
  expect(new Set(heights).size).toBe(1);
  const row = rows.first();
  const title = row.getByText("Phala: DeepSeek V4.1 Flash 1214", { exact: true });
  const badge = row.getByText("Uncensored", { exact: true });
  const middle = async (locator) => {
    const box = await locator.boundingBox();
    return box.y + box.height / 2;
  };
  expect(await middle(title)).toBe(await middle(badge));
  await page.setViewportSize({ width: 390, height: 844 });
  await expect.poll(async () => (await middle(badge)) - (await middle(title))).toBeGreaterThan(16);
  await expect(row.getByRole("button", { name: "Copy " + models[0].id })).toBeInViewport({ ratio: 1 });
  await title.click();
  await expect(page.getByRole("dialog")).toContainText(models[0].name);
  await expect(page.getByRole("dialog")).toContainText("Cache read");
});

test("Overview aligns the controls above recent usage and keeps narrow session costs readable", async ({ page }) => {
  const profile = { id: "work", name: "Work", provider: "phala", remoteUrl: "https://example.test", auth: { kind: "apiKey" } };
  await serveApp(page, {
    profiles: [profile], activeProfileId: profile.id, sessionActive: true, clientKeyAvailable: true,
    sessionUsage: { ...LOADING_STATE.sessionUsage, requests: 6, costUsd: 0.000001237 },
  });
  const token = "t".repeat(71);
  await page.route("**/api/rpc/get_client_key", (route) => route.fulfill({ json: { result: token } }));
  const detected = Promise.withResolvers();
  await page.route("**/api/rpc/list_agents", async (route) => {
    await detected.promise;
    const result = [["claude-code", "Claude Code"], ["codex", "Codex"], ["pi", "Pi"], ["opencode", "OpenCode"]]
      .map(([id, name]) => ({ id, name, installed: true, recorded: id === "pi", connected: id === "pi" }));
    return route.fulfill({ json: { result } });
  });
  await page.setViewportSize({ width: 1052, height: 844 });
  await page.goto("https://pap.test/");
  const heading = (name) => page.getByRole("heading", { name, exact: true });
  const api = await heading("Local API").boundingBox();
  const agents = await heading("Agents").boundingBox();
  const usage = await heading("Recent usage").boundingBox();
  expect(agents.y).toBe(api.y);
  expect(agents.x).toBeGreaterThan(api.x);
  expect(usage.x).toBe(api.x);
  expect(usage.y).toBeGreaterThan(agents.y);
  const session = page.getByRole("group", { name: "Usage in this session" });
  const figures = await session.boundingBox();
  const picker = await page.getByRole("button", { name: "Profiles: Work" }).boundingBox();
  expect(figures.y + figures.height).toBe(picker.y + picker.height);
  detected.resolve();
  const connections = page.getByRole("switch", { name: / connection$/ });
  await expect(connections).toHaveCount(3);
  await expect(page.getByRole("switch", { name: "Pi connection" })).toBeChecked();
  const reveal = page.getByRole("button", { name: "Show Local API token" });
  const examples = page.getByRole("button", { name: "Local API examples" });
  const examplesBefore = await examples.boundingBox();
  const copy = await page.getByRole("button", { name: "Copy API token" }).boundingBox();
  const label = await page.getByText("API token", { exact: true }).boundingBox();
  expect(label.x).toBeGreaterThan(copy.x);
  expect(copy.y + copy.height).toBeLessThan(examplesBefore.y);
  await reveal.click();
  await expect(page.getByText(token, { exact: true })).toBeVisible();
  expect(await examples.boundingBox()).toEqual(examplesBefore);
  expect(await heading("Recent usage").boundingBox()).toEqual(usage);
  await page.getByRole("button", { name: "Hide Local API token" }).click();

  const cost = session.getByText("$0.000001237", { exact: true });
  await page.setViewportSize({ width: 948, height: 844 });
  await expect.poll(async () => (await heading("Agents").boundingBox()).x).toBeLessThan(agents.x);
  const requests = session.getByText("6", { exact: true });
  expect((await cost.boundingBox()).height).toBe((await requests.boundingBox()).height);

  await page.setViewportSize({ width: 320, height: 700 });
  await expect.poll(async () => {
    const left = await heading("Local API").boundingBox();
    const right = await heading("Agents").boundingBox();
    return right.x - left.x;
  }).toBe(0);
  await expect(cost).toBeInViewport({ ratio: 1 });
  expect(await cost.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
  await reveal.click();
  const key = await page.getByText(token, { exact: true }).boundingBox();
  const hide = await page.getByRole("button", { name: "Hide Local API token" }).boundingBox();
  expect(key.x + key.width).toBeLessThanOrEqual(hide.x);
  expect(key.y + key.height).toBeLessThanOrEqual((await examples.boundingBox()).y);
  await page.getByRole("button", { name: "View all agents" }).click();
  await expect(page.getByRole("switch", { name: "OpenCode connection" })).toBeVisible();
});

test("the example model mark follows the selected model and generated code", async ({ page }) => {
  const chat = { kind: "chat", supportedEndpoints: ["/v1/chat/completions"], inputModalities: ["text"], outputModalities: ["text"], capabilities: [] };
  const models = [
    { ...chat, id: "deepseek/chat", name: "DeepSeek Chat" },
    { ...chat, id: "qwen/coder", name: "Qwen Coder" },
  ];
  await serveApp(page, { catalog: { revision: "one", fetchedAt: 1, models, removed: [] }, clientKeyAvailable: true });
  await page.route("**/api/rpc/get_client_key", (route) => route.fulfill({ json: { result: "example" } }));
  await page.goto("https://pap.test/");
  await page.getByRole("button", { name: "Local API examples" }).click();
  const sheet = page.getByRole("dialog");
  const picker = sheet.getByRole("combobox", { name: "Model" });
  for (const model of [models[1], models[0]]) {
    await picker.click();
    const option = page.getByRole("option", { name: model.name });
    await expect(option.locator("img")).toBeVisible();
    const mark = await option.locator("img").getAttribute("src");
    await option.click();
    await expect(picker).toHaveText(model.name);
    await expect(picker.locator("img").first()).toHaveAttribute("src", mark);
    await expect(sheet).toContainText(model.id);
  }
});

test("Usage keeps the chart and history in place on return while refreshing the same query", async ({ page }) => {
  await serveApp(page, { backendInstance: "service", usageRevision: 1 });
  const button = (name) => page.getByRole("button", { name, exact: true });
  const history = page.getByRole("heading", { name: "Usage history" });
  const first = Promise.withResolvers();
  const refresh = Promise.withResolvers();
  let reads = 0;
  await page.route("**/api/rpc/query_usage", async (route) => {
    const requests = ++reads;
    await (requests === 1 ? first : refresh).promise;
    const item = { id: "example", at: Date.now() / 1000, model: "qwen/coder", agent: "codex", status: 200, inputTokens: 10 };
    return route.fulfill({ json: { result: {
      items: [item], nextCursor: null, summary: { ...LOADING_STATE.sessionUsage, requests },
      series: [], modelSeries: [], agents: [item.agent], models: [item.model],
    } } });
  });
  await page.setViewportSize({ width: 1052, height: 844 });
  await page.goto("https://pap.test/");
  await button("Usage").click();
  await expect(page.getByText("Loading usage…")).toBeVisible();
  await expect(history).toHaveCount(0);
  first.resolve();
  await expect(page.getByText("1 record · kept on this device")).toBeVisible();
  const position = await history.boundingBox();
  await button("Agents").click();
  await expect(history).toHaveCount(0);
  await button("Usage").click();
  await expect.poll(() => reads).toBe(2);
  await expect(page.getByRole("heading", { name: "Usage by model" })).toBeVisible();
  expect(await history.boundingBox()).toEqual(position);
  refresh.resolve();
  await expect(page.getByText("2 records · kept on this device")).toBeVisible();
  expect(await history.boundingBox()).toEqual(position);
});

test("View all usage starts unfiltered and hides the filtered page while loading", async ({ page }) => {
  await serveApp(page);
  await page.goto("https://pap.test/usage?range=30d&rows=50");
  const history = page.getByRole("heading", { name: "Usage history" });
  await expect(history).toBeVisible();
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  const refresh = Promise.withResolvers();
  await page.route("**/api/rpc/query_usage", async (route) => {
    await refresh.promise;
    await route.fallback();
  });
  await page.getByRole("button", { name: "View all usage" }).click();
  await expect(page).toHaveURL("https://pap.test/usage");
  await expect(page.getByText("Last 7 days", { exact: true })).toBeVisible();
  await expect(page.getByText("Loading usage…")).toBeVisible();
  await expect(history).toHaveCount(0);
  refresh.resolve();
  await expect(history).toBeVisible();
});

test("Usage keeps the selected metric but hides records after a history revision", async ({ page }) => {
  const state = { ...LOADING_STATE, backendConnected: true, backendInstance: "first", usageRevision: 1 };
  await serveApp(page, state);
  const change = Promise.withResolvers();
  const refreshed = Promise.withResolvers();
  await page.route("**/api/rpc/get_state", (route) => route.fulfill({ json: { result: state } }));
  await page.route("**/api/events", async (route) => {
    await change.promise;
    state.usageRevision++;
    state.sequence++;
    state.protection = { ...state.protection, title: "Updated" };
    await route.fulfill({ contentType: "text/event-stream", body: "retry: 60000\ndata: " + JSON.stringify({ event: STATE_EVENT, payload: state }) + "\n\n" });
  });
  await page.route("**/api/rpc/query_usage", async (route) => {
    const cleared = state.usageRevision > 1;
    if (cleared) await refreshed.promise;
    const items = cleared ? [] : [{ id: "one", at: 1700000000, agent: "codex", model: "old/model", status: 200 }];
    return route.fulfill({ json: { result: {
      items, nextCursor: null, summary: { ...state.sessionUsage, requests: items.length },
      series: [], modelSeries: [], agents: [], models: [],
    } } });
  });
  await page.goto("https://pap.test/usage");
  const metric = page.getByRole("radio", { name: "Cost" });
  await metric.click();
  const record = page.getByRole("button", { name: /old\/model.*View receipt/ });
  await expect(record).toBeVisible();
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  change.resolve();
  await expect(page.getByRole("region", { name: "Protection status" }).getByText("Updated")).toBeVisible();
  await page.getByRole("button", { name: "Usage", exact: true }).click();
  await expect(page.getByText("Loading usage…")).toBeVisible();
  await expect(metric).toBeChecked();
  await expect(record).toHaveCount(0);
  await expect(page.getByText("1 record · kept on this device")).toHaveCount(0);
  refreshed.resolve();
  await expect(page.getByText("0 records · kept on this device")).toBeVisible();
  await expect(metric).toHaveCount(0);
});

test("cancelling before headers shows an unconfirmed request without an HTTP status", async ({ page }) => {
  await serveApp(page);
  const item = {
    id: "cancelled", at: 1700000000, agent: "codex", method: "POST", path: "/v1/responses",
    leftDevice: true, status: 0, verified: null, responseInterruption: "clientCancelled",
    detail: "The request ended before the verifier returned a response.",
  };
  await page.route("**/api/rpc/query_usage", (route) => route.fulfill({ json: { result: {
    items: [item], nextCursor: null, summary: { ...LOADING_STATE.sessionUsage, requests: 1 },
    series: [], modelSeries: [], agents: [], models: [],
  } } }));
  await page.route("**/api/rpc/get_usage_record", (route) => route.fulfill({ json: { result: item } }));
  await page.goto("https://pap.test/usage");
  await page.getByRole("button", { name: /Cancelled.*View receipt/ }).click();
  const sheet = page.getByRole("dialog");
  await expect(sheet.getByText("Request cancelled")).toBeVisible();
  await expect(sheet.getByText(/whether the service received it could not be confirmed/)).toBeVisible();
  await expect(sheet.getByText("HTTP 0")).toHaveCount(0);
});

test("usage separates agent and model and keeps media, tokens and cost visible on narrow screens", async ({ page }) => {
  const models = [{ id: "qwen/coder", name: "Qwen Coder" }];
  await serveApp(page, { catalog: { revision: "one", fetchedAt: 1, models, removed: [] } });
  const midnight = await page.evaluate(() => new Date(2026, 11, 15).getTime() / 1000);
  const item = {
    id: "mixed", agent: "codex", model: "deepseek/mixed", path: "/v1/chat/completions", method: "POST",
    at: midnight + 60, leftDevice: true, status: 200, verified: true, imageCount: 2, inputTokens: 60, outputTokens: 30, costUsd: 0.29,
  };
  const items = [item, { ...item, id: "known", at: midnight, model: "qwen/coder" }, { ...item, id: "previous", at: midnight - 1 }];
  await page.route("**/api/rpc/query_usage", (route) => route.fulfill({ json: { result: {
    items, nextCursor: null, summary: { ...LOADING_STATE.sessionUsage, requests: items.length }, series: [], modelSeries: [], agents: [], models: [],
  } } }));
  await page.setViewportSize({ width: 1052, height: 844 });
  await page.goto("https://pap.test/usage");
  await expect(page.getByText("Dec 15, 2026", { exact: true })).toBeVisible();
  await expect(page.getByText("Dec 14, 2026", { exact: true })).toBeVisible();
  const known = page.getByRole("button", { name: /qwen\/coder.*View receipt/ });
  await expect(known.getByText("Qwen Coder")).toBeVisible();
  const row = page.getByRole("button", { name: /View receipt/ }).first();
  await expect(row).toHaveAccessibleName(/^Codex, .*deepseek\/mixed/);
  await expect(row.locator('img[src*="codex-color"]')).toBeVisible();
  await expect(row.locator('img[src*="deepseek-color"]')).toBeVisible();
  const agent = row.getByText("Codex", { exact: true });
  const model = row.getByText(item.model, { exact: true });
  const name = await agent.boundingBox();
  const id = await model.boundingBox();
  expect(id.x).toBeGreaterThan(name.x + name.width);
  expect(id.y + id.height / 2).toBeCloseTo(name.y + name.height / 2, 0);

  await page.setViewportSize({ width: 390, height: 650 });
  await expect.poll(async () => (await model.boundingBox()).y - (await agent.boundingBox()).y).toBeGreaterThan(0);
  await row.scrollIntoViewIfNeeded();
  for (const text of ["2", "images", "90", "tokens", "$0.29"]) {
    await expect(row.getByText(text, { exact: true })).toBeInViewport({ ratio: 1 });
  }
});

test("Usage applies complete dates and hides old totals when a new query fails", async ({ page }) => {
  await serveApp(page);
  const initial = "https://pap.test/usage?from=2024-03-03&to=2024-03-04";
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.setViewportSize({ width: 390, height: 600 });
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto(initial);
  await page.getByRole("heading", { name: "Usage", exact: true }).waitFor();
  await expect(page.getByText("0 records · kept on this device")).toBeVisible();
  await page.getByText(/Mar 3, 2024/).first().click();
  await expect(page.getByText("Su", { exact: true })).toBeInViewport();
  await button("2024-03-05").click();
  await expect(button("Apply")).toBeDisabled();
  await expect(page).toHaveURL(initial);
  await button("2024-03-06").click();
  await page.route("**/api/rpc/query_usage", (route) => route.abort(), { times: 1 });
  await button("Apply").click();
  await expect(page).toHaveURL("https://pap.test/usage?from=2024-03-05&to=2024-03-06");
  await expect(page.getByText("Could not load usage.")).toBeVisible();
  await expect(page.getByText("0 records · kept on this device")).toHaveCount(0);
  await button("Retry").click();
  await expect(page.getByText("0 records · kept on this device")).toBeVisible();
});

test("long agent repair messages keep actions reachable and defer navigation", async ({ page }) => {
  await serveApp(page);
  const agent = {
    id: "codex", name: "Codex", configPath: "", installed: true, connected: false, recorded: true, authorized: false,
    attention: "Local settings have changed. ".repeat(65), repairAction: "reconnect",
  };
  await page.route("**/api/rpc/list_agents", (route) => route.fulfill({ json: { result: [agent] } }));
  await page.setViewportSize({ width: 390, height: 600 });
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.goto("https://pap.test/");
  await button("Agents").click();
  await button("Codex: Reconnect required").click();
  await expect(button("Reconnect Codex")).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("ControlOrMeta+,");
  await expect(button("Cancel")).toBeInViewport({ ratio: 1 });
  await button("Cancel").click();
  await expect(page).toHaveURL("https://pap.test/settings");
});

test("agent notifications appear and expire without moving the overview", async ({ page }) => {
  await serveApp(page);
  const agent = { id: "opencode", name: "OpenCode", installed: true, recorded: false, connected: false, authorized: false, configPath: "" };
  await page.route("**/api/rpc/list_agents", (route) => route.fulfill({ json: { result: [agent] } }));
  await page.route("**/api/rpc/set_agent_connection", (route) => {
    const { connect } = route.request().postDataJSON();
    agent.recorded = agent.connected = connect;
    return route.fulfill({ json: { result: agent } });
  });
  await page.setViewportSize({ width: 1052, height: 844 });
  await page.goto("https://pap.test/");
  const toggle = page.getByRole("switch", { name: "OpenCode connection" });
  const before = await toggle.boundingBox();
  await toggle.click();
  const toast = page.getByRole("status", { name: "OpenCode connected." });
  await expect(toast).toBeInViewport({ ratio: 1 });
  expect(await toggle.boundingBox()).toEqual(before);
  await expect(toast).toBeHidden({ timeout: 6500 });
  expect(await toggle.boundingBox()).toEqual(before);
});

test("Codex changes ask before stopping its service on either page", async ({ page }) => {
  await serveApp(page);
  const agent = { id: "codex", name: "Codex", installed: true, recorded: false, connected: false, authorized: false, configPath: "" };
  let stops = 0;
  await page.route("**/api/rpc/list_agents", (route) => route.fulfill({ json: { result: [agent] } }));
  await page.route("**/api/rpc/set_agent_connection", (route) => {
    const { connect } = route.request().postDataJSON();
    agent.recorded = connect;
    agent.connected = connect;
    return route.fulfill({ json: { result: agent } });
  });
  await page.route("**/api/rpc/agent_service_running", (route) => route.fulfill({ json: { result: true } }));
  await page.route("**/api/rpc/stop_agent_service", (route) => {
    stops++;
    return route.fulfill({ json: { result: null } });
  });
  await page.goto("https://pap.test/");
  const toggle = page.getByRole("switch", { name: "Codex connection" });
  await toggle.click();
  await page.getByRole("button", { name: "Later" }).click();
  await expect(toggle).toBeChecked();
  await expect(page).toHaveURL("https://pap.test/");
  await page.getByRole("button", { name: "Agents", exact: true }).click();
  await toggle.press("Space");
  await page.getByRole("button", { name: "Stop Codex Service" }).click();
  await expect.poll(() => stops).toBe(1);
  await expect(toggle).not.toBeChecked();
});

test("profile editing uses one sheet with its own title and actions", async ({ page }) => {
  const profile = { id: "work", name: "Work", provider: "phala", remoteUrl: "https://example.test", auth: { kind: "apiKey" }, credentialSaved: true };
  await serveApp(page, { profiles: [profile], activeProfileId: profile.id });
  await page.setViewportSize({ width: 390, height: 580 });
  await page.goto("https://pap.test/settings");
  const sheet = page.getByRole("dialog");
  const button = (name) => sheet.getByRole("button", { name, exact: true });
  await page.getByRole("button", { name: "Profiles", exact: true }).click();
  await button("Edit Work").click();
  await expect(sheet).toHaveAccessibleName("Edit profile");
  await expect(sheet.getByRole("heading")).toHaveCount(1);
  await expect(button("Done")).toHaveCount(0);
  await expect(button("Save")).toBeInViewport({ ratio: 1 });
  await expect(sheet.getByRole("radio", { name: "Phala" })).toBeChecked();
  await button("Cancel").click();
  await expect(sheet).toHaveAccessibleName("Profiles");
  await button("Use Work").click();
  await expect(sheet).toHaveCount(0);
  await page.getByRole("button", { name: "Profiles", exact: true }).click();
  await button("Add Profile…").click();
  await expect(sheet).toHaveAccessibleName("New profile");
  await expect(button("Delete Profile")).toHaveCount(0);
  await page.goBack();
  await expect(sheet).toHaveCount(0);
  await expect(page).toHaveURL("https://pap.test/settings");
});

test("web sign-in can reopen a secure login page while authorization is pending", async ({ context, page }) => {
  await serveApp(page);
  const url = "https://account.example.test/login";
  let opened = 0;
  await context.route(url, (route) => {
    opened++;
    return route.fulfill({ body: "Sign in" });
  });
  let secure = true;
  await page.route("**/api/rpc/begin_account_login", (route) => route.fulfill({
    json: { result: { id: "test", url: secure ? url : "http://account.example.test/login", userCode: null } },
  }));
  await page.route("**/api/rpc/poll_account_login", (route) => route.fulfill({ json: { result: null } }));
  await page.route("**/api/rpc/cancel_account_login", (route) => route.fulfill({ json: { result: null } }));
  await page.goto("https://pap.test/settings?section=profile-setup");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("Sign In to RedPill").click();
  await expect.poll(() => opened).toBe(1);
  await button("Open Sign-In Page").click();
  await expect.poll(() => opened).toBe(2);
  await button("Cancel Sign-In").click();
  secure = false;
  await button("Sign In to RedPill").click();
  await expect(button("Copy Sign-In Link")).toBeVisible();
  await expect(button("Open Sign-In Page")).toHaveCount(0);
});

for (const personal of [false, true]) {
  test(`RedPill rechecks billing when switching to a ${personal ? "personal plan at 0%" : "team organization"}`, async ({ page }) => {
    const savedScope = { organizationId: "personal", organization: "Personal", workspaceId: 2, workspace: "Default" };
    const saved = { kind: "oauth", accountId: "user", scope: savedScope, funding: "subscription", overflowToCredits: true };
    const profile = { id: "work", name: "Work", provider: "redpill", remoteUrl: "https://rapid.api.redpill.ai", credentialSaved: true, auth: saved };
    const scope = { organizationId: personal ? "personal" : "team", organization: "Phala" };
    const auth = { kind: "oauth", accountId: "user", scope };
    const workspaces = [{ id: 7, name: "Default", isDefault: true }];
    const billing = Promise.withResolvers();
    await serveApp(page, { profiles: [profile], activeProfileId: profile.id, apiKeySaved: true });
    await page.route("**/api/rpc/get_account_details", (route) => route.fulfill({ json: { result: { auth: saved, workspaces: [{ id: 2, name: "Default" }] } } }));
    await page.route("**/api/rpc/begin_account_login", (route) => route.fulfill({ json: { result: { id: "new", url: "https://pap.test/login" } } }));
    await page.route("**/api/rpc/poll_account_login", (route) => route.fulfill({ json: { result: { auth, workspaces } } }));
    await page.route("**/api/rpc/get_account_balance", async (route) => {
      const login = route.request().postDataJSON().target.kind === "login";
      if (login) await billing.promise;
      return route.fulfill({ json: { result: { scope: login ? scope : savedScope, balanceUsd: "7", usedPercent: login && !personal ? null : 0 } } });
    });
    const saves = [];
    await page.route("**/api/rpc/save_account_login", (route) => {
      saves.push(route.request().postDataJSON());
      return route.fulfill({ json: { result: { ...LOADING_STATE, sequence: 1, backendConnected: true, profiles: [profile] } } });
    });
    await page.goto("https://pap.test/settings?section=profiles");
    const sheet = page.getByRole("dialog");
    const button = (name) => sheet.getByRole("button", { name, exact: true });
    const subscription = sheet.getByRole("radio", { name: "Subscription" });
    const overflow = sheet.getByRole("switch", { name: "Use balance beyond the plan" });
    await button("Edit Work").click();
    await button("Switch").click();
    await expect(sheet.getByText("Loading billing details…")).toBeVisible();
    await expect(button("Save")).toBeDisabled();
    await expect(subscription).toHaveCount(0);
    billing.resolve();
    await expect(sheet.getByRole("radio", { name: "RedPill" })).toBeChecked();
    await expect(sheet.getByText("Organization", { exact: true })).toBeVisible();
    await expect(sheet.getByRole("combobox", { name: "Workspace" })).toHaveText("Default");
    await expect(button("Save")).toBeEnabled();
    if (personal) {
      await expect(subscription).toBeChecked();
      await expect(overflow).toBeChecked();
      await sheet.getByRole("radio", { name: "Balance" }).click();
      await expect(overflow).toHaveCount(0);
      await subscription.click();
    } else {
      await expect(subscription).toHaveCount(0);
      await expect(overflow).toHaveCount(0);
      await expect(sheet.getByText("$7.00")).toBeVisible();
    }
    expect(saves).toHaveLength(0);
    await button("Save").click();
    await expect.poll(() => saves.length).toBe(1);
    expect(saves[0]).toMatchObject({ workspaceId: 7, funding: personal ? "subscription" : "credits" });
    expect(saves[0].overflowToCredits).toBe(personal ? true : undefined);
  });
}

test("RedPill can retry missing billing details and explicitly save with Balance", async ({ page }) => {
  await serveApp(page);
  const scope = { organizationId: "team", organization: "Phala" };
  const auth = { kind: "oauth", accountId: "user", scope };
  const workspaces = [{ id: 7, name: "Default", isDefault: true }];
  await page.route("**/api/rpc/begin_account_login", (route) => route.fulfill({ json: { result: { id: "login", url: "https://pap.test/login" } } }));
  await page.route("**/api/rpc/poll_account_login", (route) => route.fulfill({ json: { result: { auth, workspaces } } }));
  const retry = Promise.withResolvers();
  await page.route("**/api/rpc/get_account_balance", async (route) => {
    await retry.promise;
    return route.fulfill({ json: { result: { scope, usedPercent: null, balanceUsd: null } } });
  });
  await page.route("**/api/rpc/get_account_balance", (route) => route.abort(), { times: 1 });
  await page.route("**/api/rpc/save_account_login", (route) => route.fulfill({ json: { result: { ...LOADING_STATE, sequence: 1, backendConnected: true } } }));
  await page.goto("https://pap.test/settings?section=profile-setup");
  const dialog = page.getByRole("dialog");
  const button = (name) => dialog.getByRole("button", { name, exact: true });
  await button("Sign In to RedPill").click();
  await expect(dialog.getByText("Could not load balance")).toBeVisible();
  await button("Retry").click();
  await expect(dialog.getByRole("button", { name: /^Save/ })).toBeDisabled();
  retry.resolve();
  await expect(dialog.getByText("Balance unavailable")).toBeVisible();
  await expect(dialog.getByRole("radio", { name: "Subscription" })).toHaveCount(0);
  const saving = page.waitForRequest("**/api/rpc/save_account_login");
  await button("Save with Balance").click();
  const payload = (await saving).postDataJSON();
  expect(payload).toMatchObject({ workspaceId: 7, funding: "credits" });
  expect(payload.overflowToCredits).toBeUndefined();
});

test("RedPill accounts show the reset time and can manage the saved organization without a billing URL", async ({ page }) => {
  const auth = { kind: "oauth", accountId: "work", scope: { organization: "Team", organizationSlug: "team" }, funding: "credits" };
  const profile = { id: "work", name: "Work", provider: "redpill", remoteUrl: "https://example.test", credentialSaved: true, auth };
  await serveApp(page, { profiles: [profile], activeProfileId: profile.id });
  const balance = { scope: {}, canTopUp: true, balanceUsd: "7", usedPercent: 41, resetsAt: "2026-12-23T12:00:00Z" };
  await page.route("**/api/rpc/get_account_balance", (route) => route.fulfill({ json: { result: balance } }));
  await page.route("**/api/rpc/get_organization_url", (route) => route.fulfill({ json: { result: "https://pap.test/" } }));
  await page.goto("https://pap.test/settings?section=profiles");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("Edit Work").click();
  await expect(page.getByRole("dialog")).toContainText(/41% used.*Resets/s);
  await expect(button("Billing")).toHaveCount(0);
  const request = page.waitForRequest("**/api/rpc/get_organization_url");
  await button("Manage").click();
  expect((await request).postDataJSON()).toEqual({ organizationSlug: "team" });
});

for (const { name, saved = {}, reported, overview, billing, details = [], hidden = [] } of [
  {
    name: "a plan key over stale saved billing",
    saved: { funding: "credits" },
    reported: { funding: "subscription", overflowToCredits: true, planName: "Pro", usedPercent: 42, resetsAt: "2027-01-04T12:00:00Z" },
    overview: /Pro · Weekly usage · 42% used.*Resets/s, billing: "Subscription · Balance use on", details: [/Pro · Weekly usage · 42% used.*Resets/s], hidden: ["$12.50"],
  },
  {
    name: "an inactive plan",
    reported: { funding: "subscription", overflowToCredits: false, planName: "Pro", subscriptionInactive: true },
    overview: "Subscription inactive", billing: "Subscription · Balance use off", details: ["Subscription inactive"], hidden: ["$12.50"],
  },
  {
    name: "a plan and its reset time without a usage figure",
    reported: { funding: "subscription", planName: "Pro", resetsAt: "2027-01-04T12:00:00Z" },
    overview: /Pro.*Resets/s, billing: "Subscription", details: [/Pro.*Resets/s], hidden: ["Weekly usage", "$12.50"],
  },
  { name: "a Balance key", reported: { funding: "credits" }, overview: "$12.50", billing: "Balance", details: ["$12.50"] },
  { name: "the saved billing when Cloud reports none", saved: { funding: "subscription" }, reported: {}, billing: "Subscription", hidden: ["$12.50", "Balance use"] },
  { name: "no billing method when it is unknown", reported: {}, overview: "$12.50", details: ["$12.50"], hidden: ["Billing method", "Chosen in Phala Cloud"] },
]) {
  test(`Phala shows ${name}`, async ({ page }) => {
    const scope = { workspace: "Research", workspaceSlug: "research" };
    const profile = { id: "work", name: "Work", provider: "phala", remoteUrl: "https://example.test", credentialSaved: true, auth: { kind: "oauth", accountId: "alice", scope, ...saved } };
    const protection = { ...LOADING_STATE.protection, phase: "protected", title: "Protected", action: { operation: "stop", label: "Stop Protection", enabled: true } };
    await serveApp(page, { profiles: [profile], activeProfileId: profile.id, protection });
    await page.route("**/api/rpc/get_account_balance", (route) => route.fulfill({ json: { result: { scope, canTopUp: true, balanceUsd: "12.5", ...reported } } }));
    await page.goto("https://pap.test/");
    const status = page.getByRole("region", { name: "Protection status" });
    if (overview) await expect(status).toContainText(overview);
    await page.goto("https://pap.test/settings?section=profiles");
    const sheet = page.getByRole("dialog");
    await sheet.getByRole("button", { name: "Edit Work", exact: true }).click();
    await expect(sheet.getByText("Loading billing details…")).toHaveCount(0);
    if (billing) {
      await expect(sheet.getByText(billing, { exact: true }).first()).toBeVisible();
      await expect(sheet).toContainText("Chosen in Phala Cloud. Sign in again to change it.");
    }
    for (const text of details) await expect(sheet).toContainText(text);
    for (const text of hidden) await expect(sheet).not.toContainText(text);
    await expect(sheet.getByRole("radio", { name: "Subscription" })).toHaveCount(0);
  });
}

for (const refresh of ["fails", "omits the billing"]) {
  test(`Phala keeps the confirmed billing when a refresh ${refresh}, until the credential is replaced`, async ({ page }) => {
    const scope = { workspace: "Research" };
    const auth = { kind: "oauth", accountId: "alice", scope };
    const profile = { id: "work", name: "Work", provider: "phala", remoteUrl: "https://example.test", credentialSaved: true, auth: { ...auth, funding: "credits" } };
    await serveApp(page, { profiles: [profile], activeProfileId: profile.id });
    const balance = { scope, canTopUp: true, balanceUsd: "12.5" };
    let reads = 0;
    await page.route("**/api/rpc/get_account_balance", (route) => {
      // Cloud corrects the saved Balance once; nothing after that confirms any billing.
      if (++reads === 1) return route.fulfill({ json: { result: { ...balance, funding: "subscription", overflowToCredits: true } } });
      return refresh === "fails" ? route.abort() : route.fulfill({ json: { result: balance } });
    });
    await page.route("**/api/rpc/begin_account_login", (route) => route.fulfill({ json: { result: { id: "new", url: "https://pap.test/login" } } }));
    await page.route("**/api/rpc/poll_account_login", (route) => route.fulfill({ json: { result: { auth: { ...auth, funding: "credits" }, workspaces: [] } } }));
    await page.route("**/api/rpc/save_account_login", (route) => route.abort());
    await page.clock.install();
    await page.goto("https://pap.test/settings?section=profiles");
    const sheet = page.getByRole("dialog");
    await sheet.getByRole("button", { name: "Edit Work", exact: true }).click();
    const confirmed = sheet.getByText("Subscription · Balance use on", { exact: true });
    await expect(confirmed).toBeVisible();
    await page.clock.fastForward(61_000);
    await expect.poll(() => reads).toBeGreaterThan(1);
    if (refresh === "fails") await expect(sheet.getByText("Could not load balance")).toBeVisible();
    await expect(confirmed).toBeVisible();
    await expect(sheet.getByText("Chosen in Phala Cloud.")).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Billing", exact: true })).toHaveCount(0);

    await sheet.getByRole("button", { name: "Switch", exact: true }).click();
    await page.clock.fastForward(2_000);
    await expect(sheet.getByText("Balance", { exact: true }).first()).toBeVisible();
    await expect(confirmed).toHaveCount(0);
    // Without a workspace slug there is no billing page to open.
    if (refresh !== "fails") await expect(sheet.getByText("$12.50")).toBeVisible();
    await expect(sheet.getByRole("button", { name: "Billing", exact: true })).toHaveCount(0);
  });
}

for (const reported of [false, true]) {
  test(`the editor drops billing read for a key replaced elsewhere${reported ? "" : ", also when the new one reports none"}`, async ({ page }) => {
    const auth = (workspace, funding, overflowToCredits) => ({ kind: "oauth", accountId: "alice", scope: { workspace }, funding, overflowToCredits });
    const profile = { id: "work", name: "Work", provider: "phala", remoteUrl: "https://example.test", credentialSaved: true };
    const before = { ...profile, credentialRef: "old", auth: auth("Old team", "credits") };
    const after = { ...profile, credentialRef: "new", auth: auth("New team", "subscription", false) };
    await serveApp(page, { profiles: [before], activeProfileId: "work" });
    const replaced = Promise.withResolvers();
    await page.route("**/api/events", async (route) => {
      await replaced.promise;
      const payload = { ...LOADING_STATE, sequence: 1, backendConnected: true, profiles: [after], activeProfileId: "work" };
      return route.fulfill({ contentType: "text/event-stream", body: "retry: 60000\ndata: " + JSON.stringify({ event: STATE_EVENT, payload }) + "\n\n" });
    });
    const balance = (workspace, billing) => ({ json: { result: { scope: { workspace }, canTopUp: true, balanceUsd: "12.5", ...billing } } });
    const old = { funding: "subscription", overflowToCredits: true, planName: "Old plan", usedPercent: 90 };
    const late = Promise.withResolvers(), fresh = Promise.withResolvers();
    let reads = 0;
    await page.route("**/api/rpc/get_account_balance", async (route) => {
      const read = ++reads;
      if (read === 1) return route.fulfill(balance("Old team", old));
      if (read === 2) {
        await late.promise;
        return route.fulfill(balance("Old team", old)).catch(() => undefined);
      }
      await fresh.promise;
      return route.fulfill(balance("New team", reported ? { funding: "credits" } : {}));
    });
    await page.clock.install();
    await page.goto("https://pap.test/settings?section=profiles");
    const sheet = page.getByRole("dialog");
    await sheet.getByRole("button", { name: "Edit Work", exact: true }).click();
    await expect(sheet.getByText("Subscription · Balance use on", { exact: true })).toBeVisible();
    await page.clock.fastForward(61_000);
    await expect.poll(() => reads).toBe(2);
    replaced.resolve();
    await expect(sheet.getByText("New team", { exact: true })).toBeVisible();
    await expect.poll(() => reads).toBe(3);
    late.resolve();
    await expect(sheet.getByText("Loading billing details…")).toBeVisible();
    await expect(sheet).not.toContainText(/Old|Balance use on/);
    fresh.resolve();
    await expect(sheet.getByText(reported ? "Balance" : "Subscription · Balance use off", { exact: true }).first()).toBeVisible();
    await expect(sheet.getByText("New team", { exact: true })).toBeVisible();
    await expect(sheet).not.toContainText(/Old|Balance use on/);
  });
}

test("a slow Phala sign-in says Phala Cloud may still be finishing and can be cancelled", async ({ page }) => {
  await serveApp(page);
  await page.route("**/api/rpc/begin_account_login", (route) => route.fulfill({ json: { result: { id: "login", url: "https://pap.test/login", userCode: "WDJB-MJHT" } } }));
  await page.route("**/api/rpc/poll_account_login", (route) => route.fulfill({ json: { result: null } }));
  let cancelled = 0;
  await page.route("**/api/rpc/cancel_account_login", (route) => { cancelled++; return route.fulfill({ json: { result: null } }); });
  await page.clock.install();
  await page.goto("https://pap.test/settings?section=profile-setup");
  const sheet = page.getByRole("dialog");
  const hint = sheet.getByText("Already approved? Phala Cloud can take a few minutes to finish.");
  await sheet.getByRole("button", { name: "Sign In to RedPill", exact: true }).click();
  await expect(sheet.getByText("Continue in your browser")).toBeVisible();
  await page.clock.runFor(31_000);
  await expect(hint).toHaveCount(0);
  await sheet.getByRole("button", { name: "Cancel Sign-In", exact: true }).click();
  await sheet.getByRole("radio", { name: "Phala" }).click();
  await sheet.getByRole("button", { name: "Sign In to Phala", exact: true }).click();
  await expect(sheet.getByText("Continue in your browser")).toBeVisible();
  await page.clock.runFor(20_000);
  await expect(hint).toHaveCount(0);
  await page.clock.runFor(11_000);
  await expect(hint).toBeVisible();
  await sheet.getByRole("button", { name: "Cancel Sign-In", exact: true }).click();
  await expect(hint).toHaveCount(0);
  await expect.poll(() => cancelled).toBe(2);
});

test("RedPill without a usage figure stays as it was: nothing on Overview and no reset time in the editor", async ({ page }) => {
  const scope = { organization: "Team", organizationSlug: "team" };
  const profile = { id: "work", name: "Work", provider: "redpill", remoteUrl: "https://example.test", credentialSaved: true, auth: { kind: "oauth", accountId: "work", scope, funding: "subscription" } };
  const protection = { ...LOADING_STATE.protection, phase: "protected", title: "Protected", action: { operation: "stop", label: "Stop Protection", enabled: true } };
  await serveApp(page, { profiles: [profile], activeProfileId: profile.id, protection });
  const read = page.waitForResponse("**/api/rpc/get_account_balance");
  await page.route("**/api/rpc/get_account_details", (route) => route.fulfill({ json: { result: { auth: profile.auth, workspaces: [] } } }));
  await page.route("**/api/rpc/get_account_balance", (route) => route.fulfill({ json: { result: { scope, canTopUp: true, balanceUsd: "7", planName: "Pro", resetsAt: "2027-01-04T12:00:00Z" } } }));
  await page.goto("https://pap.test/");
  await (await read).finished();
  const status = page.getByRole("region", { name: "Protection status" });
  await expect(status.getByRole("button", { name: "Profiles: Work" })).toBeVisible();
  await page.waitForTimeout(300);
  await expect(status).not.toContainText(/Pro\b(?!f)|Resets|\$7/);
  await page.goto("https://pap.test/settings?section=profiles");
  const sheet = page.getByRole("dialog");
  await sheet.getByRole("button", { name: "Edit Work", exact: true }).click();
  await expect(sheet.getByText("Pro", { exact: true })).toBeVisible();
  await expect(sheet).not.toContainText("Resets");
});

test("a delayed profile switch cannot close the next sheet", async ({ page }) => {
  const profiles = ["Work", "Home"].map((name) => ({
    id: name, name, provider: "phala", remoteUrl: "https://example.test", auth: { kind: "apiKey" }, credentialSaved: true,
  }));
  await serveApp(page, { profiles, activeProfileId: "Work" });
  const activation = Promise.withResolvers();
  await page.route("**/api/rpc/activate_profile", async (route) => {
    await activation.promise;
    await route.fulfill({ json: { result: { ...LOADING_STATE, backendConnected: true, sequence: 1, profiles, activeProfileId: "Home" } } });
  });
  await page.goto("https://pap.test/settings?section=profiles");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await button("Use Home").click();
  await button("Close").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await button("Local API").click();
  await expect(page.getByRole("dialog")).toHaveAccessibleName("Local API settings");
  activation.resolve();
  await expect(page.getByText("Using Home", { exact: true })).toBeAttached();
  await expect(page.getByRole("dialog")).toHaveAccessibleName("Local API settings");
});

test("profile imports reject unexpected fields before offering to send them to the service", async ({ page }) => {
  await serveApp(page);
  await page.goto("https://pap.test/settings?section=profiles");
  const chooser = page.waitForEvent("filechooser");
  await page.getByRole("button", { name: "Import…" }).click();
  const profile = { name: "Example", provider: "custom", remoteUrl: "https://example.test", apiKey: "unexpected" };
  await (await chooser).setFiles({
    name: "profiles.json", mimeType: "application/json",
    buffer: Buffer.from(JSON.stringify({ version: 1, profiles: [profile] })),
  });
  await expect(page.getByText("The profile configuration file is invalid")).toBeVisible();
});

test("first profile starts with the saved endpoint before the event stream catches up", async ({ page }) => {
  await serveApp(page);
  const config = { remoteUrl: "https://provider.example.test" };
  let saved;
  let started;
  await page.route("**/api/rpc/save_configuration", (route) => {
    const { profile } = route.request().postDataJSON();
    saved = {
      ...LOADING_STATE, backendConnected: true, sequence: 1, config, activeProfileId: profile.id,
      profiles: [{ ...profile, remoteUrl: config.remoteUrl, auth: { kind: "apiKey" }, credentialSaved: true }],
    };
    return route.fulfill({ json: { result: saved } });
  });
  await page.route("**/api/rpc/start", (route) => {
    started = route.request().postDataJSON().config;
    return route.fulfill({ json: { result: { ...saved, sequence: 2 } } });
  });
  await page.goto("https://pap.test/");
  const addProfile = page.getByRole("button", { name: "Add Profile…", exact: true });
  await addProfile.click();
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await addProfile.click();
  await page.getByRole("radio", { name: "API key", exact: true }).click();
  await expect(page.getByRole("button", { name: "Save", exact: true })).toBeDisabled();
  await page.getByPlaceholder("Paste your RedPill API key").fill("test-credential");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect.poll(() => started).toEqual(config);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Profiles: RedPill" })).toBeVisible();
});

test("copy writes the token to the focused browser clipboard while keeping it masked", async ({ browserName, context, page }) => {
  test.skip(browserName !== "chromium", "Only Chromium grants clipboard-read in Playwright");
  await context.grantPermissions(["clipboard-read", "clipboard-write"], { origin: "https://pap.test" });
  await serveApp(page, { clientKeyAvailable: true });
  const token = "test-only-clipboard-value";
  await page.route("**/api/rpc/get_client_key", (route) => route.fulfill({ json: { result: token } }));
  await page.goto("https://pap.test/");
  await page.getByRole("button", { name: "Copy API token" }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(token);
  await expect(page.getByText(token, { exact: true })).toHaveCount(0);
  await page.getByRole("button", { name: "Local API settings" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Copy", exact: true }).last().click();
  await page.getByRole("button", { name: "Dismiss" }).click();
  await expect(dialog).toBeVisible();
  await expect(page.getByRole("status", { name: "Local API token copied" })).toHaveCount(0);
});

test("a replaced backend cannot leave the previous token visible or copyable", async ({ page }) => {
  const state = { ...LOADING_STATE, backendConnected: true, backendInstance: "first", clientKeyAvailable: true };
  await serveApp(page, state);
  const change = Promise.withResolvers();
  const nextRead = Promise.withResolvers();
  let reads = 0;
  await page.route("**/api/rpc/get_state", (route) => route.fulfill({ json: { result: state } }));
  await page.route("**/api/events", async (route) => {
    await change.promise;
    state.backendInstance = "second";
    await route.fulfill({ contentType: "text/event-stream", body: "retry: 60000\ndata: " + JSON.stringify({ event: STATE_EVENT, payload: state }) + "\n\n" });
  });
  await page.route("**/api/rpc/get_client_key", async (route) => {
    const result = ++reads === 1 ? "first-test-value" : await nextRead.promise;
    await route.fulfill({ json: { result } });
  });
  await page.goto("https://pap.test/");
  const reveal = page.getByRole("button", { name: "Show Local API token" });
  await reveal.click();
  await expect(page.getByText("first-test-value", { exact: true })).toBeVisible();
  change.resolve();
  await expect(page.getByRole("button", { name: "API token unavailable" })).toBeDisabled();
  nextRead.resolve("second-test-value");
  await expect(reveal).toBeEnabled();
  await expect(page.getByText("second-test-value", { exact: true })).toHaveCount(0);
  await reveal.click();
  await expect(page.getByText("second-test-value", { exact: true })).toBeVisible();
});

test("long update errors and network choices fit a narrow Settings page", async ({ page }) => {
  await serveApp(page);
  await page.route("**/api/rpc/get_update_notice", (route) => route.abort());
  const address = "192.0.2.1";
  await page.route("**/api/rpc/list_listen_addresses", (route) => route.fulfill({
    json: { result: [{ address, name: "Example network" }] },
  }));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("https://pap.test/settings");
  const status = page.getByRole("status", { name: /operation could not complete/ });
  await status.scrollIntoViewIfNeeded();
  await expect(status).toBeInViewport({ ratio: 1 });
  await page.getByRole("button", { name: "Local API", exact: true }).click();
  await page.getByRole("combobox", { name: "Choose listen address" }).click();
  const option = page.getByRole("option", { name: /Example network/ });
  await expect(option).toBeInViewport({ ratio: 1 });
  const loopback = page.getByRole("option", { name: "127.0.0.1" });
  expect((await option.boundingBox()).height).toBe((await loopback.boundingBox()).height);
  await option.click();
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByRole("alertdialog")).toContainText(address);
});

test("the web UI installs only an update its service offers to install", async ({ page }) => {
  let state = { ...LOADING_STATE, backendConnected: true, backendInstance: "first" };
  let version = app.version;
  const notice = { installation: "homebrew", channel: "stable", currentVersion: app.version, version: "99.0.0", commands: ["brew upgrade pap"], canInstall: false };
  await serveApp(page);
  await page.route("**/api/bootstrap", (route) => route.fulfill({ json: { version } }));
  await page.route("**/api/rpc/get_state", (route) => route.fulfill({ json: { result: state } }));
  await page.route("**/api/rpc/get_update_notice", (route) => route.fulfill({ json: { result: notice } }));
  const requests = [];
  let answer;
  await page.route("**/api/rpc/install_update", async (route) => {
    requests.push(route.request().postDataJSON());
    await answer(route);
  });
  const install = page.getByRole("button", { name: "Install Update", exact: true }).last();
  const confirm = page.getByRole("alertdialog").getByRole("button", { name: "Install Update", exact: true });
  const progress = page.getByText("Restarting to update…", { exact: true });
  // A double click sends one request; `requests` counts them below.
  const start = async () => {
    await install.click();
    await confirm.dblclick();
  };

  await page.goto("https://pap.test/settings");
  await expect(page.getByText("brew upgrade pap", { exact: true })).toBeVisible();
  await expect(install).toHaveCount(0);

  // Refused or failed before the service stopped.
  Object.assign(notice, { installation: "installScript", commands: ["private-ai-proxy update"], canInstall: true });
  const failed = Promise.withResolvers();
  answer = async (route) => {
    await failed.promise;
    await route.fulfill({ status: 500, json: { error: { code: "operation_failed", message: "Could not download SHA256SUMS." } } });
  };
  await page.reload();
  await expect(page.getByText("private-ai-proxy update", { exact: true })).toBeVisible();
  await start();
  await expect(progress).toBeVisible();
  await expect(install).toHaveCount(0);
  failed.resolve();
  await expect(page.getByRole("alert")).toContainText("Could not download SHA256SUMS.");
  await expect(progress).toHaveCount(0);

  // The previous version came back.
  answer = async (route) => {
    state = { ...state, backendInstance: "second" };
    await route.abort();
  };
  await start();
  await expect(page.getByRole("alert")).toContainText("The update was not installed");
  await expect(progress).toHaveCount(0);

  // The new version came back.
  answer = async (route) => {
    version = "99.0.0";
    await route.abort();
  };
  const reloaded = page.waitForEvent("load");
  await start();
  await reloaded;
  await expect(page).toHaveURL("https://pap.test/settings");
  expect(requests).toEqual([{}, {}, {}]);
});

const unanswered = () => new Promise(() => undefined);
for (const { name, install, bootstrap, outcome } of [
  { name: "an unanswered update stops waiting", install: unanswered,
    outcome: (page) => page.getByRole("alert").filter({ hasText: "The update did not finish." }) },
  { name: "an update stops waiting for a service that stalls after a proxy error", install: (route) => route.fulfill({ status: 502, body: "Bad Gateway" }), bootstrap: unanswered,
    outcome: (page) => page.getByRole("alert").filter({ hasText: "The update did not finish." }) },
  { name: "an update that ends the session returns to sign-in", install: (route) => route.abort(),
    bootstrap: (route) => route.fulfill({ status: 401, json: { error: { code: "unauthorized", message: "Sign in." } } }),
    outcome: (page) => page.getByRole("textbox", { name: "Password" }) },
]) test(name, async ({ page }) => {
  // Only the ten-minute limit of the whole update is shortened.
  await page.addInitScript(() => {
    const timeout = AbortSignal.timeout.bind(AbortSignal);
    AbortSignal.timeout = (delay) => timeout(delay === 10 * 60_000 ? 4_000 : delay);
  });
  await serveApp(page);
  await page.route("**/api/rpc/get_update_notice", (route) => route.fulfill({ json: { result: { installation: "installScript", channel: "stable", currentVersion: app.version, version: "99.0.0", commands: ["private-ai-proxy update"], canInstall: true } } }));
  await page.route("**/api/rpc/install_update", async (route) => {
    if (bootstrap) await page.route("**/api/bootstrap", bootstrap);
    await install(route);
  });
  await page.goto("https://pap.test/settings");
  await page.getByRole("button", { name: "Install Update", exact: true }).last().click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Install Update", exact: true }).click();
  await expect(outcome(page)).toBeVisible({ timeout: 15_000 });
  await expect(page.getByText("Restarting to update…", { exact: true })).toHaveCount(0);
});

test("listener edits keep one action row and revert validation errors", async ({ page }) => {
  await serveApp(page);
  await page.setViewportSize({ width: 390, height: 580 });
  await page.goto("https://pap.test/settings?section=local-api");
  const sheet = page.getByRole("dialog");
  const button = (name) => sheet.getByRole("button", { name, exact: true });
  const port = sheet.getByRole("textbox", { name: "Port" });
  await expect(button("Done")).toBeVisible();
  await port.fill("1");
  await expect(button("Done")).toHaveCount(0);
  await expect(button("Save")).toBeInViewport({ ratio: 1 });
  await button("Save").click();
  await expect(sheet.getByRole("alert")).toContainText("Enter a port");
  await button("Revert").click();
  await expect(sheet.getByRole("alert")).toHaveCount(0);
  await expect(port).toHaveValue(String(LOADING_STATE.localApi.port));
  await button("Done").click();
  await expect(sheet).toHaveCount(0);
});

test("token rotation invalidates the underlying Overview even without a state event", async ({ page }) => {
  await serveApp(page, { clientKeyAvailable: true });
  let token = "before-rotation";
  await page.route("**/api/rpc/get_client_key", (route) => route.fulfill({ json: { result: token } }));
  await page.route("**/api/rpc/rotate_client_key", (route) => {
    token = "after-rotation";
    return route.fulfill({ json: { result: token } });
  });
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.goto("https://pap.test/");
  await button("Show Local API token").click();
  await expect(page.getByText("before-rotation", { exact: true })).toBeVisible();
  await button("Local API settings").click();
  await button("Rotate").click();
  await button("Rotate Token").click();
  await expect(page.getByRole("dialog").getByText("after-rotation", { exact: true })).toBeVisible();
  await button("Done").click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByText("before-rotation", { exact: true })).toHaveCount(0);
  await expect(page.getByText("after-rotation", { exact: true })).toHaveCount(0);
  await button("Show Local API token").click();
  await expect(page.getByText("after-rotation", { exact: true })).toBeVisible();
});

test("the saved appearance survives a page change while the event stream is offline", async ({ page }) => {
  await serveApp(page);
  await page.route("**/api/rpc/set_appearance", (route) => route.fulfill({ json: { result: null } }));
  await page.goto("https://pap.test/settings");
  const dark = page.getByRole("radio", { name: "Dark", exact: true });
  await dark.click();
  await expect(dark).toBeChecked();
  await page.getByRole("button", { name: "Overview", exact: true }).click();
  await page.getByRole("button", { name: "Settings", exact: true }).click();
  await expect(dark).toBeChecked();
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

test("a narrow window keeps the profile, protection and agent actions separate", async ({ page }) => {
  const name = "Production workspace with a very long profile name";
  await serveApp(page, {
    profiles: [{ id: "work", name, provider: "phala", remoteUrl: "https://example.test", auth: { kind: "apiKey" } }],
    activeProfileId: "work",
    protection: { phase: "stopped", title: "Not protected", tone: "neutral", action: { operation: "setUpProfile", enabled: true, label: "Edit Profile…" } },
  });
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.setViewportSize({ width: 320, height: 568 });
  await page.goto("https://pap.test/");
  const profile = button("Profiles: " + name);
  await expect(profile).toBeInViewport({ ratio: 1 });
  await expect(profile.getByText(/^Production/)).toBeInViewport({ ratio: 1 });
  await button("Privacy verification").click();
  await button("Done").click();
  await button("Agents").click();
  await expect(button("Edit Profile…")).toBeInViewport({ ratio: 1 });
  const website = await button("DeepSeek Harness website").boundingBox();
  const agent = await page.getByText("DeepSeek Harness", { exact: true }).boundingBox();
  expect(agent.x + agent.width).toBeLessThanOrEqual(website.x);
  await button("Settings").click();
  await expect(button("Edit Profile…")).toBeInViewport({ ratio: 1 });
  await button("Edit Profile…").click();
  await expect(page.getByRole("textbox", { name: "Profile name" })).toHaveValue(name);
});

test("reset warns about web access and excludes agent changes across navigation", async ({ page }) => {
  await serveApp(page, { webUi: { ...LOADING_STATE.webUi, enabled: true } });
  const agent = { id: "codex", name: "Codex", installed: true, recorded: false, connected: false, authorized: false, configPath: "" };
  const change = Promise.withResolvers();
  const reset = Promise.withResolvers();
  let resets = 0;
  await page.route("**/api/rpc/list_agents", (route) => route.fulfill({ json: { result: [agent] } }));
  await page.route("**/api/rpc/set_agent_connection", async (route) => {
    await change.promise;
    await route.fulfill({ json: { result: { ...agent, recorded: true } } });
  });
  await page.route("**/api/rpc/agent_service_running", (route) => route.fulfill({ json: { result: false } }));
  await page.route("**/api/rpc/reset_settings", async (route) => {
    resets++;
    await reset.promise;
    await route.fulfill({ status: 409, json: { error: { message: "Reset failed" } } });
  });
  const button = (name) => page.getByRole("button", { name, exact: true });
  const toggle = page.getByRole("switch", { name: "Codex connection" });
  await page.goto("https://pap.test/");
  await toggle.click();
  await button("Settings").click();
  await button("Advanced").click();
  await expect(button("Reset settings")).toBeDisabled();
  change.resolve();
  await button("Reset settings").click();
  await expect(page.getByText(/web UI turns off and its password is removed/)).toBeVisible();
  await button("Cancel").click();
  expect(resets).toBe(0);
  await button("Reset settings").click();
  await button("Reset Settings").click();
  await expect(button("Resetting settings…")).toBeDisabled();
  await expect(button("Export diagnostics")).toBeDisabled();
  await button("Agents").click();
  await expect(toggle).toBeDisabled();
  reset.resolve();
  await expect(page.getByText("Reset failed")).toBeVisible();
  await expect(toggle).toBeEnabled();
  expect(resets).toBe(1);
});

test("the Web UI shows an unambiguous IPv6 listener and confirms a network change before saving", async ({ page }) => {
  const webUi = { ...LOADING_STATE.webUi, enabled: true, listenAddress: "::1", url: "http://[::1]:4182" };
  await serveApp(page, { webUi });
  const saved = [];
  await page.route("**/api/rpc/list_listen_addresses", (route) => route.fulfill({ json: { result: [] } }));
  await page.route("**/api/rpc/save_web_ui", (route) => {
    const { config } = route.request().postDataJSON();
    saved.push(config);
    return route.fulfill({ json: { result: { ...LOADING_STATE, backendConnected: true, sequence: 2, webUi: config } } });
  });
  await page.setViewportSize({ width: 390, height: 650 });
  await page.goto("https://pap.test/settings");
  const button = (name) => page.getByRole("button", { name, exact: true });
  await expect(button("Web UI")).toContainText("[::1]:4182");
  await button("Web UI").click();
  await page.getByRole("textbox", { name: "Listen address" }).fill("2001:db8::2");
  await button("Save").click();
  await expect(page.getByText("Listen on [2001:db8::2]:4182?", { exact: false })).toBeVisible();
  await button("Cancel").click();
  expect(saved).toHaveLength(0);
  await button("Save").click();
  await button("Allow and Save").click();
  await expect(button("Done")).toBeVisible();
  expect(saved).toEqual([{ enabled: true, listenAddress: "2001:db8::2", allowNetworkAccess: true, port: 4182 }]);
});
