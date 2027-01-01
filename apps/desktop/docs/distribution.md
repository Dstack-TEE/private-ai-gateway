# Distribution architecture

The desktop shell selects `DistributionCapabilities` once at compile time and
injects the same policy into every native window. Native commands enforce it too.
The shared local runtime and Agent projector remain independent of the remote
Gateway server. Build and submission instructions live in [Mac App Store](mac-app-store.md).

## Difference matrix

| Area | Direct | Mac App Store | Classification |
| --- | --- | --- | --- |
| macOS Open at login | `SMAppService.mainAppService` | Same | Shared; explicit user action only |
| Windows / Linux Open at login | App's tray startup. On by default once on Windows. | Not a MAS target | Platform difference |
| Start background service at login | systemd user service on Linux, launchd user agent on macOS | Unavailable | Background service startup and crash recovery |
| Minimum macOS | 14.0 | 14.0 | Native Shell requirement |
| Agent discovery, config projection, token issuance / revocation | Shared projector | Same | Shared |
| Home filesystem access | Ordinary Home | NSOpenPanel selection and persistent security-scoped bookmark | Sandbox requirement |
| Agent credentials | Bundled helper / native file reference | Authorized Home token files / native file reference | Sandbox parent boundary |
| Settings and upstream API keys / OAuth secrets | `config.toml` and owner-only `credentials.toml` in `~/.config/private-ai-proxy` ([Settings files](configuration.md)) | Same files, in the app container's `Config` subdirectory: the sandbox cannot write `~/.config` | Shared; never projected into Home |
| App update | Native Shell host with signed update packages | App Store | Channel requirement |
| CLI registration | Available | Disabled | No shared-location code installation in MAS |
| OAuth, manual key entry, account balance | Available | Available | Shared |
| Provider billing from balance | Available | Available when the provider returns `canTopUp` and a scoped account slug | Shared external cloud-account action |
| Account / Get API key web portals | Available | Hidden and native commands denied pending neutral destinations | Free companion review policy |
| Backend after GUI exit | Existing persistent service | Stops on GUI exit, including parent loss | MAS lifecycle requirement |
| Packaging | Platform packages and updater artifacts | App and signed pkg, provisioning profile | Channel requirement |

Capabilities describe only channel policy: `nativeUpdates`, `cliRegistration`,
`accountPortalLinks`, and `sandboxHomeAccess`. Autostart backend,
helper paths, and signing mechanics are not capabilities. Platform/feature guards
remain at native API and process boundaries, not throughout product components.

## Release orchestration

