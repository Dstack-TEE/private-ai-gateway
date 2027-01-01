// Live end-to-end test of the installed Private AI Proxy with every supported
// coding agent. run.sh runs it as the test user inside the prepared container
// and passes the RedPill API key on stdin, which only `pap profiles add` reads.
import assert from "node:assert/strict";
import { execFile, spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { after, before, test } from "node:test";
import { setTimeout as sleep } from "node:timers/promises";
import { promisify } from "node:util";

import { parse as parseToml, stringify as stringifyToml } from "smol-toml";
import { parse as parseYaml, parseDocument } from "yaml";

import {
  assertVerifiedUsage, classifyReplyFailure, latestReplyUsage, newUsageForVerification, repeatedOutput,
} from "./reply-failure.mjs";
import { restartInstalledBackend, serviceStdio, waitFor } from "./install-lifecycle.mjs";

const MODEL = "z-ai/glm-5.3-flash";
const PROMPT = "Reply with exactly: PAP-OK";
const REPLY = "PAP-OK";
const REPLY_TIMEOUT = 240_000;
// Phases of a protection session that lost its verified service.
const OUTAGE_PHASES = ["reconnecting", "interrupted"];
const HOME = os.homedir();
const NATIVE_INSTALL = process.env.PAP_E2E_NATIVE_INSTALL === "1";
// The key reaches pap, so pap and node run from root-owned paths. Agent
// commands and connect use the agent shell's PATH after profile setup.
const PAP = process.env.PAP_E2E_PAP || "/usr/bin/pap";
const AGENT_ENV = { ...process.env };
if (process.env.AGENT_PATH) AGENT_ENV.PATH = [process.env.AGENT_PATH, process.env.PATH].join(path.delimiter);
const DATA_HOME = process.platform === "darwin" ? path.join(HOME, "Library/Application Support")
  : process.platform === "win32" ? process.env.APPDATA : path.join(HOME, ".local/share");
const TOKENS = path.join(DATA_HOME, "org.dstack.private-ai-proxy/agent-tokens");

// `files` are the configuration files a connection edits; `prompt` is the
// agent's one-shot command, which must use the default model connect selects;
// `sentinel` is a user setting written before connecting that must survive,
// into the file `seed` creates first if given; `selfWritten` are top-level
// keys the agent adds to those files by itself.
const ALL_AGENTS = [
  {
    id: "claude-code",
    sentinel: { file: ".claude/settings.json", path: ["env", "PAP_E2E_SENTINEL"], value: "kept" },
    surface: "messages",
    files: [".claude/settings.json"],
    prompt: ["claude", "-p", PROMPT],
  },
  {
    id: "codex",
    sentinel: { file: ".codex/config.toml", path: ["hide_agent_reasoning"], value: true },
    surface: "responses",
    files: [".codex/config.toml"],
    prompt: ["codex", "exec", "--skip-git-repo-check", PROMPT],
  },
  {
    id: "dsh",
    // dsh's owner-only credential store, holding a key the user saved.
    seed: { file: ".dsh/.credentials.yaml", text: "version: 1\n", mode: 0o600 },
    sentinel: { file: ".dsh/.credentials.yaml", path: ["refs", "PAP_E2E_SENTINEL"], value: "kept" },
    surface: "chat",
    files: [".dsh/cordis.patch.yml", ".dsh/.credentials.yaml"],
    prompt: ["dsh", "headless", PROMPT],
    verify: verifyDsh,
  },
  {
    id: "opencode",
    sentinel: { file: ".config/opencode/opencode.json", path: ["autoupdate"], value: false },
    surface: "chat",
    files: [".config/opencode/opencode.json"],
    prompt: [process.env.PAP_E2E_OPENCODE || "opencode", "run", PROMPT],
    selfWritten: ["$schema"],
  },
  {
    id: "pi",
    sentinel: { file: ".pi/agent/settings.json", path: ["quietStartup"], value: true },
    surface: "chat",
    files: [".pi/agent/models.json", ".pi/agent/settings.json"],
    prompt: ["pi", "-p", "--no-session", PROMPT],
  },
  {
    id: "oh-my-pi",
    sentinel: { file: ".omp/agent/config.yml", path: ["display", "showTurnTime"], value: true },
    surface: "chat",
    files: [".omp/agent/models.yml", ".omp/agent/config.yml"],
    prompt: ["omp", "-p", PROMPT],
  },
  {
    id: "openclaw",
    sentinel: { file: ".openclaw/openclaw.json", path: ["agents", "defaults", "timeoutSeconds"], value: 900 },
    surface: "chat",
    files: [".openclaw/openclaw.json"],
    prompt: ["openclaw", "agent", "--local", "--agent", "main", "--session-id", "pap-e2e", "-m", PROMPT],
  },
  {
    id: "hermes",
    sentinel: { file: ".hermes/config.yaml", path: ["display", "compact"], value: true },
    surface: "chat",
    files: [".hermes/config.yaml"],
    prompt: ["hermes", "chat", "-q", PROMPT, "--oneshot", "-Q"],
  },
];

// run.sh --agents limits the test, like the installs, to these ids.
const SELECTED = process.env.PAP_E2E_AGENTS?.split(",").filter(Boolean) ?? [];
const AGENTS = SELECTED.length ? ALL_AGENTS.filter(({ id }) => SELECTED.includes(id)) : ALL_AGENTS;
assert.equal(AGENTS.length, SELECTED.length || ALL_AGENTS.length, `unknown agent in ${SELECTED.join(",")}`);

const INFERENCE = {
  chat: ["/v1/chat/completions", { model: MODEL, max_tokens: 16, messages: [{ role: "user", content: PROMPT }] }],
  messages: ["/v1/messages", { model: MODEL, max_tokens: 16, messages: [{ role: "user", content: PROMPT }] }],
  responses: ["/v1/responses", { model: MODEL, max_output_tokens: 16, input: PROMPT }],
};

// Provider definitions a disconnect keeps by design (provider_namespace in
// agent-bridge/src/agents/projection.rs); everything else must be restored.
const RETAINED = [
  ["model_providers", "private_ai_proxy"],
  ["provider", "private-ai-proxy"],
  ["providers", "private-ai-proxy"],
  ["models", "providers", "private-ai-proxy"],
  ["secrets", "providers", "private-ai-proxy"],
];

const apiKey = readFileSync(0, "utf8").trim();
const STEPS = ["detected", "reply", "usage", "restored", "revoked"];
const results = new Map(AGENTS.map((agent) => [agent.id, {}]));
const session = {};
let localApiUrl;
let serviceHost;

function spawn(command, args, { input, env, stdio, timeout = 120_000 } = {}) {
  return spawnSync(command, args, {
    input,
    env,
    stdio: stdio ?? [input === undefined ? "ignore" : "pipe", "pipe", "pipe"],
    encoding: "utf8",
    timeout,
    maxBuffer: 64 * 1024 * 1024,
  });
}

function run(command, args, options) {
  const result = spawn(command, args, options);
  if (result.error) throw new Error(`${command} did not finish: ${result.error.message}`);
  return result;
}

function pap(args, options) {
  const result = run(PAP, args, { ...options, stdio: serviceStdio(args) });
  assert.equal(result.status, 0, `pap ${args.join(" ")} exited ${result.status}: ${result.stderr?.trim() ?? "see the command output"}`);
  return result.stdout;
}

const papJson = (...args) => JSON.parse(pap(["--json", ...args]));
const protection = () => papJson("status").gateway.protection.phase;
const listed = (agent) => papJson("agents", "list").find(({ id }) => id === agent.id);
const readToken = (agent) => readFileSync(path.join(TOKENS, agent.id), "utf8").trim();
const nowSeconds = () => Math.floor(Date.now() / 1000);
const tail = (text) => text?.trim().split("\n").slice(-40).join("\n") || "(empty)";

// Masks the API key, agent tokens and anything shaped like a credential in
// output the test prints.
function redact(text) {
  let tokens = [];
  try {
    tokens = readdirSync(TOKENS).map((name) => readFileSync(path.join(TOKENS, name), "utf8").trim());
  } catch {
    // No agent is connected.
  }
  let masked = text;
  for (const secret of [apiKey, ...tokens].filter(Boolean)) masked = masked.replaceAll(secret, "[redacted]");
  return masked
    .replace(/sk-[\w-]{6,}/g, "sk-[redacted]")
    .replace(/(bearer\s+)[\w.~+/=-]+/gi, "$1[redacted]")
    .replace(/((?:api[_-]?key|token|secret|password|authorization)["']?\s*[:=]\s*["']?)[^\s"',;}]+/gi, "$1[redacted]")
    .replace(/\b[0-9a-f]{32,}\b/gi, "[redacted]");
}

function reachable(host) {
  return new Promise((resolve) => {
    const socket = net.connect({ host, port: 443, timeout: 5_000 });
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("timeout", () => {
      socket.destroy();
      resolve(false);
    });
    socket.once("error", () => resolve(false));
  });
}

// run.sh disconnects or reconnects the container's network when it reads
// this line; the test then waits until the service is unreachable or back.
async function setNetwork(state) {
  console.log(`::pap-e2e network ${state}`);
  await waitFor(`the network to go ${state}`, async () => (await reachable(serviceHost)) === (state === "up"));
}

async function step(row, name, check) {
  try {
    const value = await check();
    row[name] = "ok";
    return value;
  } catch (error) {
    row[name] = error.upstream ? "UPSTREAM" : "FAIL";
    throw error;
  }
}

const connect = (agent) => pap(["agents", "connect", agent.id, "--model", MODEL, "--yes"], { env: AGENT_ENV });
const readText = (file) => {
  const absolute = path.join(HOME, file);
  return existsSync(absolute) ? readFileSync(absolute, "utf8") : null;
};
const readFiles = (agent) => agent.files.map(readText);

// Sets one setting in a file, keeping the file's format and, for YAML, comments.
function writeSetting({ file, path: keys, value }) {
  const absolute = path.join(HOME, file);
  const text = readText(file);
  if (/\.ya?ml$/.test(file)) {
    const document = parseDocument(text ?? "");
    document.setIn(keys, value);
    writeFileSync(absolute, String(document));
    return;
  }
  const config = parseConfig(file, text);
  let node = config;
  for (const key of keys.slice(0, -1)) node = node[key] ??= {};
  node[keys.at(-1)] = value;
  writeFileSync(absolute, file.endsWith(".toml") ? stringifyToml(config) : `${JSON.stringify(config, null, 2)}\n`);
}

const readSetting = ({ file, path: keys }) => keys.reduce((node, key) => node?.[key], parseConfig(file, readText(file)));

function parseConfig(file, text) {
  if (text === null) return {};
  if (file.endsWith(".toml")) return parseToml(text);
  if (/\.ya?ml$/.test(file)) return parseYaml(text) ?? {};
  return JSON.parse(text);
}

// A parent object that only held a removed entry is equivalent to an absent one.
function prune(value) {
  if (Array.isArray(value)) return value.map(prune);
  if (value === null || typeof value !== "object" || value instanceof Date) return value;
  return Object.fromEntries(
    Object.entries(value)
      .map(([key, child]) => [key, prune(child)])
      .filter(([, child]) => !(child?.constructor === Object && Object.keys(child).length === 0)),
  );
}

// The routing and credentials a disconnect must restore: each file without
// the provider definitions it keeps and the agent's own additions.
function routing(agent) {
  return readFiles(agent).map((text, index) => {
    const config = parseConfig(agent.files[index], text);
    for (const key of agent.selfWritten ?? []) delete config[key];
    for (const keys of RETAINED) {
      const parent = keys.slice(0, -1).reduce((node, key) => node?.[key], config);
      if (parent && typeof parent === "object") delete parent[keys.at(-1)];
    }
    return prune(config);
  });
}

// The HTTP status and error code of one Local API request; `error.type` holds
// the code in both the OpenAI and the Anthropic error shape. Each opens its own
// connection: the Local API closes idle keep-alive connections, and a pooled
// one may already be closed when it is reused.
function localApi(token, pathname, body) {
  return new Promise((resolve, reject) => {
    const request = http.request(new URL(pathname, localApiUrl), {
      agent: false,
      method: body ? "POST" : "GET",
      headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
      timeout: 60_000,
    });
    request.on("response", (response) => {
      let text = "";
      response.setEncoding("utf8");
      response.on("data", (chunk) => (text += chunk));
      response.on("end", () => {
        let code;
        try {
          code = JSON.parse(text).error?.type;
        } catch {
          code = undefined;
        }
        resolve({ status: response.statusCode, code });
      });
    });
    request.on("timeout", () => request.destroy(new Error(`${pathname} timed out`)));
    request.on("error", reject);
    request.end(body && JSON.stringify(body));
  });
}

// Tolerates formatting around the reply, such as **PAP-OK** or "PAP-OK.",
// but not a different reply.
const normalizeReply = (line) => line.trim().replace(/^[*`"'“”‘’]+|[*`"'“”‘’.,;:!?]+$/g, "");

// Every usage record matching the filter, newest first.
function usageRecords(...filter) {
  const records = [];
  let cursor;
  do {
    const page = papJson("usage", "list", ...filter, "--limit", "100", ...(cursor ? ["--cursor", cursor] : []));
    records.push(...page.items);
    cursor = page.nextCursor;
  } while (cursor);
  return records;
}

const agentUsage = (agent) => usageRecords("--agent", agent.id);

function assertReply(agent) {
  const [command, ...args] = agent.prompt;
  let previousIds;
  let snapshotError;
  try {
    previousIds = new Set(agentUsage(agent).map(({ id }) => id));
  } catch (error) {
    snapshotError = error;
  }
  const result = spawn(command, args, { env: AGENT_ENV, timeout: REPLY_TIMEOUT });
  const { error, stdout, stderr } = result;
  if (!error && stdout.split("\n").some((line) => normalizeReply(line) === REPLY)) return;

  let record;
  let usage = "none since the prompt";
  try {
    if (snapshotError) throw snapshotError;
    record = latestReplyUsage(agentUsage(agent), previousIds);
    if (record) {
      const { method, path: requestPath, status: httpStatus, verified, leftDevice, detail } = record;
      usage = `${method} ${requestPath}: HTTP ${httpStatus}, verified ${verified}, left device ${leftDevice}: ${detail}`;
    }
  } catch (usageError) {
    usage = `unreadable: ${usageError.message}`;
  }
  const { reason, upstream } = classifyReplyFailure({ ...result, record, model: MODEL, reply: REPLY, timeout: REPLY_TIMEOUT });
  const repetition = repeatedOutput(`${stdout ?? ""}\n${stderr ?? ""}`);
  const report = [
    `${agent.id} ${reason}`,
    ...(repetition ? [`output contains ${repetition.length.toLocaleString("en-US")} consecutive ${JSON.stringify(repetition.character)} characters`] : []),
    `--- stdout (last 40 lines)`,
    tail(stdout),
    `--- stderr (last 40 lines)`,
    tail(stderr),
    `--- latest usage record`,
    usage,
  ];
  throw Object.assign(new assert.AssertionError({ message: redact(report.join("\n")) }), { upstream });
}

// Receipt audits finish after delivery, so wait for every uncancelled record to settle.
async function settledUsage(agent, since, previousIds = new Set()) {
  const deadline = Date.now() + 120_000;
  for (;;) {
    const { items: page } = papJson("usage", "list", "--agent", agent.id, "--since", String(since), "--limit", "100");
    const items = newUsageForVerification(page, previousIds);
    if ((items.length > 0 && items.every(({ verified }) => verified != null)) || Date.now() > deadline) {
      return items;
    }
    await sleep(2_000);
  }
}

// dsh prints the tree a profile would compose; `!!js` values stay strings.
function dshTree(...args) {
  const { status, stdout, stderr } = run("dsh", args, { env: AGENT_ENV });
  assert.equal(status, 0, `dsh ${args.join(" ")}: ${stderr}`);
  const rows = parseYaml(stdout, { customTags: [{ tag: "tag:yaml.org,2002:js", resolve: (value) => value }] });
  return (id) => rows.find((row) => row.id === id);
}

// The acp profile picks its own model, so the connection replaces its config
// with the two fields the pinned acp-app bundle ships. dsh also sends requests
// shaped by the provider's compat switches, which the Local API does not
// record: replaying the connected provider against a local recorder through
// dsh's own --patch overlay shows exactly what it sends.
async function verifyDsh() {
  const shipped = dshTree("--profile", "acp", "--dump-default-config")("acp");
  assert.deepEqual(
    { name: shipped?.name, keys: Object.keys(shipped?.config ?? {}).sort() },
    { name: "@deepseek-ai/dsh-acp", keys: ["model", "provider"] },
    "dsh's shipped acp row changed shape; review what the connection replaces",
  );
  const connected = { provider: "private-ai-proxy", model: MODEL };
  assert.deepEqual(dshTree("--profile", "acp", "--dump-config")("acp").config, connected);
  const headless = dshTree("--profile", "headless", "--dump-config");
  assert.deepEqual(headless("agent-default-model").config, connected);
  assert.equal(headless("web-search-deepseek").disabled, true, "DeepSeek web search is still enabled");
  assert.equal(headless("credentials").disabled, false, "dsh's headless credential store is disabled");
  const provider = headless("llm-pi-ai").config.providers["private-ai-proxy"];

  const bodies = [];
  const recorder = http.createServer((request, response) => {
    let text = "";
    request.on("data", (chunk) => (text += chunk));
    request.on("end", () => {
      bodies.push(JSON.parse(text));
      const chunk = (delta, reason) =>
        `data: ${JSON.stringify({ id: "r", object: "chat.completion.chunk", created: 0, model: MODEL, choices: [{ index: 0, delta, finish_reason: reason }] })}\n\n`;
      response.writeHead(200, { "content-type": "text/event-stream" });
      response.end(`${chunk({ role: "assistant", content: REPLY }, null)}${chunk({}, "stop")}data: [DONE]\n\n`);
    });
  });
  await new Promise((resolve) => recorder.listen(0, "127.0.0.1", resolve));
  const directory = mkdtempSync(path.join(os.tmpdir(), "pap-e2e-dsh-"));
  try {
    const overlay = path.join(directory, "recorder.yml");
    const baseURL = `http://127.0.0.1:${recorder.address().port}/v1`;
    writeFileSync(overlay, JSON.stringify([{ id: "llm-pi-ai", config: { providers: { "private-ai-proxy": { ...provider, baseURL } } } }]));
    await promisify(execFile)("dsh", ["headless", "--patch", overlay, PROMPT], { env: AGENT_ENV, timeout: REPLY_TIMEOUT });
  } finally {
    recorder.close();
    rmSync(directory, { recursive: true, force: true });
  }
  assert.ok(bodies.length > 0, "dsh sent nothing to the recorder");
  // dsh caps output with max_tokens only for a model that declares a limit.
  const limited = provider.models.find(({ id }) => id === MODEL)?.maxTokens !== undefined;
  for (const body of bodies) {
    assert.equal(body.model, MODEL);
    assert.ok(!("max_completion_tokens" in body), "dsh sent max_completion_tokens");
    if (limited) assert.ok(Number.isInteger(body.max_tokens), "dsh did not send max_tokens");
    assert.ok(!body.messages.some(({ role }) => role === "developer"), "dsh sent a developer message");
  }
}

// Let the installed version supply its RedPill preset, including before upgrades.
const addProfile = (id, name) =>
  pap(["profiles", "add", "--id", id, "--name", name, "--provider", "redpill", "--key-stdin", "--yes"], { input: apiKey });

// `pap start` exits on the first network error while the service keeps
// retrying, so wait for that retry. Any other failure ends the run.
async function startProtection() {
  const args = ["start", "--yes"];
  const result = run(PAP, args, { stdio: serviceStdio(args) });
  if (result.status === 0) return;
  const reason = result.stderr?.trim() ?? "see the command output";
  assert.match(reason, /Cannot reach .+ keeps retrying until pap stop\./s, `pap start --yes exited ${result.status}: ${reason}`);
  console.log(`pap start --yes: ${reason}`);
  await waitFor("protection after a network error", () => protection() === "protected", 90_000);
  // Only a successful start registers the service to run at login.
  pap(args);
}

before(async () => {
  assert.ok(apiKey, "Pass the RedPill API key on stdin");
  pap(["service", "start"]);
  addProfile("redpill", "RedPill");
  await startProtection();
  if (NATIVE_INSTALL) {
    const status = papJson("status");
    assert.equal(status.gateway.protection.phase, "protected", "The native install did not start verified protection");
    localApiUrl = status.gateway.proxyUrl;
    return;
  }
  serviceHost = new URL(papJson("profiles", "show", "redpill").remoteUrl).hostname;
  // A second verified profile for the same service: switching to it during
  // the outage restarts protection, which then cannot verify. Adding it may
  // restart protection on it, and a switch is refused until that settles.
  addProfile("redpill-alt", "RedPill (alternate)");
  await waitFor("protection after adding redpill-alt", () => protection() === "protected");
  if (papJson("status").gateway.activeProfileId !== "redpill") {
    pap(["profiles", "use", "redpill", "--yes"]);
    await waitFor("protection on redpill", () => protection() === "protected");
  }
  assert.equal(papJson("status").gateway.activeProfileId, "redpill");
  localApiUrl = papJson("status").gateway.proxyUrl;
});

for (const agent of AGENTS) {
  test(agent.id, async () => {
    const row = results.get(agent.id);
    await step(row, "detected", () => assert.ok(listed(agent)?.installed, `${agent.id} is not detected`));
    if (agent.seed) writeFileSync(path.join(HOME, agent.seed.file), agent.seed.text, { mode: agent.seed.mode });
    writeSetting(agent.sentinel);
    const original = routing(agent);
    connect(agent);
    const token = readToken(agent);
    assert.equal((await localApi(token, "/v1/models")).status, 200, "the new agent token is not accepted");

    const since = nowSeconds();
    await step(row, "reply", async () => {
      assertReply(agent);
      await agent.verify?.();
    });
    await step(row, "usage", async () => {
      assertVerifiedUsage(await settledUsage(agent, since), `${agent.id} request`);
    });

    pap(["agents", "disconnect", agent.id, "--yes"]);
    await step(row, "restored", () => {
      const { path: keys, value } = agent.sentinel;
      assert.deepEqual(readSetting(agent.sentinel), value, `the user setting ${keys.join(".")} was lost`);
      assert.deepEqual(routing(agent), original, `${agent.id} disconnect did not restore its original routing`);
    });
    await step(row, "revoked", async () => assert.equal((await localApi(token, "/v1/models")).status, 401,
      `${agent.id} token was still accepted after disconnect`));
  });
}

const passed = () => AGENTS.filter((agent) => STEPS.every((name) => results.get(agent.id)[name] === "ok"));
const connected = new Map();

// Each check is its own subtest, so one failure does not hide the others.
const check = (t, name, assertion) => t.test(name, () => step(session, name, assertion));

test("fails closed while the network is down", { skip: NATIVE_INSTALL && "requires the Linux container network" }, async (t) => {
  const agents = passed();
  assert.ok(agents.length > 0, "no agent passed its own test");
  for (const agent of agents) {
    const original = routing(agent);
    connect(agent);
    connected.set(agent.id, { original, files: readFiles(agent), token: readToken(agent) });
  }
  const clientToken = pap(["token", "show", "--yes"]).trim();

  await setNetwork("down");
  // The service notices the outage too, and refuses the switch while it pauses
  // protection. Any other failure ends the test.
  const args = ["profiles", "use", "redpill-alt", "--yes"];
  let refused;
  await waitFor("the service to accept the profile switch", () => {
    const result = run(PAP, args, { stdio: serviceStdio(args) });
    refused = result.status === 0 ? undefined : (result.stderr?.trim() ?? "see the command output");
    return !refused || !refused.includes("Another operation is in progress");
  });
  assert.equal(refused, undefined, `pap ${args.join(" ")}: ${refused}`);
  const phase = await waitFor("verification to fail", () => {
    const current = protection();
    return !["protected", "verifying"].includes(current) && current;
  });
  // Only requests recorded once verification has failed count. The switch
  // starts a new verifier generation, and the backend discards events from the
  // old one, so a request still in flight from before the outage is never
  // recorded after this point.
  const before = new Set(usageRecords().map(({ id }) => id));

  await check(t, "outage phase", () => assert.ok(OUTAGE_PHASES.includes(phase), `phase ${phase}`));
  await check(t, "configs kept", () => {
    for (const agent of agents) {
      assert.deepEqual(readFiles(agent), connected.get(agent.id).files, `${agent.id} no longer points at the Local API`);
      assert.ok(listed(agent).connected, `${agent.id} is reported disconnected`);
    }
  });
  await check(t, "agent tokens 503", async () => {
    for (const agent of agents) {
      const [pathname, body] = INFERENCE[agent.surface];
      const answer = await localApi(connected.get(agent.id).token, pathname, body);
      assert.deepEqual(answer, { status: 503, code: "gateway_not_verified" }, `${agent.id}: ${pathname}`);
    }
  });
  await check(t, "client token 503", async () => {
    const answer = await localApi(clientToken, ...INFERENCE.chat);
    assert.deepEqual(answer, { status: 503, code: "gateway_not_verified" });
  });
  await check(t, "nothing forwarded", () => {
    const forwarded = usageRecords().filter(({ id, leftDevice }) => leftDevice && !before.has(id));
    const describe = ({ agent, method, path: p, status, at, detail }) =>
      `${agent ?? "Local API client"} ${method} ${p}: HTTP ${status} at ${new Date(at * 1000).toISOString()}: ${detail}`;
    assert.equal(forwarded.length, 0, redact(`forwarded during the outage:\n${forwarded.map(describe).join("\n")}`));
  });
});

test("recovers when the network returns", { skip: NATIVE_INSTALL && "requires the Linux container network" }, async () => {
  const agents = passed().filter((agent) => connected.has(agent.id));
  assert.ok(agents.length > 0, "no agent is connected");
  await step(session, "recovered", async () => {
    await setNetwork("up");
    // Releases that withdraw agent tokens during an outage publish them again
    // shortly after protection is verified.
    const accepted = async (agent) => (await localApi(connected.get(agent.id).token, "/v1/models")).status === 200;
    await waitFor(
      "protection and the agent tokens to recover",
      async () => protection() === "protected" && (await Promise.all(agents.map(accepted))).every(Boolean),
      180_000,
    );
    assertReply(agents[0]);
  });
});

test("stop restores every agent and revokes every token", { skip: NATIVE_INSTALL || process.env.PAP_E2E_KEEP_SERVICE === "1" }, async () => {
  const agents = passed().filter((agent) => connected.has(agent.id));
  assert.ok(agents.length > 0, "no agent is connected");
  await step(session, "stop restores", async () => {
    pap(["stop", "--yes"]);
    for (const agent of agents) {
      const { original, token } = connected.get(agent.id);
      assert.deepEqual(routing(agent), original, `${agent.id} was not restored`);
      assert.equal((await localApi(token, "/v1/models")).status, 401, `${agent.id} token still accepted`);
    }
    pap(["service", "stop", "--yes"]);
    for (const agent of agents) {
      assert.deepEqual(routing(agent), connected.get(agent.id).original, `${agent.id} changed on service stop`);
    }
  });
});

if (NATIVE_INSTALL) {
  test("the installed backend resumes verified requests after restart", async () => {
    const agents = passed();
    assert.equal(agents.length, 1, "The native install must pass the OpenCode connection and request first");
    const [agent] = agents;
    connect(agent);
    const token = readToken(agent);
    const connectedConfig = readFiles(agent);
    await restartInstalledBackend(pap, () => papJson("status"), process.env.PAP_E2E_LAUNCHD_PLIST, ({ gateway }) =>
      gateway?.protection.phase === "protected" && gateway.status === "verified" && gateway.sessionActive === true);
    localApiUrl = papJson("status").gateway.proxyUrl;
    assert.deepEqual(readFiles(agent), connectedConfig, "The restart changed the connected OpenCode configuration");
    await waitFor("the resumed Local API to accept the connected agent token", async () =>
      (await localApi(token, "/v1/models")).status === 200);
    const since = nowSeconds();
    const previousIds = new Set(agentUsage(agent).map(({ id }) => id));
    assertReply(agent);
    assertVerifiedUsage(await settledUsage(agent, since, previousIds), "The resumed request");
    // The outer install test leaves OpenCode connected for the documented uninstaller.
  });
}

after(() => {
  const rows = [["agent", ...STEPS], ...[...results].map(([id, row]) => [id, ...STEPS.map((name) => row[name] ?? "-")])];
  const widths = rows[0].map((_, column) => Math.max(...rows.map((row) => row[column].length)));
  const lines = rows.map((row) => row.map((cell, column) => cell.padEnd(widths[column])).join("  ").trimEnd());
  const phases = Object.entries(session).map(([name, result]) => `${name}: ${result}`);
  console.log(["", ...lines, "", ...phases, ""].join("\n"));
});
