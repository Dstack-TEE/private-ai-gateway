import { expect, open, test } from "nsh/test";

const gateway = {
  protection: { title: "Protected" }, activeProfileId: "work",
  profiles: [{ id: "work", name: "Work", provider: "custom", remoteUrl: "https://user:private@gw.example/v1?key=private", credentialSaved: true }],
  proxyUrl: "http://127.0.0.1:4180",
  sessionUsage: { requests: 12, inputTokens: 34000, outputTokens: 5600, costUsd: 0.42, protected: 11, blockedLocally: 1, failedProof: 0 },
  catalog: { models: [
    { id: "phala/glm-5", name: "GLM 5", kind: "chat", contextLength: 128000, isTee: true },
    { id: "phala/qwen-embed", name: "Qwen Embedding", kind: "embeddings" },
    { id: "openai/gpt-oss-120b", name: "GPT OSS", kind: "chat" },
  ] },
};

async function launch(answer: (args: string[]) => unknown = () => ({ gateway })) {
  const calls: string[][] = [];
  const app = await open("./App.tsx", {
    width: 640, height: 384, platform: "linux",
    modules: { process: { run: (_exe: string, args: string[]) => {
      calls.push(args);
      return { code: 0, stdout: JSON.stringify(answer(args)), stderr: "" };
    } } },
  });
  async function keys(...names: string[]) {
    for (const name of names) await app.keyboard.press(name);
  }
  return { app, keys, calls };
}

test("home omits URL secrets and model search matches all terms", async () => {
  const { app, keys } = await launch();
  await app.waitFor("Protected");
  const home = app.texts().join(" ");
  expect(home).toContain("Work · custom · gw.example · credential saved");
  expect(home).not.toContain("private");
  expect(home).toContain("12 requests · 34k in · 5,600 out · $0.42");
  expect(home).toContain("1 blocked");
  await keys("/");
  await app.type("Search models", "phala chat");
  expect(app.texts().join(" ")).toContain("1 of 3 models");
  expect(app.texts().join(" ")).toContain("phala/glm-5");
  expect(app.texts().join(" ")).not.toContain("openai/gpt-oss");
});

test("offline start requires confirmation and refreshes the service", async () => {
  let running = false;
  const { app, keys, calls } = await launch(args => {
    if (args.includes("start")) running = true;
    return running ? { gateway } : { status: "not_running" };
  });
  await app.waitFor("Background service is not running");
  await keys("enter", "escape");
  expect(running).toBe(false);
  await keys("enter", "y");
  await app.waitFor("↑↓ scroll · Enter / Esc back");
  expect(calls.at(-1)).toEqual(["--non-interactive", "--yes", "service", "start"]);
  await keys("escape");
  await app.waitFor("Protected");
});

test("agent confirmation applies the exact preview and hides sensitive changes", async () => {
  const agent = { id: "codex", name: "Codex", installed: true, configPath: "/test/config" };
  const { app, keys, calls } = await launch(args => {
    if (args.includes("list")) return [agent];
    if (args.includes("--dry-run")) return { agent, revision: "rev1", connect: true, note: "Preview",
      changes: [{ key: "key", sensitive: true, after: "private" }] };
    return { gateway };
  });
  await keys("2");
  await app.waitFor("Not connected");
  await keys("enter", "enter");
  await app.type("Default model ID · see Models", "phala/glm-5");
  await keys("enter");
  await app.waitFor("y confirm · n / Esc cancel · ↑↓ scroll");
  expect(app.texts().join(" ")).toContain("key · hidden");
  expect(app.texts().join(" ")).not.toContain("private");
  await keys("y");
  expect(calls.at(-1)).toEqual(["--non-interactive", "--yes", "agents", "connect", "codex", "--model", "phala/glm-5", "--revision", "rev1"]);
});

test("a boolean setting is a value, and a second confirmation cannot repeat it", async () => {
  const { keys, calls } = await launch();
  await keys("6", "j", "j", "j", "j", "enter");
  await keys("down", "enter", "y", "y");
  expect(calls.filter(call => call.includes("set"))).toEqual([["--non-interactive", "--yes", "settings", "set", "connect-on-launch", "false"]]);
});

test("verification discloses activation and interrupted traffic before consent", async () => {
  const { app, keys, calls } = await launch(() => ({ gateway: { ...gateway, activeProfileId: "other" } }));
  await app.waitFor("Protected");
  await keys("4", "enter", "j", "j", "enter");
  const prompt = app.texts().join(" ");
  expect(prompt).toContain("makes the profile active");
  expect(prompt).toContain("may restart protection, ending requests in flight");
  expect(prompt).toContain("Work · work · custom");
  await keys("n");
  expect(calls.some(call => call.includes("verify"))).toBe(false);
});

test("changing the active profile during confirmation stops credential removal", async () => {
  let activeProfileId = "work";
  const { app, keys, calls } = await launch(() => ({ gateway: { ...gateway, activeProfileId } }));
  await app.waitFor("Protected");
  await keys("7", "enter", "j", "j", "j", "j", "j", "enter");
  expect(app.texts().join(" ")).toContain("Active profile   work");
  activeProfileId = "other";
  await keys("y");
  await app.waitFor("The active profile changed or the service disconnected. Refresh and try again.");
  expect(calls.some(call => call.includes("clear-credential"))).toBe(false);
});

test("request details use the selected page and preserve filter values", async () => {
  const { keys, calls } = await launch(args => {
    if (!args.includes("list")) return { gateway };
    const summary = gateway.sessionUsage;
    if (args.includes("--cursor")) return { items: [{ id: "second", at: 1000, model: "phala/glm-5", status: 200 }], summary };
    return { items: [], nextCursor: args.includes("7d") ? "next" : null, summary };
  });
  await keys("5", "enter", "7", "d", "enter", "enter", "enter", "enter", "enter");
  await keys("enter");
  expect(calls.at(-1)).toEqual(["--non-interactive", "--json", "usage", "list", "--since", "7d", "--cursor", "next"]);
  await keys("enter", "j", "enter");
  expect(calls.at(-1)).toEqual(["--non-interactive", "usage", "show", "second", "--receipt"]);
});
