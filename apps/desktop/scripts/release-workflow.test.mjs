import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { load } from "js-yaml";
import { publishedRelease, releaseChannel } from "./release-channel.mjs";

const repositoryRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../..");
const reviewFixtureRoot = path.join(path.dirname(fileURLToPath(import.meta.url)), "fixtures/app-store-review");
const appStoreReleaseNotes = "apps/desktop/packaging/app-store/release_notes.txt";

async function readWorkflow(name) {
  return load(await readFile(path.join(repositoryRoot, ".github/workflows", name), "utf8"));
}

async function readWhatsNew(version, { override = "", notes } = {}) {
  const review = await readWorkflow("desktop-mac-app-store-review.yml");
  const step = review.jobs["release-notes"].steps.find((step) => step.id === "notes");
  assert.ok(step, "missing What's New step");
  const directory = await mkdtemp(path.join(tmpdir(), "app-store-review-"));
  const outputPath = path.join(directory, "output");
  const summaryPath = path.join(directory, "summary");
  try {
    if (typeof notes === "string") {
      const notesPath = path.join(directory, appStoreReleaseNotes);
      await mkdir(path.dirname(notesPath), { recursive: true });
      await writeFile(notesPath, notes);
    }
    execFileSync("bash", ["-c", step.run], {
      cwd: notes === undefined ? repositoryRoot : directory,
      env: {
        ...process.env,
        ASC_REVIEW_VERSION: version,
        REVIEW_WHATS_NEW: override,
        GITHUB_OUTPUT: outputPath,
        GITHUB_STEP_SUMMARY: summaryPath,
      },
      stdio: "pipe",
    });
    const output = await readFile(outputPath, "utf8");
    const match = output.match(/^whats_new<<([^\n]+)\n([\s\S]*)\n\1\n$/);
    assert.ok(match, "missing multiline What's New output");
    return { text: match[2], summary: await readFile(summaryPath, "utf8") };
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

test("only release tags publish, after every package, in order", async () => {
  const [release, direct, feed, npm] = await Promise.all([
    readWorkflow("desktop-release.yml"),
    readWorkflow("desktop-native.yml"),
    readWorkflow("desktop-update-feed.yml"),
    readWorkflow("private-ai-proxy-npm.yml"),
  ]);
  // Only release tags start Desktop release, so its run number counts releases.
  assert.deepEqual(release.on, { push: { tags: ["desktop-v*"] } });
  assert.equal(release.jobs.release.uses, "./.github/workflows/desktop-native.yml");
  assert.equal(direct.on.push.tags, undefined);
  assert.equal(direct.jobs["mac-app-store"].with.build_number, "${{ needs.version.outputs.app_store_build_number }}");
  // npm trusted publishing checks the top-level workflow, so the npm
  // publisher is dispatched, never called.
  assert.equal(npm.on.workflow_call, undefined);

  const needs = (job) => [direct.jobs[job].needs ?? []].flat();
  const after = (job, dependency) => needs(job).some((need) => need === dependency || after(need, dependency));
  assert.ok(after("release", "package") && after("release", "mac-app-store"));
  // The App Store upload cannot be undone, so it waits for every
  // verification job that the packages wait for.
  for (const job of needs("package").filter((need) => need.startsWith("verify"))) assert.ok(after("mac-app-store", job), job);
  assert.ok(after("update-feed", "release"));
  assert.equal(direct.jobs["update-feed"].with.mode, "r2");
  assert.ok(after("legacy-feed-bridge", "update-feed"));
  assert.equal(direct.jobs["legacy-feed-bridge"].with.mode, "bridge");
  assert.ok(after("publish-npm", "update-feed"));
  assert.equal(direct.jobs["publish-npm"].needs, "update-feed");
  // Stable and beta both write the beta feed, so they need one shared queue.
  assert.deepEqual(feed.concurrency, { group: "desktop-update-feed", queue: "max" });
  // Beta releases skip the App Store job; a later job without a status check
  // function would be skipped with it.
  for (const [name, job] of Object.entries(direct.jobs)) {
    if (after(name, "mac-app-store")) assert.match(job.if ?? "", /!cancelled\(\)/, name);
  }
  // Pull requests and test builds have no release channel, so every job
  // that can write runs only behind the release job.
  assert.match(direct.jobs.release.if, /needs\.version\.outputs\.channel != ''/);
  for (const [name, job] of Object.entries(direct.jobs)) {
    if (Object.values(job.permissions ?? {}).includes("write")) assert.ok(name === "release" || after(name, "release"), name);
  }

  // create-update-manifest rejects anything but the exact release assets
  // before a file reaches the draft release.
  const steps = direct.jobs.release.steps.map((step) => step.run ?? "");
  const gate = steps.findIndex((run) => run.includes("create-update-manifest.mjs"));
  assert.notEqual(gate, -1);
  const sign = steps[gate];
  assert.ok(sign.indexOf(' --detach-sign "$package"') > -1);
  assert.ok(sign.indexOf(' --detach-sign "$package"') < sign.indexOf("create-update-manifest.mjs"));
  assert.ok(sign.indexOf("create-update-manifest.mjs") < sign.indexOf("sha256sum --"));
  assert.ok(sign.indexOf("sha256sum --") < sign.indexOf("--armor --detach-sign release/SHA256SUMS"));
  const stageInstallers = steps.findIndex((run) => run.includes("cp scripts/install-private-ai-proxy.sh scripts/install-private-ai-proxy.ps1 release/"));
  assert.ok(stageInstallers >= 0 && stageInstallers < gate);
  const upload = steps.findIndex((run) => run.includes("gh release upload"));
  assert.ok(gate < upload);
  // Provenance and SBOM attestations exist before any asset is public.
  const attestations = direct.jobs.release.steps.flatMap((step, index) => (step.uses?.startsWith("actions/attest@") ? [{ index, ...step.with }] : []));
  for (const attestation of attestations) assert.ok(gate < attestation.index && attestation.index < upload);
  assert.ok(attestations.some((attestation) => attestation["subject-checksums"] === "release/SHA256SUMS"));
  // The download links join the notes after the assets they link are
  // attached, and before the release is public.
  const notes = steps.findIndex((run) => run.includes("release-notes.mjs"));
  const publish = steps.findIndex((run) => run.includes("--draft=false"));
  const verifyInstallers = steps.findIndex((run) => run.includes('gh release download "$TAG"') && run.includes('git show "$GITHUB_SHA:scripts/$installer" | cmp'));
  assert.ok(upload < verifyInstallers && verifyInstallers < publish);
  assert.ok(upload < notes && notes < publish);

  // The release job attests exactly the SBOMs that verify (which also runs
  // on pull requests) generates, from outside the published directory.
  assert.ok(needs("release").includes("verify"));
  const generate = direct.jobs.verify.steps.find((step) => step.name === "Generate SBOMs").run;
  const generated = [...new Set(generate.match(/[\w-]+\.cdx\.json/g))].sort();
  const uploaded = direct.jobs.verify.steps.find((step) => step.uses?.startsWith("actions/upload-artifact@") && step.with.path.endsWith("/sbom/"));
  const downloaded = direct.jobs.release.steps.find((step) => step.uses?.startsWith("actions/download-artifact@") && step.with.name === uploaded.with.name);
  const attested = attestations.flatMap((attestation) => attestation["sbom-path"] ?? []);
  assert.notEqual(downloaded.with.path, "release");
  assert.deepEqual(attested.map((file) => path.posix.relative(downloaded.with.path, file)).sort(), generated);
  assert.equal(generated.length, 3);
});

test("TestFlight binds the upload to reviewed main and leaves room for the next stable build", async () => {
  const workflow = await readWorkflow("desktop-testflight.yml");
  assert.deepEqual(Object.keys(workflow.on), ["workflow_dispatch"]);
  assert.deepEqual(Object.keys(workflow.jobs), ["candidate", "upload"]);
  assert.equal(workflow.jobs.upload.uses, "./.github/workflows/desktop-mac-app-store.yml");
  const resolve = workflow.jobs.candidate.steps.find((step) => step.id === "resolve");
  const store = await readWorkflow("desktop-mac-app-store.yml");
  const guard = store.jobs.package.steps.find((step) => step.name === "Check TestFlight source before delivery");
  const dir = await mkdtemp(path.join(tmpdir(), "desktop-testflight-"));
  try {
    const output = path.join(dir, "output");
    const sha = "a".repeat(40);
    const repo = "example/repo";
    const env = {
      PATH: process.env.PATH, GITHUB_REPOSITORY: repo, GITHUB_RUN_NUMBER: "2", GITHUB_OUTPUT: output,
      GITHUB_REF: "refs/heads/main", GITHUB_SHA: sha, MAIN_SHA: sha, GITHUB_EVENT_NAME: "workflow_dispatch",
      GITHUB_WORKFLOW_REF: `${repo}/.github/workflows/desktop-testflight.yml@refs/heads/main`,
    };
    const release = { event: "push", conclusion: "success", head_branch: "desktop-v0.3.0-beta.1", run_number: 4 };
    const run = (step, response, overrides = {}) => execFileSync("bash", ["-c", `gh() { echo "$RESPONSE"; }\n${step.run}`], {
      env: { ...env, RESPONSE: response, ...overrides }, stdio: "pipe",
    });
    const candidate = (changes, overrides) => run(resolve, JSON.stringify({ workflow_runs: [{ ...release, ...changes }] }), overrides);
    candidate({});
    assert.equal(await readFile(output, "utf8"), "tag=desktop-v0.3.0-beta.1\nbuild_number=104.2\n");
    assert.throws(() => candidate({}, { MAIN_SHA: "stale" }));
    assert.throws(() => candidate({}, { GITHUB_REF: "refs/heads/topic" }));
    assert.throws(() => candidate({ conclusion: "failure" }));
    assert.throws(() => candidate({ head_branch: "desktop-v0.3.0" }));
    run(guard, sha);
    assert.throws(() => run(guard, "new-main"));
    assert.throws(() => run(guard, sha, { GITHUB_WORKFLOW_REF: "other" }));
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("App Store delivery requires a caller-supplied build number and successful validation", async () => {
  const appStore = await readWorkflow("desktop-mac-app-store.yml");
  const steps = appStore.jobs.package.steps;
  const validate = steps.findIndex((step) => step.run?.includes("altool --validate-app"));
  const uploads = steps.flatMap((step, index) => (step.run?.includes("asc builds upload") ? [index] : []));
  assert.notEqual(validate, -1);
  assert.equal(steps[validate].if, undefined);
  // A direct dispatch cannot supply an upload number.
  assert.equal(uploads.length, 1);
  const upload = steps[uploads[0]];
  assert.equal(upload.if, "inputs.build_number != ''");
  assert.equal(upload.id, "upload");
  assert.doesNotMatch(upload.run, /--wait/);
  assert.match(upload.run, /--version "\$APP_VERSION" --build-number "\$APPLE_APP_STORE_BUILD_NUMBER"/);
  assert.match(upload.run, /printf 'version=%s\\n' "\$APP_VERSION"/);
  assert.match(upload.run, /printf 'build_number=%s\\n' "\$APPLE_APP_STORE_BUILD_NUMBER"/);
  for (const name of ["version", "build_number"]) {
    assert.equal(appStore.jobs.package.outputs[name], `\${{ steps.upload.outputs.${name} }}`);
    assert.equal(appStore.on.workflow_call.outputs[name].value, `\${{ jobs.package.outputs.${name} }}`);
  }
  assert.equal(appStore.on.workflow_dispatch.inputs?.build_number, undefined);
  assert.ok(validate < uploads[0]);
});

test("successful stable uploads call App Store review with the uploaded version and build", async () => {
  const [direct, review] = await Promise.all([
    readWorkflow("desktop-native.yml"),
    readWorkflow("desktop-mac-app-store-review.yml"),
  ]);
  const caller = direct.jobs["mac-app-store-review"];
  assert.deepEqual(caller.needs, ["version", "mac-app-store"]);
  assert.match(caller.if, /needs\.version\.outputs\.channel == 'stable' && needs\.mac-app-store\.result == 'success'/);
  assert.equal(caller.uses, "./.github/workflows/desktop-mac-app-store-review.yml");
  assert.equal(caller.secrets, "inherit");
  assert.deepEqual(caller.with, {
    version: "${{ needs.mac-app-store.outputs.version }}",
    build_number: "${{ needs.mac-app-store.outputs.build_number }}",
    dry_run: false,
  });
  assert.deepEqual(Object.keys(review.on).sort(), ["workflow_call", "workflow_dispatch"]);
  for (const name of ["version", "build_number"]) {
    assert.deepEqual(review.on.workflow_call.inputs[name], { required: true, type: "string" });
  }
  assert.equal(review.on.workflow_call.inputs.dry_run.default, true);
  assert.equal(review.on.workflow_dispatch.inputs.dry_run.default, true);
  assert.deepEqual(Object.keys(review.on.workflow_dispatch.inputs).sort(), ["build_number", "dry_run", "version", "whats_new"]);
  assert.equal(review.on.workflow_dispatch.inputs.whats_new.required, false);
  assert.equal(review.on.workflow_dispatch.inputs.whats_new.type, "string");
  const notes = review.jobs["release-notes"];
  assert.equal(notes.environment, undefined);
  assert.equal(notes.outputs.whats_new, "${{ steps.notes.outputs.whats_new }}");
  assert.equal(notes.steps.find((step) => step.id === "notes").env.REVIEW_WHATS_NEW,
    "${{ github.ref_type != 'tag' && inputs.whats_new || '' }}");
  const job = review.jobs.review;
  assert.equal(job.needs, "release-notes");
  assert.equal(job.if, "${{ !inputs.dry_run || github.event_name != 'workflow_dispatch' || github.ref == 'refs/heads/main' }}");
  assert.equal(job.env.REVIEW_WHATS_NEW, "${{ needs.release-notes.outputs.whats_new }}");
  assert.equal(job.environment, "app-store-review");
  assert.deepEqual(job.permissions, { contents: "read" });
  assert.deepEqual(review.concurrency, {
    group: "desktop-mac-app-store-review",
    "cancel-in-progress": false,
    queue: "max",
  });
  assert.ok(job["timeout-minutes"] > 45);
  const guard = job.steps.find((step) => step.name === "Require main or a stable Desktop release tag on main");
  assert.match(guard.run, /workflow_dispatch && "\$GITHUB_REF" == refs\/heads\/main/);
  assert.match(guard.run, /refs\/tags\/desktop-v\$ASC_REVIEW_VERSION/);
  assert.match(guard.run, /\.github\/workflows\/desktop-release\.yml@\$GITHUB_REF/);
  assert.match(guard.run, /compare\/\$GITHUB_SHA\.\.\.main/);
  const wait = job.steps.find((step) => step.name === "Wait for the uploaded build to become VALID");
  assert.match(wait.run, /asc --read-only builds wait/);
  assert.match(wait.run, /--version "\$ASC_REVIEW_VERSION" --build-number "\$REVIEW_BUILD_NUMBER"/);
  assert.match(wait.run, /--timeout 45m --fail-on-invalid/);
  const workflowText = JSON.stringify(review);
  assert.doesNotMatch(workflowText, /APPLE_API_/);
});

test("App Store review retries skip already submitted builds before staging", async () => {
  const review = await readWorkflow("desktop-mac-app-store-review.yml");
  const steps = review.jobs.review.steps;
  const existing = steps.findIndex((step) => step.id === "existing");
  assert.notEqual(existing, -1);
  for (const name of [
    "Stage the App Store version",
    "Set What's New for every localization",
    "Release automatically after approval",
    "Submit the version for App Review",
  ]) {
    const index = steps.findIndex((step) => step.name === name);
    assert.ok(index > existing, name);
    assert.match(steps[index].if, /steps\.existing\.outputs\.submitted != 'true'/);
  }
  const doctor = steps.find((step) => step.name === "Report App Store review doctor findings");
  assert.match(doctor.if, /inputs\.dry_run \|\| steps\.existing\.outputs\.submitted != 'true'/);
  assert.match(doctor.run, /asc --read-only review doctor/);
  assert.match(doctor.run, /\.blockingChecks\[\]\?/);
  assert.match(doctor.run, /GITHUB_STEP_SUMMARY/);

  const directory = await mkdtemp(path.join(tmpdir(), "app-store-review-"));
  const env = {
    ...process.env,
    PATH: `${directory}${path.delimiter}${process.env.PATH}`,
    ASC_REVIEW_ROOT: directory,
    ASC_REVIEW_APP_ID: "1234567890",
    ASC_REVIEW_VERSION: "0.5.0",
    ASC_REVIEW_BUILD_ID: "168c235e-f446-46fb-93ce-756dc6385675",
    GITHUB_OUTPUT: path.join(directory, "output"),
    GITHUB_STEP_SUMMARY: path.join(directory, "summary"),
    JQ_VERSION_ID: steps[existing].env.JQ_VERSION_ID,
    JQ_DOCTOR: doctor.env.JQ_DOCTOR,
    REVIEW_FIXTURES: reviewFixtureRoot,
  };
  const run = (step, overrides = {}) => execFileSync("bash", ["-c", step.run], {
    env: { ...env, ...overrides }, stdio: "pipe",
  });
  try {
    await writeFile(path.join(directory, "asc"), `#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == --read-only ]]
case "$2 $3" in
  'versions list') cat "$REVIEW_FIXTURES/target-version.json" ;;
  'review status') printf '{"version":{"state":"%s"},"reviewState":"%s"}\\n' "$VERSION_STATE" "$REVIEW_STATE" ;;
  'versions view') printf '{"buildId":"%s"}\\n' "$ATTACHED_BUILD_ID" ;;
  'review doctor')
    if [[ -n "$DOCTOR_FIXTURE" ]]; then
      cat "$DOCTOR_FIXTURE"
    else
      printf '%s\\n' '{"summary":{"blocking":1,"errors":1,"warnings":0},"blockingChecks":[{"id":"review.details.required","severity":"error","message":"Add review contact details."}]}'
    fi
    ;;
  *) exit 1 ;;
esac
`, { mode: 0o700 });

    for (const [versionState, reviewState, submitted] of [
      ["PREPARE_FOR_SUBMISSION", "READY_FOR_REVIEW", false],
      ["PREPARE_FOR_SUBMISSION", "WAITING_FOR_REVIEW", true],
      ["IN_REVIEW", "IN_REVIEW", true],
      ["READY_FOR_DISTRIBUTION", "COMPLETE", true],
    ]) {
      await writeFile(env.GITHUB_OUTPUT, "");
      run(steps[existing], { VERSION_STATE: versionState, REVIEW_STATE: reviewState, ATTACHED_BUILD_ID: env.ASC_REVIEW_BUILD_ID });
      assert.equal(await readFile(env.GITHUB_OUTPUT, "utf8"), submitted ? "submitted=true\n" : "");
    }
    assert.throws(() => run(steps[existing], { VERSION_STATE: "IN_REVIEW", REVIEW_STATE: "IN_REVIEW", ATTACHED_BUILD_ID: "other" }), /with a different build/);

    for (const dryRun of ["true", "false"]) {
      await writeFile(env.GITHUB_STEP_SUMMARY, "");
      const overrides = { ASC_REVIEW_DRY_RUN: dryRun, DOCTOR_FIXTURE: "" };
      if (dryRun === "true") run(doctor, overrides);
      else assert.throws(() => run(doctor, overrides), /reported blockers/);
      assert.match(await readFile(env.GITHUB_STEP_SUMMARY, "utf8"), /\*\*review\.details\.required \(error\)\*\* Add review contact details\./);
    }

    const removedItems = path.join(reviewFixtureRoot, "review-doctor-removed-items.json");
    await writeFile(env.GITHUB_STEP_SUMMARY, "");
    run(doctor, { ASC_REVIEW_DRY_RUN: "false", DOCTOR_FIXTURE: removedItems });
    assert.match(await readFile(env.GITHUB_STEP_SUMMARY, "utf8"), /Create a fresh review submission/);

    const mixedReport = JSON.parse(await readFile(removedItems, "utf8"));
    mixedReport.summary.blocking++;
    mixedReport.summary.errors++;
    mixedReport.blockingChecks.push({ id: "review.details.required", severity: "error" });
    const mixedFixture = path.join(directory, "doctor-mixed.json");
    await writeFile(mixedFixture, JSON.stringify(mixedReport));
    assert.throws(() => run(doctor, { ASC_REVIEW_DRY_RUN: "false", DOCTOR_FIXTURE: mixedFixture }), /reported blockers/);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("App Store staging reuses an editable Mac version and stops for active review", async () => {
  const review = await readWorkflow("desktop-mac-app-store-review.yml");
  const stage = review.jobs.review.steps.find((step) => step.name === "Stage the App Store version");
  const directory = await mkdtemp(path.join(tmpdir(), "app-store-review-"));
  const env = {
    ...process.env,
    PATH: `${directory}${path.delimiter}${process.env.PATH}`,
    ASC_REVIEW_ROOT: directory,
    ASC_REVIEW_APP_ID: "1234567890",
    ASC_REVIEW_VERSION: "0.5.0",
    ASC_REVIEW_BUILD_ID: "168c235e-f446-46fb-93ce-756dc6385675",
    ASC_REVIEW_PREVIOUS_VERSION: "0.4.0",
    GITHUB_STEP_SUMMARY: path.join(directory, "summary"),
    JQ_UNRELEASED_VERSION: stage.env.JQ_UNRELEASED_VERSION,
    REVIEW_FIXTURES: reviewFixtureRoot,
    REVIEW_WHATS_NEW: "A user-visible change.",
  };
  const calls = path.join(directory, "calls");
  const target = path.join(directory, "target-versions.json");
  const versions = path.join(directory, "all-versions.json");
  const { data } = JSON.parse(await readFile(path.join(reviewFixtureRoot, "mac-versions.json"), "utf8"));
  const [draft, live, ios] = data;
  const list = "--read-only versions list --app 1234567890 --platform MAC_OS --paginate --output json";
  const rename = `versions update --version-id ${draft.id} --version 0.5.0 --output json`;
  const stageArgs = "release stage --platform MAC_OS --app 1234567890 --version 0.5.0 " +
    "--build-id 168c235e-f446-46fb-93ce-756dc6385675 --copy-metadata-from 0.4.0";
  const run = async (currentVersions, { dryRun = false, targetVersions = [] } = {}) => {
    await Promise.all([
      writeFile(calls, ""),
      writeFile(env.GITHUB_STEP_SUMMARY, ""),
      writeFile(target, JSON.stringify({ data: targetVersions })),
      writeFile(versions, JSON.stringify({ data: currentVersions })),
    ]);
    execFileSync("bash", ["-c", stage.run], {
      env: { ...env, ASC_REVIEW_DRY_RUN: String(dryRun) }, stdio: "pipe",
    });
  };
  const commands = async () => (await readFile(calls, "utf8")).trim().split("\n");
  try {
    await writeFile(path.join(directory, "asc"), `#!/usr/bin/env bash
set -euo pipefail
printf '%s\\n' "$*" >> "$ASC_REVIEW_ROOT/calls"
case "$*" in
  "${list}") cat "$ASC_REVIEW_ROOT/all-versions.json" ;;
  "${rename}") cat "$REVIEW_FIXTURES/release-type-update.json" ;;
  "${stageArgs} --confirm --output json"|"--read-only ${stageArgs} --dry-run --output json")
    printf '{}\\n' ;;
  *) exit 1 ;;
esac
`, { mode: 0o700 });

    await run(data);
    assert.deepEqual(await commands(), [list, rename, `${stageArgs} --confirm --output json`]);
    assert.match(await readFile(env.GITHUB_STEP_SUMMARY, "utf8"), /Renamed editable Mac App Store version 0\.4\.1 \(DEVELOPER_REJECTED\) to 0\.5\.0/);

    await run(data, { dryRun: true });
    assert.deepEqual(await commands(), [list]);
    assert.match(await readFile(env.GITHUB_STEP_SUMMARY, "utf8"), /Would rename editable Mac App Store version 0\.4\.1/);

    for (const state of ["WAITING_FOR_REVIEW", "IN_REVIEW"]) {
      const active = { ...draft, attributes: { platform: "MAC_OS", versionString: "0.4.1", appStoreState: state } };
      await assert.rejects(run([active, live, ios]), /Cancel its submission in App Store Connect or wait for review to finish, then use Re-run failed jobs/);
      assert.deepEqual(await commands(), [list]);
      assert.match(await readFile(env.GITHUB_STEP_SUMMARY, "utf8"), new RegExp(state));
    }

    const anotherDraft = { ...ios, attributes: { ...ios.attributes, platform: "MAC_OS" } };
    await assert.rejects(run([draft, anotherDraft]), /Expected at most one editable Mac App Store version/);
    assert.deepEqual(await commands(), [list]);

    await run([live, ios], { dryRun: true });
    assert.deepEqual(await commands(), [list, `--read-only ${stageArgs} --dry-run --output json`]);

    const existing = JSON.parse(await readFile(path.join(reviewFixtureRoot, "target-version.json"), "utf8"));
    await run([], { targetVersions: existing.data });
    assert.deepEqual(await commands(), [`${stageArgs} --confirm --output json`]);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
});

test("App Store What's New publishes and previews the notes without the version header", async () => {
  const [version, ...lines] = (await readFile(path.join(repositoryRoot, appStoreReleaseNotes), "utf8")).trimEnd().split("\n");
  assert.match(version, /^\d+\.\d+\.\d+$/);
  const { text, summary } = await readWhatsNew(version);
  assert.equal(text, lines.join("\n"));
  assert.equal(summary, `### Planned What's New for ${version}\n\n${lines.map((line) => `    ${line}\n`).join("")}\n`);
});

test("App Store What's New requires notes for the requested version", async () => {
  await assert.rejects(readWhatsNew("1.0.0", { notes: "0.9.0\nOlder notes\n" }),
    /Update apps\/desktop\/packaging\/app-store\/release_notes\.txt for Mac App Store version 1\.0\.0/);
  await assert.rejects(readWhatsNew("1.0.0", { notes: null }),
    /Update it for Mac App Store version 1\.0\.0/);
});

test("App Store What's New override preserves text and normalizes dispatch separators", async () => {
  for (const [override, expected] of [
    [" \n**Use `pap`**\nKeep $HOME and $(example) literal\n ", "**Use `pap`**\nKeep $HOME and $(example) literal"],
    [" First change\\nSecond change ", "First change\nSecond change"],
    [" First change • Second change ", "First change\nSecond change"],
  ]) {
    assert.equal((await readWhatsNew("9.9.9", { override, notes: null })).text, expected);
  }
});

test("App Store What's New rejects empty notes and enforces the character limit", async () => {
  await assert.rejects(readWhatsNew("1.0.0", { override: " \\n • " }), /What's New must not be empty/);
  await assert.rejects(readWhatsNew("1.0.0", { notes: "1.0.0\n \n" }), /What's New must not be empty/);
  const limit = "a".repeat(4000);
  assert.equal((await readWhatsNew("1.0.0", { notes: `1.0.0\n${limit}\n` })).text, limit);
  await assert.rejects(readWhatsNew("1.0.0", { notes: `1.0.0\n${limit}a\n` }), /4000-character limit/);
});

test("App Store review jq selectors match captured asc response shapes", async () => {
  const review = await readWorkflow("desktop-mac-app-store-review.yml");
  const resolveStep = review.jobs.review.steps.find((step) => step.name === "Resolve the App Store app");
  assert.ok(resolveStep, "missing review resolution step");
  const fixture = (name) => path.join(reviewFixtureRoot, name);
  const jq = (variable, name, { raw = false, args = [] } = {}) => execFileSync(
    "jq",
    ["-e", ...(raw ? ["-r"] : []), ...args, resolveStep.env[variable], fixture(name)],
    { encoding: "utf8" },
  ).trim();

  const buildId = jq("JQ_BUILD_ID", "builds-wait.json", { raw: true, args: ["--arg", "build_number", "120"] });
  assert.equal(buildId, "168c235e-f446-46fb-93ce-756dc6385675");

  const previousVersion = jq("JQ_PREVIOUS_VERSION", "live-versions.json", { raw: true });
  assert.equal(previousVersion, "0.4.0");

  const versionId = jq("JQ_VERSION_ID", "target-version.json", { raw: true });
  assert.equal(versionId, "f42e78ba-3f88-4ff3-b5a4-32b2f77bd9c0");

  assert.equal(jq("JQ_LOCALIZATIONS", "localizations-list.json"), "true");
  assert.equal(jq("JQ_RELEASE_TYPE_UPDATE", "release-type-update.json", {
    args: ["--arg", "version_id", versionId],
  }), "true");
  assert.equal(jq("JQ_RELEASE_TYPE_VERIFY", "release-type-verify.json", {
    args: ["--arg", "version_id", versionId],
  }), "true");
  assert.equal(jq("JQ_DOCTOR", "review-doctor.json"), "true");
});

test("npm publishes the channel wrapper after its platform versions", async () => {
  const [direct, npm] = await Promise.all([
    readWorkflow("desktop-native.yml"),
    readWorkflow("private-ai-proxy-npm.yml"),
  ]);
  const publish = npm.jobs.publish;
  const steps = publish.steps.map((step) => step.name ?? step.uses);
  const index = (name) => {
    const position = steps.indexOf(name);
    assert.notEqual(position, -1, `missing npm publish step ${name}`);
    return position;
  };

  // The wrapper publish and any beta promotion follow every platform publish.
  assert.ok(index("Publish platform versions") < index("Publish wrapper with the channel dist-tag"));
  assert.match(publish.steps[index("Publish wrapper with the channel dist-tag")].run, /--tag "\$DIST_TAG"/);
  // Platform versions of the same package must never take the channel tag.
  assert.match(publish.steps[index("Publish platform versions")].run, /--tag "\$platform_tag"/);
  assert.doesNotMatch(publish.steps[index("Publish platform versions")].run, /--tag "\$DIST_TAG"/);
  const beta = publish.steps[index("Advance beta to the stable wrapper when newer")];
  assert.equal(index(beta.name), steps.length - 1);
  assert.equal(beta.if, "needs.package.outputs.dist_tag == 'latest'");
  assert.match(beta.run, /npm@11\.21\.2 semver@7\.8\.6/);
  assert.match(beta.run, /test "\$\(npm --version\)" = 11\.21\.2/);
  assert.match(beta.run, /npm dist-tag add "private-ai-proxy@\$VERSION" beta/);

  assert.ok(direct.jobs["publish-npm"]["timeout-minutes"] > npm.jobs.package["timeout-minutes"] + publish["timeout-minutes"]);
});

test("release-please drafts and tags the releases the release workflows build", async () => {
  const config = JSON.parse(await readFile(path.join(repositoryRoot, "apps/desktop/release-please-config.json"), "utf8")).packages["apps/desktop"];
  // Tags are <component>-v<version>, drafted for the release job to publish;
  // prereleases are x.y.z-beta.n, the only form the beta channel accepts.
  assert.equal(publishedRelease(`${config.component}-v0.3.0`, false).tag, "desktop-v0.3.0");
  assert.deepEqual([config["include-component-in-tag"], config.draft, config["force-tag-creation"], config.versioning], [true, true, true, "prerelease"]);
  assert.equal(releaseChannel(`0.3.0-${config["prerelease-type"]}`).channel, "beta");
});

test("desktop workflows keep their artifact names", async () => {
  const uploads = [];
  for (const workflow of ["desktop-native.yml", "desktop-package.yml", "desktop-mac-app-store.yml", "private-ai-proxy-npm.yml"]) {
    for (const job of Object.values((await readWorkflow(workflow)).jobs)) {
      uploads.push(...(job.steps ?? []).filter((step) => step.uses?.startsWith("actions/upload-artifact@")).map((step) => step.with.name));
    }
  }
  assert.deepEqual(uploads, [
    "desktop-sbom",
    "desktop-package-${{ matrix.platform }}",
    "private-ai-proxy-mac-app-store-${{ inputs.build_number || format('validate-only-{0}', github.run_number) }}",
    "private-ai-proxy-npm-${{ steps.release.outputs.version }}",
  ]);
});
