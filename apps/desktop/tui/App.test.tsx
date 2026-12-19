import { expect, open, test } from "nsh/test";
import type { Snapshot } from "./status";

const CONNECTED: Snapshot = {
  service: "connected",
  protection: { phase: "protected", title: "Protected", tone: "success", protectedSince: 1_700_000_000, verificationFailed: false },
  profile: { name: "Work", provider: "RedPill", serviceHost: "rapid.api.redpill.ai", credentialSaved: true },
  endpoint: { localUrl: "http://127.0.0.1:4180", available: true },
  usage: { requests: 12, inputTokens: 34_000, outputTokens: 5600, costUsd: 0.42, protected: 11, blockedLocally: 1, failedProof: 0 },
  agents: [
    { id: "codex", name: "Codex", installed: true, connected: true, needsAttention: false },
    { id: "claude-code", name: "Claude Code", installed: true, connected: false, needsAttention: true },
    { id: "opencode", name: "OpenCode", installed: false, connected: false, needsAttention: false },
  ],
  models: [
    { id: "phala/glm-5", name: "GLM 5", kind: "chat", contextLength: 128_000, tee: true },
    { id: "phala/qwen-embed", name: "Qwen Embedding", kind: "embeddings", contextLength: 8192, tee: true },
    { id: "openai/gpt-oss-120b", name: "GPT OSS", kind: "chat", contextLength: null, tee: false },
  ],
};

// A terminal-sized viewport: 80 x 24 Cells at the default 8 x 16 points per Cell.
const TERMINAL = { width: 640, height: 384, platform: "linux" } as const;

function serve(...answers: Snapshot[]) {
  const calls = { count: 0 };
  const modules = {
    "pap-tui": {
      "PapTui.snapshot": async () => JSON.stringify(answers[Math.min(calls.count++, answers.length - 1)]),
    },
  };
  return { calls, modules };
}

test("overview shows protection, profile, endpoint and usage without secrets", async () => {
  const app = await open("./App.tsx", { ...TERMINAL, modules: serve(CONNECTED).modules });
  await app.waitFor("Protected");
  expect(app.shows("Work · RedPill")).toBe(true);
  expect(app.shows("rapid.api.redpill.ai")).toBe(true);
  expect(app.shows("text:http://127.0.0.1:4180")).toBe(true);
  expect(app.shows("12 requests")).toBe(true);
  expect(app.shows("34k in · 5,600 out · $0.42")).toBe(true);
  expect(app.shows("1 blocked")).toBe(true);
  expect(app.shows("r refresh · 1-3 sections · / search models · q quit")).toBe(true);
});

test("agents and searchable models are one key away", async () => {
  const app = await open("./App.tsx", { ...TERMINAL, modules: serve(CONNECTED).modules });
  await app.waitFor("Protected");
  await app.keyboard.press("2");
  await app.waitFor("Claude Code");
  expect(app.shows("Needs attention")).toBe(true);
  expect(app.shows("Run pap agents list for details.")).toBe(true);
  expect(app.shows("Not installed")).toBe(true);
  await app.keyboard.press("3");
  await app.waitFor("phala/glm-5");
  expect(app.shows("3 of 3 models")).toBe(true);
  await app.type("Search models", "phala chat");
  await app.waitFor("1 of 3 models");
  expect(app.shows("phala/glm-5")).toBe(true);
  expect(app.shows("openai/gpt-oss-120b")).toBe(false);
  await app.keyboard.press("escape");
  await app.keyboard.press("1");
  await app.waitFor("Protected");
});

test("an offline service shows how to start it, and r retries", async () => {
  const { calls, modules } = serve({ service: "offline" }, CONNECTED);
  const app = await open("./App.tsx", { ...TERMINAL, modules });
  await app.waitFor("Background service is not running");
  expect(app.shows("Start it with pap service start, then press r.")).toBe(true);
  await app.keyboard.press("r");
  await app.waitFor("Protected");
  expect(calls.count).toBe(2);
});

test("an unreadable service and empty lists explain themselves", async () => {
  const empty: Snapshot = { ...CONNECTED, profile: null, agents: [], models: [] };
  const app = await open("./App.tsx", { ...TERMINAL, modules: serve({ service: "unavailable" }, empty).modules });
  await app.waitFor("Background service unavailable");
  await app.keyboard.press("r");
  await app.waitFor("No profile. Sign in with pap profiles login <id>.");
  await app.keyboard.press("2");
  await app.waitFor("No supported agents found.");
  await app.keyboard.press("3");
  await app.waitFor("No models yet. Models appear after the service is verified.");
});
