import { execFileSync } from "node:child_process";
import { access, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import path from "node:path";

const root = path.resolve(import.meta.dirname, "..");
const output = path.join(root, "runtime/web-dist");
const { name } = (await import("../nsh.json", { with: { type: "json" } })).default;
await mkdir(path.join(root, ".nsh"), { recursive: true });
const staging = await mkdtemp(path.join(root, ".nsh/web-"));
try {
  // Generate the app declarations, including desktop-only modules, before the web target checks the shared entry.
  const nsh = process.env.NSH_BIN || "nsh";
  execFileSync(nsh, ["check", "."], { cwd: root, stdio: "inherit" });
  execFileSync(nsh, ["package", ".", "--target", "web", "--out", staging], {
    cwd: root, stdio: "inherit",
  });
  const site = path.join(staging, name);
  await access(path.join(site, "index.html"));
  await rm(output, { recursive: true, force: true });
  await rename(site, output);
} finally {
  await rm(staging, { recursive: true, force: true });
}
