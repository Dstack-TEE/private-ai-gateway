import { run, spawn, type ChildProcess } from "process";
import type { AgentPreview, AppState } from "../src/shared/contracts.generated";

const CLI = "private-ai-proxy";

// Keep terminal controls and directional overrides out of display text.
export function plain(text: string): string {
  return text.replace(/[\x00-\x09\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/g, " ").trim();
}

export function message(error: unknown): string {
  return plain(error instanceof Error ? error.message : String(error));
}

export async function command(args: string[], confirmed = false): Promise<string> {
  const result = await run(CLI, ["--non-interactive", ...(confirmed ? ["--yes"] : []), ...args], {
    timeoutMs: args[0] === "update" ? 900000 : 180000,
  });
  if (result.code !== 0) {
    const error = result.stderr || result.stdout || "PAP command failed";
    if (args[0] === "--json" && error.startsWith("{")) {
      throw new Error(JSON.parse(error).error?.message ?? "PAP command failed");
    }
    throw new Error(error);
  }
  return result.stdout;
}

// Sign-in prints a URL while it waits. Credentials travel only over the stdin pipe.
export function interactive(args: string[], secret: string | undefined, progress: (text: string) => void,
  started: (child: ChildProcess) => void): Promise<string> {
  return new Promise((resolve, reject) => {
    const child = spawn(CLI, ["--non-interactive", "--yes", ...args], {
      stdin: secret === undefined ? "null" : "pipe", timeoutMs: 960000,
    });
    started(child);
    let output = "";
    let errors = "";
    child.on("stdout", chunk => { output += chunk; });
    child.on("stderr", chunk => {
      errors += chunk;
      if (secret === undefined) progress(plain(errors));
    });
    child.on("exit", result => {
      if (result.code === 0) resolve(output);
      else if (result.signal) reject(new Error("Command stopped"));
      else reject(new Error(result.error || errors || "PAP command stopped"));
    });
    if (secret !== undefined) {
      try {
        child.write(secret + "\n");
        child.end();
      } catch (error) {
        child.kill();
        reject(error);
      }
    }
  });
}

export type Snapshot = { service: "offline" } | { service: "unavailable" } | { service: "connected"; state: AppState };

export async function snapshot(): Promise<Snapshot> {
  try {
    const { status, gateway } = JSON.parse(await command(["--json", "status"]));
    if (status === "not_running") return { service: "offline" };
    if (gateway?.protection && gateway.sessionUsage && Array.isArray(gateway.profiles)) {
      return { service: "connected", state: gateway };
    }
  } catch {
    // Status exposes diagnostics on demand. Never echo raw errors on refresh.
  }
  return { service: "unavailable" };
}

export async function preview(args: string[]) {
  const data: AgentPreview = JSON.parse(await command(["--json", ...args, "--dry-run"]));
  if (data.agent.id !== args[2] || data.connect !== (args[1] === "connect") || !data.revision) {
    throw new Error("Unexpected agent preview. Refresh the agent list.");
  }
  const changes = data.changes.map(({ key, before, after, sensitive }) =>
    sensitive ? `${key} · hidden` : `${key}   ${before ?? "—"} → ${after ?? "—"}`);
  return {
    args: [...args, "--revision", data.revision],
    text: plain([data.agent.configPath, ...changes, data.note].join("\n")),
  };
}
