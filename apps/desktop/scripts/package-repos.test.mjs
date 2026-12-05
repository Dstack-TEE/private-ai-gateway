import assert from "node:assert/strict";
import { readFileSync, symlinkSync, writeFileSync } from "node:fs";
import { lstat, mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

import { selectReleases, writeArch } from "./package-repos.mjs";
import { artifactName, releaseChecksumAssets } from "./release-artifacts.mjs";

const base = "https://example.test";
const channelNames = { stable: "private-ai-proxy", beta: "private-ai-proxy-beta" };
const architectures = { x64: "x86_64", arm64: "aarch64" };
const packagesFor = (version, arch) => [false, true].map((cli) =>
  artifactName({ version, platform: "linux", arch, cli, suffix: ".pkg.tar.zst" }));

for (const [beta, expectedBeta] of [["1.3.0-beta.10", "1.3.0-beta.10"], ["1.2.0-beta.10", "1.2.0"]]) {
  test(`Arch publishes stable and selects ${expectedBeta} for beta given ${beta}`, async (t) => {
    const root = await mkdtemp(path.join(tmpdir(), "pap-arch-repo-"));
    t.after(() => rm(root, { recursive: true, force: true }));
    const downloads = path.join(root, "downloads");
    const releases = selectReleases([beta, "1.1.0", "1.2.0", beta.replace(/10$/, "9")].map((version) => ({
      tag_name: `desktop-v${version}`, prerelease: version.includes("-beta."),
      assets: [{ name: releaseChecksumAssets[1] }],
    })));
    // Prepare only the release artifacts that belong in the two Arch repos.
    for (const version of new Set(["1.2.0", expectedBeta])) {
      const directory = path.join(downloads, `desktop-v${version}`);
      await mkdir(directory, { recursive: true });
      for (const arch of Object.keys(architectures)) {
        for (const file of packagesFor(version, arch)) {
          await writeFile(path.join(directory, file), file);
          await writeFile(path.join(directory, `${file}.sig`), `signature of ${file}`);
        }
      }
    }

    await writeArch({
      root, base, releases, downloads,
      repoAdd(directory, archive, packages) {
        for (const file of packages) {
          assert.equal(readFileSync(path.join(directory, `${file}.sig`), "utf8"), `signature of ${file}`);
        }
        const id = archive.slice(0, -".db.tar.gz".length);
        for (const extension of ["db", "files"]) {
          const alias = `${id}.${extension}`;
          writeFileSync(path.join(directory, `${alias}.tar.gz`), packages.join("\n"));
          symlinkSync(`${alias}.tar.gz`, path.join(directory, alias));
        }
      },
      sign(args) {
        const [operation, flag, signature, archive] = args;
        assert.deepEqual([operation, flag], ["--detach-sign", "--output"]);
        writeFileSync(signature, `signed ${readFileSync(archive, "utf8")}`);
      },
    });

    for (const [channel, id] of Object.entries(channelNames)) {
      assert.equal(await readFile(path.join(root, "arch", `${id}.conf`), "utf8"),
        `[${id}]\nSigLevel = Required DatabaseRequired\nServer = ${base}/arch/${channel}/$arch\n`);
      for (const [arch, machine] of Object.entries(architectures)) {
        const directory = path.join(root, "arch", channel, machine);
        const packages = packagesFor(channel === "stable" ? "1.2.0" : expectedBeta, arch);
        const databases = [`${id}.db`, `${id}.files`];
        assert.deepEqual((await readdir(directory)).sort(), [...packages, ...databases]
          .flatMap((file) => [file, `${file}.sig`]).sort());
        for (const file of databases) {
          assert.ok((await lstat(path.join(directory, file))).isFile());
          assert.equal(await readFile(path.join(directory, file), "utf8"), packages.join("\n"));
          assert.equal(await readFile(path.join(directory, `${file}.sig`), "utf8"), `signed ${packages.join("\n")}`);
        }
      }
    }
  });
}