Versions, changelog and tags come from
[release-please](https://github.com/googleapis/release-please)
(`release-please-config.json`, `.release-please-manifest.json`). On every push
to `main` that touches `apps/desktop`, `Desktop release PR` keeps a release PR
open. The PR carries the next version in `package.json`,
`src-tauri/tauri.conf.json`, the workspace `Cargo.toml` (every crate inherits
its `version`) and `Cargo.lock`, plus the new `CHANGELOG.md` section built from
Conventional Commit titles.
After the [pre-tag live E2E gate](#pre-tag-live-e2e-gate) passes, merging the
PR tags the merge commit `desktop-v<version>` and creates a draft GitHub
release with that changelog section as its notes.

- **Beta** is the default: versions go `x.y.z-beta.1`, `-beta.2`, and so on
  (release-please `versioning: prerelease`). After a stable release, a `fix`
  proposes `x.y.(z+1)-beta.1` and a `feat` proposes `x.(y+1).0-beta.1`. A
  `feat` on a patch-level beta moves to the next minor version but keeps the
  beta number: `0.2.1-beta.3` becomes `0.3.0-beta.3`. That is release-please's
  prerelease strategy, not a skipped release. Follow the
  [beta release steps](#releasing-a-beta) before merging its release PR.
- **Stable**: the prerelease strategy only ever proposes another beta, so
  going from `<version>-beta.N` to `<version>` needs a commit on `main` whose
  message has the footer `Release-As: <version>`
  ([release-please: Release-As](https://github.com/googleapis/release-please#how-do-i-change-the-version-number)).
  An empty commit, as in the release-please README example, pushes nothing
  under `apps/desktop/`, so run `Desktop release PR` from the Actions tab
  (`workflow_dispatch`) afterwards. The next release PR then proposes `<version>`.
  A pull request cannot carry an empty commit: GitHub's rebase merge drops it
  and marks the pull request merged with `main` unchanged. Through a pull
  request, put the footer in the squash commit message of a real change.
  Afterwards, betas continue from the next version. The
  [Release runbook](#release-runbook) lists every step.
- **Correcting the changelog**: edit the merged PR's body with a
  `BEGIN_COMMIT_OVERRIDE` … `END_COMMIT_OVERRIDE` block
  ([release-please: overriding release PR messages](https://github.com/googleapis/release-please#how-can-i-fix-release-notes)),
  for example to list a `refactor` PR's user-visible fixes. release-please uses
  the text after the first occurrence of the start marker in the body, so do
  not mention the marker anywhere else in the PR description, and separate
  entries with blank lines. Then run `Desktop release PR` manually to refresh
  the release PR.
- **Shared crates**: release-please assigns a commit to Private AI Proxy only
  if it changes a file under `apps/desktop/`
  ([commit splitting](https://github.com/googleapis/release-please/blob/v17.11.2/src/util/commit-split.ts)),
  and it has no option to add other paths. A commit that changes only
  `crates/aci-protocol` or `crates/aci-verify` therefore never reaches the
  Private AI Proxy changelog or version, even when run manually. When such a
  change affects Private AI Proxy, include a change under `apps/desktop/` in
  the same commit, or follow it with an empty commit whose Conventional Commit
  title describes the user-visible change (release-please counts an empty commit for
  every package), then run `Desktop release PR` manually.

The tag starts `Desktop release` (`desktop-release.yml`), which runs only for
release tags and calls `Desktop Native Shell` (`desktop-native.yml`) at the tagged
commit. The tag must match the committed version and be contained in `main`.
The run verifies and builds all six targets. For a stable version it also calls
`Desktop Mac App Store` in parallel to sign, validate and upload the App Store
build. A successful upload starts `Desktop Mac App Store Review`, which waits
for that build to become `VALID` and stages the release. If the requested version
is missing, staging reuses any editable Mac App Store version by renaming it.
If another version is waiting for review or in review, cancel its submission in
App Store Connect or wait for review to finish, then select **Re-run failed jobs**.
The workflow requires strict validation before submitting, including when it
needs a fresh submission because every item in the previous completed submission
was removed. Apple publishes the stable version after approval. See the
[Mac App Store runbook](mac-app-store.md#submit-and-rollback) for dry runs and recovery.

The stable App Store build's CFBundleVersion is `100 + <Desktop release run number>`.
A Mac app's build number must increase with every upload, across versions, and
is at most three integers and 18 characters
([TN2420](https://developer.apple.com/library/archive/technotes/tn2420/_index.html)).
The run number increases only on release tags, and a re-run keeps it. Beta
tags use a run number but upload nothing. The offset starts above the hand-numbered builds 1–17, as Xcode Cloud's
[next build number](https://developer.apple.com/documentation/xcode/setting-the-next-build-number-for-xcode-cloud-builds)
does for existing Mac apps.

Once every package and, for a stable release, the App Store upload have
succeeded, the Direct release proceeds:

1. attaches the signed packages, the tagged CLI install scripts, `latest.json`,
   `SHA256SUMS` and `SHA256SUMS.asc` to the draft. It downloads the attached
   scripts and compares them byte for byte with the tagged source.
   Every file in `SHA256SUMS` gets a signed SLSA build provenance attestation
   (`gh attestation verify <file> --repo Dstack-TEE/private-ai-gateway`).
   `SHA256SUMS.asc` is the OpenPGP signature on the checksum list and has no
   provenance attestation of its own.
   Each package also gets CycloneDX SBOM attestations (add
   `--predicate-type https://cyclonedx.org/bom`): every package for the CLI
   crates and the web UI renderer's runtime npm dependencies, which the CLI
   service embeds, and each desktop package for the desktop shell crate too.
   The renderer SBOM omits devDependencies, such as the build-time CSS
   tooling. The verify job generates the SBOMs on every run; they are not
   release assets;
2. publishes it (stable releases become Latest);
3. advances the authoritative updater feeds on the package host and verifies
   each uploaded version through the public endpoint. Stable releases then run
   the upload-only bridge for the legacy GitHub stable feed as a separate
   `legacy-feed-bridge` job. A bridge failure leaves the R2 feeds published and
   does not block `publish-npm`. After a transient R2 failure, use **Re-run
   failed jobs**. For manual recovery, dispatch `desktop-update-feed.yml` with
   `mode=r2` first, wait for it to succeed, then dispatch it again with
   `mode=bridge`. A bridge-only failure can be rerun from that job. Dispatching
   `desktop-update-feed.yml` separately leaves `publish-npm` skipped in the
   release run. In that case also dispatch `private-ai-proxy-npm.yml` on the
   tag with `release_tag` set to the tag and `publish` enabled;
4. dispatches the dedicated npm publisher at the release tag and waits for it.
   npm checks the top-level workflow identity for OIDC trusted publishing.

A MAS failure therefore cannot leave a newly public Direct release. A later
Direct failure can leave only an uploaded, unsubmitted App Store build. To
recover, use **Re-run failed jobs** on the tag's `Desktop release` run, never
**Re-run all jobs**, which would upload the same App Store build number again
([Mac App Store](mac-app-store.md#build-and-signing-prerequisites)). Windows
Authenticode remains optional and does not block the release.

### Live end-to-end test

`Desktop live E2E` (`desktop-e2e.yml`) installs a Linux x64 desktop
package in a fresh `ubuntu:24.04` container and, for Claude Code, Codex,
DeepSeek Harness, OpenCode, Pi, Oh My Pi, OpenClaw and Hermes, checks a real reply through the
live RedPill service, its verified usage record, restoration on disconnect and
token revocation, then fail-closed behavior and restoration on stop
([E2E harness](../e2e/README.md)). A second job repeats the OpenCode checks
with OpenCode 2. Nightly and manual runs on `main` without a tag build
the current Linux, macOS and Windows packages. The live agent jobs use the
same-run Linux x64 desktop DEB. The no-tag run also reports Homebrew, hosted
installer and npm rows as `published stable <version> channel check` jobs.
A `tag` dispatch pins published rows to that release where the channel
supports it. The `desktop-e2e` environment supplies the live key only on
`main`. Agent versions default to `latest` in `e2e/versions.env`;
the harness resolves and reports exact releases before installing them.
The systemd package, hosted shell script, npm and Windows NSIS rows upgrade
from the latest older stable release by default. They verify the running
version, login startup, settings and uninstall restoration. The Fedora 41
row covers local-file DNF upgrades. For a signed release tag, the Fedora 43
row runs the 0.11.1 updater's `rpm -U` command without pre-importing the
release key. Stock RPM must warn `NOKEY` and succeed. With signature
enforcement enabled, RPM must reject the upgrade until the key is imported.
The DMG rows cover a clean install, and the NSH host’s in-app download and signature
checks remain manual.

To check relaunch, start the build under test and use **Restart to Update**
to install a newer signed build. The running version chooses the restart path.
Also replace the package while the desktop is open and choose **Restart App**.
For both paths, confirm the new desktop and service start automatically,
the window is reachable, and the profile and settings are retained.

### Release GitHub App

Workflows never start from events that `GITHUB_TOKEN` creates. `Desktop release
PR` therefore acts as a GitHub App, so its release PR runs CI and its tag starts
the release build. The Homebrew tap's `update.yml`
([`Dstack-TEE/homebrew-private-ai`](https://github.com/Dstack-TEE/homebrew-private-ai))
uses the same App, so its update pull requests run the tap's tests. Until both
settings below exist, the workflow fails with a message naming them.

1. Create a GitHub App owned by the Dstack-TEE organization. Disable its
   webhook. It needs these repository permissions, with nothing else beyond the
   mandatory Metadata read:
   - Contents: read and write (release commits, tags, draft releases);
   - Pull requests: read and write (the release PR);
   - Issues: read and write (release PR labels).
2. Install it only on `Dstack-TEE/private-ai-gateway` and
   `Dstack-TEE/homebrew-private-ai`.
3. In the `desktop-release` environment, store the App's client ID as the
   variable `DESKTOP_RELEASE_APP_CLIENT_ID` and a private key (the whole `.pem`)
   as the secret `DESKTOP_RELEASE_APP_PRIVATE_KEY`. Keep the environment's
   deployment rules to `main` and `desktop-v*`, so other branches cannot mint
   the token. The tap stores the same variable and secret at repository level.

To rotate the key:

1. Generate a new private key in the App settings.
2. Replace the secret here and in the tap.
3. Confirm the next `Desktop release PR` run and a manual run of the tap's
   `update.yml` succeed.
4. Delete the old key in the App settings.

Installation tokens last one hour and are minted per run, so nothing else
expires.

### Release runbook

In these steps, `<version>` is the stable version being released,
`<previous>` the stable version before it, `<latest-beta>` the newest beta
version, and `<next-patch>` the patch version after `<version>`.

#### Checking and restoring the package-host feeds

The **Resolve the published stable desktop release** job in the nightly
**Desktop live E2E** workflow checks both `latest.json` and `latest-version`
on each channel. The stable files must match the latest published stable
desktop release. The beta files must be at least as new as the greater of the
latest stable and beta releases, by version. A missing, malformed, or stale
file fails the job. Restoring older feed files during a rollback also triggers
the check while the newer release remains published.

To restore a missing `latest-version` file, dispatch **Publish desktop update
feed** (`desktop-update-feed.yml`) from `main` in `r2` mode with the published
tag currently promoted on that channel. After it succeeds, verify that
`desktop/<channel>/latest-version` matches the channel's `latest.json` version
and carries `Cache-Control: no-cache`.

#### Pre-tag live E2E gate

Run the full [live E2E candidate gate](#live-end-to-end-test) on the current
`main` HEAD as the first step for every beta and stable release. Leave
`tag`, `matrix` and `skip_request` at their defaults:

```sh
gh workflow run desktop-e2e.yml --ref main
```

Set `run_id` to the dispatch's run ID and check **Release gate**:

```sh
gh run watch "$run_id"
gh run view "$run_id" --json jobs --jq '.jobs[] | select(.name == "Release gate") | .conclusion'
```

Require `success` before creating any `desktop-v*` tag or merging a release
PR that creates one. The gate requires successful same-run package builds, both live
agent jobs, Linux systemd installs, macOS DMG installs, Windows NSIS installs
and the Windows script rows. Record the run and its head SHA. Run the gate again if
`main` advances before the release PR is merged.

The nightly and manual no-tag runs report independently failing published
channels under `published stable <version> channel check`. Read **Release
gate** for the candidate verdict and the channel jobs for the published
version's results. Check the upgrade logs for the previous stable version.
The pre-tag RPM jobs use DNF because same-run packages are unsigned. The
signed Fedora 43 check runs after tagging. It verifies that stock `rpm -U`
warns and upgrades, and that signature enforcement rejects the upgrade
until the documented one-time key import. Both variants finish the
upgraded lifecycle. Main runs share one concurrency group, so wait for your
queued run to start before dispatching another.

#### Confirming published artifacts

Wait for `Desktop release` to succeed and for the exact npm tarball URLs to
return HTTP 200. Registry metadata from `npm view` can appear before the
tarballs are fetchable. For the Linux x64 npm row, check both the wrapper
(`https://registry.npmjs.org/private-ai-proxy/-/private-ai-proxy-<version>.tgz`)
and the payload (`https://registry.npmjs.org/private-ai-proxy/-/private-ai-proxy-<version>-linux-x64.tgz`).
The row waits up to ten minutes per version for these URLs, including when
installing the previous stable version before an upgrade.

Compare the tag commit with the pre-tag run's head SHA. The release
PR should add only the expected version and changelog changes. The release
workflow builds and signs packages from the tagged source. Verify the
published files against the signed checksum manifest and check the provenance
of each file in that manifest against the tag.
[Package verification instructions](../../../docs/private-ai-proxy-install.md#verify-linux-packages)

Set `tag` to the published desktop tag and `file` to the local path of a
downloaded artifact:

```sh
gh attestation verify "$file" --repo Dstack-TEE/private-ai-gateway --source-ref "refs/tags/$tag"
gh workflow run desktop-e2e.yml --ref main -f tag="$tag" -f skip_request=true
gh run watch --exit-status   # choose the published-artifact confirmation run
```

The tagged dispatch confirms that the published installers can be used.
The pre-tag run supplies the live release evidence. Hosted installer and
npm rows test the exact tagged version. Homebrew runs for stable tags
once the tap carries the requested version. Check the annotations for
Homebrew skips on betas or while the tap update is pending.

#### Releasing a beta

1. Run the [pre-tag live E2E gate](#pre-tag-live-e2e-gate) on `main`.
2. Review and merge the beta PR from `Desktop release PR`. release-please
   creates the beta tag and starts `Desktop release`.
3. [Confirm the published artifacts](#confirming-published-artifacts).

#### Promoting a beta to stable

release-please does not aggregate prereleases: the stable section it writes
lists only the commits since the last beta, so curate the notes before merging.

1. Run the [pre-tag live E2E gate](#pre-tag-live-e2e-gate) on `main`.
2. Check the App Store path: `gh workflow run desktop-mac-app-store.yml --ref main`.
   A manual run packages, signs and validates the App Store build without
   uploading it ([Mac App Store](mac-app-store.md#build-and-signing-prerequisites)).
   Use the separate [TestFlight candidate](mac-app-store.md#testflight-candidate)
   workflow on the reviewed main commit for signed Mac testing. Complete the
   [signed Mac and TestFlight gates](mac-app-store.md#signed-mac-and-testflight-gates)
   before merging the stable release PR.
3. Push an empty commit with the stable version in a `Release-As` footer, then
   run `Desktop release PR`, because an empty commit does not match its path
   filter:

   ```sh
   git switch main && git pull --ff-only
   git commit --allow-empty -m "chore(desktop): release <version>" -m "Release-As: <version>"
   git push origin main
   gh workflow run desktop-release-please.yml --ref main
   ```

   For a PR-based promotion, squash-merge a PR that touches `apps/desktop` with `gh pr merge <number> --squash --body 'Release-As: <version>'`, then dispatch `Desktop release PR` if needed.

4. Curate the release PR (`gh pr list --label "autorelease: pending"`) using the
   previous stable release (`gh release view desktop-v<previous>`) or its
   `CHANGELOG.md` entry as the template. Use the beta entries to cover the
   changes since that stable release.
   - Keep the PR header and footer. Make the `## [<version>]` heading link compare
     from the previous stable tag, then write
     `This release covers every change since <previous>, including <betas>.`
     Follow with `⚠ BREAKING CHANGES` (if any), `Upgrade notes`, `Features`, and
     `Bug Fixes` as level-three headings. Use `* **scope:** text ([sha](url))`
     for each entry, combine commit links for the same change, and omit
     test-only and docs-only commits.
     The release job adds download links and integrity details. Update the body with
     `gh pr edit <number> --body-file notes.md`;
   - commit the same heading and sections to the top of `apps/desktop/CHANGELOG.md` on
     its branch, `release-please--branches--main--components--desktop`;
   - on that branch, write the [Mac App Store What's New](mac-app-store.md#submit-and-rollback)
     in `apps/desktop/packaging/app-store/release_notes.txt`. Put the version on
     the first line, then one plain, user-facing sentence per line for changes
     relevant to Mac App Store users.

   When `Desktop release PR` refreshes the PR, release-please rewrites the body
   and force-updates the release branch from `main`, dropping manual commits.
   After a rerun that refreshes the PR, redo the curated PR body,
   `CHANGELOG.md`, and `release_notes.txt` edits.
5. Save both update feeds, which [stopping a bad stable
   release](#stopping-a-bad-stable-release) restores, then merge the PR:

   ```sh
   pkg=$(cat apps/desktop/packaging/linux-repository-url.txt)
   mkdir -p feeds/stable feeds/beta
   curl -fsSL "$pkg/desktop/stable/latest.json" -o feeds/stable/latest.json
   curl -fsSL "$pkg/desktop/stable/latest-version" -o feeds/stable/latest-version
   curl -fsSL "$pkg/desktop/beta/latest.json" -o feeds/beta/latest.json
   curl -fsSL "$pkg/desktop/beta/latest-version" -o feeds/beta/latest-version
   curl -fsSL https://github.com/Dstack-TEE/private-ai-gateway/releases/download/desktop-updates-stable/latest.json \
     -o feeds/legacy-stable.json
   ```

6. If the tag's `Desktop release` run fails, use only **Re-run failed jobs**,
   never **Re-run all jobs**, which would upload the App Store build number
   again. Check the `Desktop Mac App Store Review` summary for processing or
   submission blockers. See [Submit and rollback](mac-app-store.md#submit-and-rollback)
   for manual recovery with the uploaded build. If stale notes caused the tag
   run to fail, **Re-run failed jobs** still reads the tag commit, so recover
   by dispatching `Desktop Mac App Store Review` from `main` with `whats_new`
   set or with `release_notes.txt` fixed on `main`.
7. [Confirm the published artifacts](#confirming-published-artifacts).
8. After the release:
   - verify that the automatic submission reached App Review in App Store
     Connect and track Apple's approval;
   - run the tap's `update.yml`
     (`gh workflow run update.yml --repo Dstack-TEE/homebrew-private-ai`) or
     wait for its daily schedule, then merge its `private-ai-proxy <version>` pull
     request;
   - if the release workflow lacks `WINGET_TOKEN`, submit WinGet manually with
     [`apps/desktop/scripts/submit-release.sh winget desktop-v<version> --submit`](#run-winget-or-aur-submission-manually).
     For each WinGet package with an open PR for any version, wait for it to
     merge before submitting the newer version;
   - add the release to the [docs.redpill.ai changelog](https://docs.redpill.ai/changelog)
     in `redpill-ai/redpill-docs` (`changelog.mdx`), using the previous Private AI
     Proxy release entry as the template.

   The npm workflow advances `beta` to the stable wrapper when it is newer
   ([Dist-tags](../npm/README.md#dist-tags-and-version-ranges)).

#### If the App Store job fails on the tag

The release job needs the App Store job, so nothing is published: the draft
release, the feeds and npm are unchanged.

- Check App Store Connect for the run's build number, including pending uploads:
  a processing failure or timeout can follow successful delivery.
- If no upload was accepted and the cause is outside the tagged commit (a
  secret, certificate, profile or App Store Connect agreement, or the runner),
  fix it and **Re-run failed jobs**. The build number was never uploaded, so
  the App Store job can use it again.
- Otherwise, or if App Store Connect already lists the build or a pending
  upload, keep the notes, delete the draft release and its tag, land the fix on `main` and release
  `<next-patch>` with the steps above. release-please has already recorded
  `<version>` on `main` and does not tag it again. Its empty commit needs the
  footer `Release-As: <next-patch>`; without it, prerelease versioning proposes
  `<next-patch>-beta.1`.

  ```sh
  gh release view desktop-v<version> --json body --jq .body > notes.md
  gh release delete desktop-v<version> --cleanup-tag --yes
  ```

#### Stopping a bad stable release

A stable release can advance both `latest.json` and `latest-version` in each
update feed.

1. Stop any in-flight promotion of the bad release before restoring the saved
   feeds. Clients that already installed the release will keep it until a
   newer version is available. With the package bucket endpoint, bucket name
   and write credentials used by the `desktop-release` environment, restore
   the package-host objects with revalidation enabled:

   ```sh
   export AWS_DEFAULT_REGION=auto
   export AWS_REQUEST_CHECKSUM_CALCULATION=when_required AWS_RESPONSE_CHECKSUM_VALIDATION=when_required
   for channel in stable beta; do
     aws --endpoint-url "$PKG_REPO_R2_ENDPOINT" s3 cp "feeds/$channel/latest.json" \
       "s3://$PKG_REPO_R2_BUCKET/desktop/$channel/latest.json" --cache-control no-cache --content-type application/json
     aws --endpoint-url "$PKG_REPO_R2_ENDPOINT" s3 cp "feeds/$channel/latest-version" \
       "s3://$PKG_REPO_R2_BUCKET/desktop/$channel/latest-version" --cache-control no-cache --content-type text/plain
   done
   ```

   Restore the legacy stable feed with an asset upload only after confirming
   it is still a published, mutable release. Stage the backup under the
   original filename:

   ```sh
   if [ "$(gh api repos/Dstack-TEE/private-ai-gateway/releases/tags/desktop-updates-stable \
       --jq '.draft == false and .immutable == false')" = true ]; then
     mkdir -p feeds/legacy-stable
     cp feeds/legacy-stable.json feeds/legacy-stable/latest.json
     gh release upload desktop-updates-stable feeds/legacy-stable/latest.json --clobber
   else
     echo "Legacy stable feed is unavailable for rollback" >&2
   fi
   ```

   If the saved copies are unavailable, download `latest.json` from the release
   each feed previously referenced. Compare the previous stable release with
   the latest beta by version to find which one the beta feed carried.
   Find the latest beta tag with:

   ```sh
   gh release list --exclude-drafts --json tagName,isPrerelease \
     --jq '[.[] | select(.isPrerelease and (.tagName | startswith("desktop-v")))][0].tagName'
   ```

   If a `latest-version` file is missing from the saved copy, create it from
   the same channel's restored manifest with
   `jq -r .version "feeds/$channel/latest.json" > "feeds/$channel/latest-version"`.

2. Make the previous stable release Latest again:
   `gh release edit desktop-v<previous> --latest`.
3. From a maintainer's npm login, move the npm tags back:
   `npm dist-tag add private-ai-proxy@<previous> latest`. If `beta` was moved to
   `<version>`, move it back with
   `npm dist-tag add private-ai-proxy@<latest-beta> beta`.
4. Do not merge the tap's `private-ai-proxy <version>` pull request
   (`gh pr close <number> --repo Dstack-TEE/homebrew-private-ai`); if it is
   already merged, revert it
   (`gh pr revert <number> --repo Dstack-TEE/homebrew-private-ai`) and merge
   the revert. The tap reads the stable feed, so it then proposes nothing
   newer. Withdraw the App Store submission if it is in review
   ([Submit and rollback](mac-app-store.md#submit-and-rollback)).
5. Ship the fix as `<next-patch>` with the promotion steps above.

## WinGet

[Submit WinGet manifests](../../../.github/workflows/desktop-winget.yml) runs
after stable desktop releases. It derives the package identifiers from the
Tauri publisher and product name and uses the released x64 and ARM64 NSIS
installers and CLI ZIPs. The portable manifest adds the CLI directory to PATH,
where the ZIP supplies `private-ai-proxy`, `pap`, and `aci` alongside the
service and helper executables. The desktop Cargo workspace links the
MSVC CRT statically. Windows packaging checks the CLI ZIP and the installed NSIS
payload for Redistributable DLL imports. The Windows npm packages repack the
same verified CLI binaries.

The NSIS post-install hook gives CLI registration 30 seconds to complete. It
suppresses Windows loader dialogs and releases the startup lock before finishing
the installation. If registration fails, the installer details show how to
retry with `private-ai-proxy cli install` from the installed executable.

WinGet packaging requires the release assets `SHA256SUMS` and
`SHA256SUMS.asc`. It verifies the OpenPGP signature before checking the
Windows installers and CLI ZIPs.

The maintainer creates an organization-owned fork of
[`microsoft/winget-pkgs`](https://github.com/microsoft/winget-pkgs). Set
`WINGET_FORK_OWNER` to that organization and `WINGET_TOKEN` to a classic PAT
with `public_repo` and write access to the fork. Set both in the
`desktop-release` environment. The workflow logs a skip when either is absent.
Before Komac validation, the workflow and manual command check for open PRs
in `microsoft/winget-pkgs` for each package identifier. An open PR for any
version skips that package and logs the PR URL. The other package can still
proceed. Dry runs report the same skips. If the lookup fails, the command
fails before submitting either package.

The workflow uses Komac to validate eligible manifests and opens one pull
request per package using GitHub’s
[documented `head` and `head_repo` fields](https://docs.github.com/en/rest/pulls/pulls#create-a-pull-request).
GitHub syncs the fork when needed, then creates the submission branch on the
server at the upstream commit before the workflow pushes the new manifest.
Commits use the authenticated maintainer's GitHub identity. Microsoft
maintainers review each submission.

### Run WinGet or AUR submission manually

From the repository root, use Docker with Linux x86-64 container support and
an authenticated GitHub CLI. The operator command runs the same generation,
validation and publication steps as the release workflows. It accepts
published stable tags of the form `desktop-vX.Y.Z`. The default is a dry run
that verifies the packages and prints the destination branches. A read-only
GitHub token is sufficient for previewing a release.

Run the first WinGet dry run after `desktop-v0.12.0` is published with
signed checksums.

```sh
GH_TOKEN="$(gh auth token)" apps/desktop/scripts/submit-release.sh winget desktop-v0.12.0
```

After reviewing the preview, append `--submit` to publish. For WinGet, use a
token with `public_repo` and write access to the organization fork.
`WINGET_FORK_OWNER` overrides the built-in organization used for manual runs.
To read the release with a separate token, set `GH_TOKEN` for read access and
`WINGET_TOKEN` for submission, as CI does.

Keep an open first (`New-Package`) submission in the moderator queue. Once it
merges, submit later versions as update PRs. Replace a first submission only
if it failed validation or moderators ask. Keep each PR to one package version.
The CLA bot may prompt again on each new PR. The submitting maintainer should
follow the bot's instructions from their own account, including posting the
requested `agree` comment. [WinGet first-time contributor checklist](https://github.com/microsoft/winget-pkgs/blob/master/doc/FirstContribution.md)

For AUR, set `AUR_SSH_KEY_FILE` to a readable, unencrypted SSH private key
authorized to publish both packages. Docker receives the key on standard
input and stores it on an in-memory filesystem. Set `tag` to a published
stable release with signed Arch packages. Preview the release first.
The example uses the key at `~/.ssh/aur`.

```sh
GH_TOKEN="$(gh auth token)" apps/desktop/scripts/submit-release.sh aur "$tag"
GH_TOKEN="$(gh auth token)" AUR_SSH_KEY_FILE="$HOME/.ssh/aur" \
  apps/desktop/scripts/submit-release.sh aur "$tag" --submit
```

AUR starts at package release `1`. For a packaging revision of the same
desktop version, pass `--pkgrel N` with the next release number. In CI,
the `desktop-release` environment supplies the key via `AUR_SSH_PRIVATE_KEY`.

## Updates by installation

Direct installations with an in-app updater follow the saved update channel (the desktop app's
**Update channel** toggle, or `pap settings set update-channel beta|stable`); without a saved
choice it follows the channel of the running build. Each client reads one
static Tauri manifest at `https://pkg.redpill.ai/desktop/<channel>/latest.json`. Stable releases
are published to both feeds (as electron-builder's
`generateUpdatesFilesForAllChannels` does), so beta users also receive a stable
release that is newer than the latest beta. The stable feed never carries a
beta. A feed only advances to a newer SemVer version, and switching channels
never downgrades: a beta build stays installed until the new channel has a newer
release.

The feed files are stored in R2 with `Cache-Control: no-cache` so readers
revalidate them. `latest.json` lists every platform under Tauri's `<os>-<arch>`
and `<os>-<arch>-<installer>` keys. Its `version` must belong to the feed.
Versioned GitHub releases still host the packages, signed with the updater
key and verified before installation.

The legacy GitHub `desktop-updates-stable` release is an upload-only bridge
for older stable-channel clients. The release workflow runs the authoritative
R2 `update-feed` job first, then runs the separate `legacy-feed-bridge` job for
stable releases. That job checks that the bridge release is published and
mutable, uploads the manifest and polls the public download URL every five
seconds for up to 150 seconds to verify its served version. It retries stale
or missing responses, HTTP 5xx, and network failures. A locked bridge
therefore cannot block an R2 release or npm publishing. Editing that release
can make it immutable. The legacy `desktop-updates-beta` release is immutable
and frozen. Beta-channel builds up through 0.13.0-beta.1 must update manually
or switch to the stable channel and wait for a stable version newer than their
installed build.

The desktop app checks every six hours, after a failed check with backoff from
one minute, and when **Check for Updates** in Settings > About (or the macOS
menu bar) is chosen. A check downloads and verifies a newer release in the
background, showing its progress; the download has no total deadline, only
the feed request does, but it fails after 30 seconds without data. The
verified release stays prepared until it installs, a newer release replaces
it, the feed stops offering it, or the update channel changes: a failed check,
a failed download and a failed or cancelled installation keep it. **Restart to
Update** installs the prepared release without checking the feed first, as
Squirrel's `quitAndInstall` does, once it confirms that the release came from
the saved channel. Once shown, it stays clickable: a check, even one
downloading a newer release, runs beside the prepared release (VS Code's
`Ready` state), and only a channel change or the installation itself replaces
the button with status text, after the user confirms. It installs only the
version the user confirmed: when a newer release replaced it meanwhile, it
keeps the newer one and asks again. When an installation finds that the
release cannot be installed, the button disappears and an alert says why. Focusing the
window does not check again; the six-hour checks and Check for Updates do.

The verified package is staged in the app data directory's `updates` folder,
as Ollama stages its download, with the release metadata beside it. A later
launch restores it through the updater's `restore_update`, which requires the
signature to name the release's version. Every installation verifies the
staged package against its signature again first, and a package that fails is
removed and downloaded again. While an update is ready, the tray (the menu bar
on macOS) also offers **Restart to Update**, and one notification announces
each version, when notifications are on and the app is in the background.
**What's new** opens the release's GitHub page; the feed's own notes are not
signed, so the app does not show them.

Only Stop Background Service and Quit installs a ready update as the app quits, as
Squirrel, Sparkle and VS Code install at quit: it has already stopped the
background service, so nothing is interrupted, and the app stays closed (the
Windows installer runs without `/R`). The install reads the update channel
from `config.toml`, since the service is stopped. Plain Quit leaves the
background service running, so it skips the install and keeps the update for
later. Like Sparkle, which installs at quit only an update that needs no
authorization, the app also skips it when installing would ask for a
password: DEB and RPM packages, whose installer uses pkexec, and a macOS app
in a folder the user cannot write to.

The CLI install scripts discover versions from
`https://pkg.redpill.ai/desktop/<channel>/latest-version` and download from
the selected version's `desktop-v` release on GitHub.

Only a manifest with every desktop target advances a feed.

On Windows, silent setup (`/S`), a passive upgrade to a newer version (`/P`),
and the interactive **Do not uninstall** option update in place. If the installed
release supports upgrade resume, setup restarts a running backend with its
saved session. **Uninstall before installing** and a same-version passive
reinstall run the old uninstaller first, which stops the service and restores
agent settings.

| Installation | Update key or source | How it updates | Backend and restart |
| --- | --- | --- | --- |
| macOS DMG app | `darwin-<arch>` (`.app.tar.gz`) | In-app: the NSH updater replaces the app bundle | The owned backend is stopped first. The relaunched app starts the new backend using the same LaunchAgent when enabled |
| Windows desktop via WinGet | WinGet or the signed NSIS updater | Upgrade with WinGet or in the desktop app | Close the desktop window for package manager upgrades. On supported installs, the setup restarts a running backend and resumes protection. A stopped backend stays stopped |
| Windows CLI via WinGet | WinGet stable package | `pap update` prints the WinGet upgrade command | Existing processes must close before upgrading |
| Windows NSIS (current user) | `windows-<arch>` (the updater falls back from `windows-<arch>-nsis`) | Run the signed setup manually, or update in-app with `/P /UPDATE /R` | In-place manual setup restarts a running backend on supported installs. In-app updates stop the owned backend first and relaunch the app to resume protection. If an in-app installer check fails before file replacement, it relaunches the installed app |
| Linux DEB or RPM with a repository | Stable and beta repositories. Automatic setup for APT and DNF unless opted out. Manual setup for Zypper. | `pap update` and Settings > About show the APT, DNF, or Zypper upgrade command | The upgrade queues a graceful restart for a running systemd user service |
| Linux desktop DEB without its repository | `linux-<arch>-deb` | In-app: `pkexec dpkg -i` (then zenity/kdialog with `sudo -S`, then `sudo`) | The owned backend is stopped first. The relaunched app starts the new backend using the packaged systemd user service when enabled |
| Linux desktop RPM without its repository | `linux-<arch>-rpm` | In-app: [reuse the registered key or import the embedded release certificate](#linux-release-signing), then run `rpm -U`. Privileged operations use `pkexec` with the same fallbacks as DEB | As DEB |
| Arch User Repository desktop and CLI packages | Stable releases | Update with an AUR helper or rebuild with `makepkg`. The app shows the AUR package details | Pacman queues a restart of the running systemd user service and prints a reopen reminder for the desktop package |
| Arch desktop or CLI package with the pacman repository | Configured repository | Run `sudo pacman -Syu`. Settings > About and `pap update` show this command | Same as the AUR packages |
| Arch desktop package without its repository | Version from `latest.json` | Settings > About directs users to `pap update`, which verifies the package against the signed `SHA256SUMS` before `sudo pacman -U ./<file>` | `pap update` restarts the backend after installation |
| CLI-only DEB without its repository | Same | `pap update` verifies the DEB against the release's signed `SHA256SUMS`, then runs `sudo apt install ./<file>` | `pap update` restarts the backend after installation |
| CLI-only RPM without its repository | Same | `pap update` verifies the RPM against the signed `SHA256SUMS`, then runs `sudo rpm -U ./<file>` with the release key | As above |
| CLI-only Arch without its repository | Same | `pap update` verifies the package against the signed `SHA256SUMS`, then runs `sudo pacman -U ./<file>` | As above |
| Homebrew formula | Homebrew tap | `pap update` prints `brew upgrade private-ai-proxy` | Close any running processes before upgrading |
| npm, pnpm, Bun, Yarn Classic | Version from `latest.json` | `pap update` prints the manager’s global command. npm targets the prefix of the installed wrapper | As above |
| Official Windows install script | Same | `pap update` verifies the tagged installer and schedules it to run in the recorded install directory once the CLI exits | The installer stops the running backend in update mode, replaces the directory, and restarts protection with the saved session |
| Official install script (macOS and Linux) | Same | `pap update`, or **Install Update** in the [web UI](cli.md#updates-from-the-web-ui), which runs it, verifies and runs the target release's installer using the recorded install directory and existing command links. `pap doctor` prints manual steps | `pap update` stops the backend under the update locks. Rerunning the installer switches the links first. Both restart the running backend and retain its protection session |
| Portable archive | Same | As above with the archive URL; extract it into a fresh directory | As above |
| Mac App Store | App Store | App Store | MAS has no feed checks |
| AppImage (legacy) | None | Unsupported; migrate to a native package manually | — |

DEB, RPM and Arch packages use the same helper to queue
`systemctl --user --no-block try-restart` in each running user manager.
The DEB runs it on each `configure`, including a first install, a `dpkg`
replacement between the desktop and CLI packages, and an interrupted upgrade
resumed with `dpkg --configure -a`. A first DEB install can therefore restart
an active user service from the install script. The RPM runs it from
the incoming package's `%posttrans`, using a flag from `%post` to identify
upgrades on older RPM versions. Both reload user managers first. The
Arch and AUR packages use a pacman post-transaction hook after Arch's
user-manager reload hook. The hook prints the reopen reminder only when
`/usr/bin/private-ai-proxy-desktop` is present.

A stopped unit stays stopped, and the upgrade leaves enablement alone.
Systemd sends SIGTERM to the supervised backend, which lets in-flight Local
API replies finish for up to 18 seconds, exits within 30 seconds, and keeps
the protection session and connected-agent configuration for the new
backend. The package transaction can finish while the backends
drain. Reopen any open desktop app to load the new GUI.

The helper skips chroots, systems without a running systemd manager and
versions of systemd that cannot reach another user's manager. DEB packages
also honor `policy-rc.d`. A detached backend keeps running until it is
restarted by the user or a client.

The install scripts check whether the target CLI supports installer restarts.
Earlier target releases, including 0.12.0, retain the original script behavior.
The installer ends protection with `pap service stop`, and `pap start`
turns protection back on. Installing without a running backend does not start one.

The CLI reads the installer receipt before querying Linux package ownership
through dpkg, RPM, or pacman. If the package manager reports an enabled APT,
DNF, Zypper, or pacman repository for Private AI Proxy, the repository sets the update
channel and the CLI and desktop app show its upgrade command. Direct Arch
installs still use the selected feed and verified release package.

Native package versions keep prereleases ordered before their stable release:
DEB and RPM `x.y.z~beta.n` (RPM release `1`, no epoch) and Arch `x.y.zbeta.n`.
[nfpm](https://nfpm.goreleaser.com/) packages the Native Shell runner,
its adjacent nsh/ resources and PAP sidecars in /usr/lib/org.dstack.private-ai-proxy,
with command links in /usr/bin. Older desktop RPMs that shipped the DEB executable need a
one-time [manual RPM upgrade](../../../docs/private-ai-proxy-install.md#verify-linux-packages).
nfpm also builds the CLI packages (scripts/package-linux.mjs). It writes a
SemVer prerelease with a tilde, which sorts before the release in dpkg (Debian Policy 5.6.12) and
rpm (Fedora versioning guidelines). Its archlinux packager drops the
prerelease from `pkgver`, so Arch packages get the pacman form instead, which
sorts a trailing letter segment before the release (`vercmp`). Every earlier package sorts before
`0.2.0~beta.1`, including the RPMs published as `0.1.7-0.beta.n.1` and the
0.1.7-beta.1 desktop RPM published as `0.1.7-beta.1-1`, so they update in place.

Package managers can replace running executables on Linux and refuse files
owned by another package. On supported distributions, the upgrade then
restarts the active systemd user service. A backend outside that service
keeps running its old build until it stops. Run `pap service restart` as
the owning user to switch it to the new build. Package metadata (name,
maintainer, homepage and the desktop description) comes from the brand
configuration, and every entry carries the commit time (or
`SOURCE_DATE_EPOCH`), so pacman's file checks match.

Removing a package runs its uninstall cleanup, including when APT or DNF
switches between the desktop and CLI packages. For each user the removal hook
can reach, it unregisters the login service, stops protection, restores
managed agent settings, and removes provider entries created by Private AI
Proxy. After switching, run `pap start` as the affected user, or open the
desktop app and choose **Start Protection** if protection is off. Reconnect
any agents that should use protection. Cleanup failures are reported and do
not block removal.
See [Uninstall](../../../docs/private-ai-proxy-install.md#uninstall) for
recovery steps when a user service is unavailable.

### Linux release signing

Stable and beta releases use the same OpenPGP v4 RSA-4096 signing subkey.
Use SHA-512 for key self-signatures. Keep the certify-only primary key offline
with an offline backup and revocation certificate. Release workflows triggered
by tags fail until the armored public certificate is committed as
`apps/desktop/packaging/linux-signing-key.asc` and `LINUX_SIGNING_KEY` is set in
the GitHub `desktop-release` environment to the unprotected armored export of
just the signing subkey. Keep the primary secret key out of CI. The Linux jobs
verify the subkey against the public certificate and clean up their temporary
signing files. Test packages from `desktop-build` remain unsigned.

RPM updaters first look for the primary fingerprint in the RPM keyring. On
older RPM versions, the updater derives the legacy key package name from the
same embedded OpenPGP certificate used for release verification. If neither
lookup finds the key, the updater stages the embedded certificate for import.

The primary key fingerprint is
`1857 9A14 41C5 278F B2B1 A943 060C 5C65 1FC4 6140`. The install guide and
release notes publish the same fingerprint.

The canonical key material is in Infisical project `private-ai-gateway`,
environment `prod`, at `/linux-package-signing`.

- `LINUX_SIGNING_PRIMARY_KEY` holds the protected primary key.
- `LINUX_SIGNING_PRIMARY_PASSPHRASE` holds its passphrase.
- `LINUX_SIGNING_REVOCATION_CERT` holds the primary revocation certificate.
- `LINUX_SIGNING_KEY` holds the CI signing subkey export.
- `LINUX_SIGNING_PUBLIC_KEY` holds the public certificate.

1. nfpm signs each RPM while building it. The desktop repackager then
   generates Tauri updater signatures over the final desktop DEB and RPM.
   RPMs ship the armored certificate for local import. DEBs and Arch
   packages ship the binary keyring at
   `/usr/share/keyrings/private-ai-proxy-archive-keyring.gpg` for APT metadata
   or Arch detached signature verification.
2. The release job creates a detached `.pkg.tar.zst.sig` for each Arch
   package. Arch upgrades verify the detached signature with `gpgv` before
   local installation. The release job embeds the Tauri signatures in
   `latest.json` and removes those signature files.
3. It hashes the published files, including the Arch signatures and CLI
   install scripts, into `SHA256SUMS`, then signs that file as `SHA256SUMS.asc`
   before attesting and uploading the release.

The OpenPGP signatures carry signing timestamps. Signed RPMs are
not bit-reproducible even when package entry times are fixed.
The [install guide](../../../docs/private-ai-proxy-install.md#verify-linux-packages)
shows how to verify release assets.

### APT, RPM, and pacman repositories

[Publish Linux package repositories](../../../.github/workflows/linux-repos.yml)
runs after the desktop release publishes its assets. It can also be dispatched
from the default branch to rebuild the repositories. It uses the
`desktop-release` environment's existing OpenPGP signing key,
`PKG_REPO_R2_ACCESS_KEY_ID`, and `PKG_REPO_R2_SECRET_ACCESS_KEY` along with the
`PKG_REPO_R2_ENDPOINT` and `PKG_REPO_R2_BUCKET` variables. The repository URL in
`packaging/linux-repository-url.txt` is shared by the DEB and RPM installers
and by APT and pacman detection.

The APT and RPM build reconstructs the latest five signed stable and ten
signed beta versions from public GitHub release assets. It verifies `SHA256SUMS.asc`
against the release certificate and checks every package against that list.
Keep published assets immutable. APT uses `apt-ftparchive` and publishes
`InRelease`, `Release.gpg` and by-hash package indexes. The RPM trees use
`createrepo_c`, signed `repomd.xml`, and package and metadata signature
checks. The beta source adds prereleases alongside the stable source.

For pacman, the same signed checksum list covers each package and its detached
signature. A pinned Arch Linux container runs `repo-add --include-sigs`.
The publisher signs and serves the `.db` and `.files` archives as regular
files. Stable carries the newest stable release and beta carries the newest
release across both channels. Installers configure just one pacman repository
because pacman chooses the first repository that lists a package. See the
[Arch install guide](../../../docs/private-ai-proxy-install.md#pacman-on-arch-linux)
for setting up pacman's keyring and repository.

The publisher uploads packages and content-addressed indexes before updating
signed metadata. The Linux repository job uses single uploads below 100 MiB
and retries an immutable sync up to twice if multipart completion reports
missing parts. Immutable files use a one-year cache lifetime. Mutable
metadata, keyrings and source files use `no-cache`. Keep these cache directives
on the custom domain. The publisher keeps immutable files from the preceding
generation so clients already reading its metadata can finish their update.
A fresh request during an RPM or pacman metadata and detached-signature update can be
rejected and succeed on retry.

The published APT source for manual setup uses the administrator's keyring
under `/etc/apt/keyrings`. The DEB and RPM installers use their packaged
keyrings under `/usr/share/keyrings` for APT and DNF, and remove the repository
files they created when the package is removed. DNF verifies RPM signatures in
the automatic configuration and uses HTTPS for metadata. The published manual
repository configuration also verifies metadata signatures and supports
Zypper. During a planned rotation, publish the certificate with both signing
subkeys and ensure users have the updated keyring before the signer changes.

### Arch User Repository

[Publish Arch User Repository packages](../../../.github/workflows/desktop-aur.yml)
generates `private-ai-proxy-bin` and `private-ai-proxy-cli-bin` for stable releases.
It checks the upstream signed checksum list, and `makepkg` independently
checks the source package and its detached OpenPGP signature before building.
The packages share the upstream dependencies and preserve the uninstall hook.
They record `aur` as their package manager.

The AUR account must own or co-maintain both pkgbases and have a dedicated
SSH key. Add the private key as `AUR_SSH_PRIVATE_KEY` in `desktop-release`.
The publication job skips when the secret is absent. For packaging-only
fixes, dispatch the workflow with the existing stable tag and a higher
`pkgrel`. Validate any
[host key change](https://aur.archlinux.org/) before updating the pinned key.
The AUR maintainer owns monitoring package comments and handling changes to
Arch dependencies.

#### Signing key rotation

The current signing subkey has fingerprint
`123A 6774 08C8 9182 3AF9 1461 E90A 5EC3 7B79 2504`. It expires on
November 26, 2029 at 11:14 p.m. PST (November 27, 2029 at 07:14 UTC in
GnuPG's expiry record).

In the second year of the three-year signing subkey's lifetime, use the offline
primary to extend it in place. With both fingerprints from the offline keyring,
run `gpg --cert-digest-algo SHA512 --quick-set-expire "$primary_fpr" 3y "$subkey_fpr"`. Export
the updated public certificate and a fresh signing-subkey-only secret export.
Update the public certificate and subkey export in Infisical, then update the
committed certificate, the recorded expiry above, and the GitHub environment
secret before tagging the next release. This keeps both fingerprints stable.
Tell RPM users to refresh the imported certificate so their RPM keyring sees
the extended expiry or a new subkey.

If a subkey is compromised, use the offline primary to revoke it and issue a
new signing subkey. Replace the environment secret, publish the updated public
certificate with the revocation, and tell users to refresh their trusted key
before upgrading. Older RPM versions may require removing the stored copy
before importing the updated certificate. If the primary is compromised,
publish its revocation and announce and distribute the replacement primary
fingerprint through an authenticated channel. Update the pinned fingerprint
in `core/src/updates.rs`, plus the fingerprint
in this guide, the install guide, and `scripts/release-notes.mjs`. Each release
links to the certificate from its build commit for historical verification.

A feed advances only after its release is public and every manifest URL
responds, so a feed never names an unpublished asset. Assets are replaced one
file at a time; a client that reads during the replacement sees the previous
release or a transient "temporarily unavailable" error and retries.

## Agent access and credentials

MAS exposes **Agent Integrations** as an explicitly enabled, app-level module.
Before activation, startup, window focus, and opening Agents only check bookmark
status; neither the renderer nor background reconciliation scans Home or opens a
permission panel. Overview and the Agents page expose the same Enable action,
backed by one shared query and authorization flow. Agent connection toggles on
both pages are disabled while integrations are inactive or Enable is pending;
the connection handler enforces the same gate. After activation, Overview shows
**View all** to open the Agents page.

Before activation, the Agents page still shows the supported Agent catalog with
an **Access required** state; it does not claim that any Agent is detected.

Enable opens the native directory picker directly, initially at the real Home
from the OS user account. It accepts directories only, and both selection and
bookmark restoration compare canonical paths with the current user's actual
Home (including symlink resolution). The explanation covers detection in Agent
configuration folders and configuration of Agents the user chooses to connect,
with revocable local proxy tokens; workspace contents are not read. Cancel
leaves the module inactive and retryable, without a scan, Agent configuration,
token issuance, or error alert. No intermediate webview dialog is created.

After selection, MAS stores a persistent app-scoped security bookmark in the app
container. Before every backend launch or restart, the app resolves that bookmark
and creates a fresh process-shareable bookmark for its owned backend, holding
scoped access only while it does so. The backend resolves the shared bookmark,
starts scoped access and holds it for its lifetime, and immediately
scans and shows the detected Agents. Detection derives each Agent's configuration path
from that authorized Home and reports the Agent when the folder holding that file exists
(for example `~/.codex`). Every supported Agent creates this folder on its first run,
so detection is the same for every install method (package managers, standalone
installers, Homebrew, or wrappers such as Superset) and in both distributions, with no
PATH or login-shell lookup. An Agent installed but never run is listed as not detected
until its first run; one uninstalled while its folder remains stays listed, and
connecting it only edits that folder. Other tools can create these folders too:
Superset writes `~/.claude/settings.json`, `~/.codex/hooks.json`,
`~/.pi/agent/extensions` and `~/.omp/agent/extensions` whether or not those Agents
are installed, so they show as detected on a machine that runs Superset.
Location overrides such as `CODEX_HOME`, `CLAUDE_CONFIG_DIR` or `HERMES_HOME` are
read only by the Direct build, and only from the backend's own environment. A backend
started from Finder, the Dock or a login item inherits the launchd environment, not
variables exported in shell startup files, so it uses the default locations; the MAS
build always uses them. Enable does not connect an Agent.
Connect/Disconnect remain independent configuration operations and never open the
Home picker.

On subsequent launches and refreshes, the persistent app bookmark restores access
silently; a stale but recoverable bookmark is refreshed while scoped access is
active. The process-shareable bookmark is regenerated before each backend start
because its implicit sandbox extension is not a durable replacement for the
app-scoped bookmark. Unrecoverable access clears the backend bookmark and returns
the module to its inactive state with
**Re-enable Agent Integrations**, without a background panel. The backend stops
scanning and withdraws in-memory Agent token authority. Existing owned files and
recovery records remain for restoration after reauthorization; inaccessible Home
is not modified. The backend retains the resolved security scope for the entire
period in which it scans or updates Agent files, and releases it through RAII.

Disconnect preserves app-level Home authorization. Existing **Reset settings**
stops protection and restores/disconnects managed Agents when access is available;
it retains the bookmark, just as it retains system notification permission. There
is no existing explicit Home revoke control, and no new Disable control is added.
Direct, Windows, and Linux retain ordinary discovery without this module gate.

MAS exports only random, revocable, agent-scoped **local proxy tokens** to
`~/.org.dstack.private-ai-proxy-agents/agent-tokens/` (directories 0700, files
0600). Public Codex model metadata lives alongside these files. Neither provider
API keys nor OAuth credentials are written there. These tokens authorize the
agent's local inference surface, not management RPC or upstream API access. They
do not protect against other programs running as the same OS user.

OpenCode uses its file reference and OpenClaw its `singleValue` file SecretRef.
Codex invokes `/bin/cat` with a separate absolute-path argument; Claude Code,
Pi, Oh My Pi and Hermes use their existing credential-command contracts with a
quoted `/bin/cat` path. DeepSeek Harness has no command or file reference, so its
token is written into dsh's own owner-only credential store (see below). No external Agent launches a PAP executable or reads the
app container. The same transaction journal restores owned configuration,
revokes tokens on disconnect/suspend, and rotates them on reconnect. In-memory
proxy authority is withdrawn before restoration; restoration failures remain
retryable. File removal alone is not the entire revocation mechanism.

MAS bundles only the service, which contains the verifier and inherits the
sandboxed application's sandbox. The credential helper remains Direct-only;
MAS neither copies it to the container nor installs it in Home/shared paths.
The private management socket uses the short `pap-ipc/api.sock` path at the
root of the App Container so the Unix socket length limit is respected; it never
uses `/private/tmp`.

### Claude Code

The connection sets `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1` in the same
settings-file `env` block as the gateway URL. This is Anthropic's
[documented gateway setting](https://code.claude.com/docs/en/llm-gateway-connect#turn-off-traffic-outside-the-gateway-path):
it suppresses nonessential background requests, including the fast-mode
availability check, and disables auto-updates. Update Claude Code separately.
The previous value is restored on disconnect, or the field is removed if it
was absent. Gateway model discovery still refreshes in 2.1.257 and later;
earlier versions keep the cached list with this setting.

Use **Claude Code 2.1.299 or later**. Its
[changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md#21299)
fixes feature-flag, startup, fast-mode, profile, feedback and managed-settings
requests carrying a gateway API key to Anthropic. PAP's `apiKeyHelper` token
was affected: the official 2.1.283 binary resolves the helper's cached output
through its shared API-key reader, which supplies `x-api-key` to the feature-flag
client at the fixed `https://api.anthropic.com/` host. That code could send the
local proxy token outside the gateway. This is a source finding, not evidence
that any particular installation transmitted it. The exposed value would be a
random, revocable local agent token; the upstream provider key stays in PAP's
backend and is never supplied to Claude Code.

The setting reduces background traffic; it does not replace the upstream fix.
The WebFetch domain-safety preflight still calls Anthropic, as the gateway docs
describe. Detection checks the configuration folder, not the installed version,
so older clients are not blocked; the connect note recommends 2.1.299+.

### DeepSeek Harness

DeepSeek Harness (`dsh`, npm `@deepseek-ai/dsh`) is verified at 0.2.1-rc.2 by
the live test, which resolves the latest release on every run. The projection
also retains the configuration contract used by 0.1.7-rc.2 and 0.2.0-rc.1.
dsh composes each profile from its bundle layers, then
`$DSH_HOME/profiles/<name>/cordis.patch.yml`, then `$DSH_HOME/cordis.patch.yml`
(`~/.dsh` by default), then any `--patch` overlays. Each layer is a list of items
such as `{id: llm-pi-ai, config: ...}`, and a later item's `config` replaces the
row's whole config. Every profile, the dsh desktop app's included, reads the home
layer, and dsh never writes it, so a connection edits only that file. Profiles
created later are covered too.

The connection adds five keyed items there:
- a `private-ai-proxy` provider in `llm-pi-ai` (Chat Completions, `[TEE]` model
  names, and the compatibility switches the Local API needs);
- the default model in `agent-default-model`;
- the same provider and model in `acp`, the acp profile's row, which picks its
  own model instead of the default (the tested acp-app bundle ships its config
  as just `provider` and `model`, and the live test fails if that changes);
- `disabled: true` on `web-search-deepseek`. That row would otherwise send
  search queries to DeepSeek with the user's own key. Search providers the
  user installs (Exa, Perplexity) keep using their own keys;
- `disabled: false` on `credentials`. The 0.2.1-rc.2 headless bundle disables
  the managed credential store by default. Re-enabling that service is the
  [documented override](https://github.com/deepseek-ai/deepseek-harness/tree/dsh-v0.2.1-rc.2/packages/bundle/headless#credentials)
  for reading saved keys, including the proxy's token.

A layer that disables the `acp` row, or that inserts a row of
`@deepseek-ai/dsh-web-search-deepseek` or `@deepseek-ai/dsh-acp` under another
id, is refused. Those packages act under any id: one registers the same
`deepseek-official` search provider, and the other serves ACP with its own
model.

Profiles without an `acp` row log the loader's "entry not found" note for that
item, as dsh documents for a home patch that is shared across profiles.

The provider reads its token through `apiKeyEnv: PRIVATE_AI_PROXY_DSH_TOKEN`,
which the connection stores in dsh's `.credentials.yaml`:
- The store is owner-only, reloads live and is never exported to the processes
  dsh starts.
- In 0.2.1-rc.2, saved keys take precedence over the launch environment, then
  the project's and Home's `.env` files. Earlier releases put the launch
  environment first, so connecting still refuses a token reference exported
  in the backend's environment.
- Writes hold dsh's own `<file>.lock` writer lock. A lock whose holder has
  exited is taken over by dsh's own `takeOverExitedLock` rule, with the same
  process probe Node uses on Unix and Windows; a live holder is waited for,
  never taken over.
- The token is one key under `refs`. If `refs` has to be created, it is
  recorded separately and removed on disconnect only if it is empty, so keys
  dsh saves there meanwhile stay and never block reconnecting.
- The connection record keeps only SHA-256 digests of the token and of any
  store text it wrote, never the token.

A patch list or store the connection created is removed on disconnect while it
still holds exactly what was written. A list file that was empty or blank gets
its original bytes back.

Keyed items are a general `ConfigDoc` capability. yaml-edit restores lists byte
for byte only through appending and removing whole items, adding and removing
keys, and replacing scalars. So in the user's own items the connection only
adds keys or replaces scalars, journaling each scalar's source text. A missing
parent is created as its own empty block mapping and removed only while it is
still empty. Anything else is refused as a configuration conflict that names
the file:
- replacing a structured value;
- removing an existing key (such as a `reasoningEffort`);
- non-empty flow-style lists or items;
- an indented list;
- a file without a final newline;
- duplicate ids.

The same checks deauthorize a connection when the configuration changes
afterwards:
- a profile's own `llm-pi-ai` config, which the home item would hide (move it
  to the home layer);
- a layer that disables or re-inserts these rows, or moves the credential store;
- a foreign or changed `PRIVATE_AI_PROXY_DSH_TOKEN`;
- a relative `DSH_HOME`;
- a legacy `settings.yaml` not yet imported.

Not protected, and named in the connect note:
- the `sdk` and `sdk-minimal` profiles, for developers embedding dsh, which
  choose their provider in code;
- runs started with `--patch` overlays;
- a `PRIVATE_AI_PROXY_DSH_TOKEN` exported in the user's shell on older dsh
  releases that resolve the launch environment before saved credentials;
- a `DSH_HOME` exported in the user's shell. The app reads `DSH_HOME` only from
  its own environment, and the MAS build never does.

Only new sessions go through the proxy: existing sessions, resumed acp sessions
included, keep the provider and model they were recorded with. dsh web and the
dsh desktop app reload both files live; `dsh headless` and acp read them at
start.

## Removed duplication and retained boundaries

On macOS, the Open at login toggle uses `SMAppService`. Windows and Linux
use `auto-launch` for desktop login-item registration.

Updater initialization and native commands check the same policy as the renderer;
MAS has no background feed checks. The MAS overlay also removes updater config
and artifacts. Shared account presentation renders balance as a button when the
provider explicitly permits top-up and returns a validated account scope; it opens
that provider's external billing page in the system browser. General account and
API-key portals remain channel-gated because they are broader, unverified surfaces.

The app-owned [Codex catalog](codex-catalog.md) replaces runtime CLI probing in
both distributions. Its existing pinned baseline and refresh workflow are reused.
