import { execFileSync } from "node:child_process";
import { readFile, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { binaries } from "./distribution.mjs";
import { aliasLinks, buildLinuxPackages, packagedUnit } from "./package-linux.mjs";

const root = path.resolve(import.meta.dirname, "..");
const desktop = "private-ai-proxy-desktop";

export async function packageLinux({ directory, executable, identifier, version, env, updater }) {
  const triple = { x64: "x86_64-unknown-linux-gnu", arm64: "aarch64-unknown-linux-gnu" }[process.arch];
  if (!triple) throw new Error("Unsupported Linux architecture");
  // The runner resolves its symlink and opens nsh/ next to its real executable.
  const prefix = `/usr/lib/${identifier}`;
  const launcher = path.join(directory, `${identifier}.desktop`);
  const entry = await readFile(launcher, "utf8");
  if (!entry.includes(`
Exec=${executable}`)) throw new Error("Unexpected NSH desktop launcher");
  await writeFile(launcher, entry.replace(`
Exec=${executable}`, `
Exec=${desktop}`));
  const unit = path.join(directory, "private-ai-proxy.service");
  const service = await readFile(path.join(root, "src-tauri/installer/private-ai-proxy.service"), "utf8");
  await writeFile(unit, service.replace("ExecStart=/usr/libexec/private-ai-proxy/", "ExecStart=/usr/bin/"));
  const contents = [
    { src: path.join(directory, executable), dst: `${prefix}/${desktop}`, file_info: { mode: 0o755 } },
    { src: path.join(directory, "nsh"), dst: `${prefix}/nsh` },
    { src: launcher, dst: `/usr/share/applications/${identifier}.desktop` },
    { src: path.join(directory, `${identifier}.png`), dst: `/usr/share/pixmaps/${identifier}.png` },
    ...[desktop, ...binaries].map((name) => ({
      src: `../lib/${identifier}/${name}`, dst: `/usr/bin/${name}`, type: "symlink",
    })),
    ...binaries.map((name) => ({
      src: path.join(root, "src-tauri/binaries", `${name}-${triple}`),
      dst: `${prefix}/${name}`,
      file_info: { mode: 0o755 },
    })),
    ...aliasLinks,
    packagedUnit(unit),
  ];
  const packages = await buildLinuxPackages({
    kind: "desktop", version, arch: process.arch, contents, output: path.join(root, "release"),
    dependencies: {
      deb: ["libgtk-4-1 (>= 4.14)", "libwebkitgtk-6.0-4"],
      rpm: ["gtk4 >= 4.14", "webkitgtk6.0"],
      archlinux: ["gtk4>=4.14", "webkitgtk-6.0"],
    },
  });
  if (updater) {
    for (const file of packages.filter((item) => /.(deb|rpm)$/.test(item))) {
      execFileSync(process.execPath, [
        "node_modules/@tauri-apps/cli/tauri.js", "signer", "sign", "--app-version", version, file,
      ], { cwd: root, env, stdio: "inherit" });
      if (!(await stat(`${file}.sig`)).size) throw new Error(`Missing signature for ${file}`);
    }
  }
}
