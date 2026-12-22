# Mac App Store preparation and submission

See [distribution architecture](distribution.md) for the Direct/MAS matrix and
credential design and the [Agent Integrations activation flow](distribution.md#agent-access-and-credentials). This checklist is not a claim of App Review acceptance.

## Review decision

PAP is a free local proxy client that connects to independent Phala and RedPill
cloud accounts. It does not sell or unlock app features. The balance button may
open the selected provider's external billing page in the system browser, but
only when that provider returns `canTopUp` and a validated account scope. The
same account and credits can be used by other clients and the CLI.

This release must not claim the free-companion exception in Guideline 3.1.3(f),
because that exception expressly excludes calls to action for outside purchase.
Guideline 3.1.1(a) currently permits external purchase buttons and links without
an entitlement in United States storefront apps. Therefore the first MAS release
must remain available only in the United States while provider billing is linked.
Before adding another storefront, either remove the billing action there or
complete the applicable StoreKit entitlement and regional compliance review.
There is no IAP implementation.

MAS exposes only the narrow provider-billing action and continues to block the
current general account portals:

| Entry | Current destination | MAS decision |
| --- | --- | --- |
| Phala billing | `https://cloud.phala.com/{workspace}/billing` | Available from an actionable balance |
| RedPill billing | `https://redpill.ai/orgs/{organization}/credits` | Available from an actionable balance |
| Get API key | `https://cloud.phala.com/dashboard`, `https://www.redpill.ai/dashboard` | Blocked: general dashboards are not verified purchase-free |
| Manage account | `https://redpill.ai/orgs/{organization}` | Blocked: organization portal is not verified purchase-free |

Account sign-in, account switching and manual key entry remain. Neutral
account/security/key-management links may return only after their actual connected
pages and redirects have been audited. Reviewer notes must identify Phala and
RedPill as external cloud infrastructure providers and describe exactly where the
balance button goes. Verify hosted connection and billing pages before submission;
they are outside this repository's control. Do not silently add StoreKit or rely
on a reader-app entitlement.

## Build and signing prerequisites

A stable release tag runs `Desktop release`, which calls `Desktop Mac App Store`
through `Desktop Native Shell` to upload the Mac App Store build. A successful upload
starts `Desktop Mac App Store Review` with the exact uploaded version and build
number. The Direct release can publish once its packages and the App Store upload
succeed. Both workflows resolve at the tagged commit and use the committed app
version. See [Release orchestration](distribution.md#release-orchestration).

The `Desktop Mac App Store` worker pins the GitHub-hosted **xcode-27** image
(macOS 27, Apple Silicon) for verification and production packaging, retaining
`universal-apple-darwin`. It does not use `macos-latest`; record the actual
Xcode version in the build log.

Configure the protected `mac-app-store` environment using the step-scoped
`Validate App Store signing settings` and `Validate App Store Connect upload
settings` mappings in the [workflow](../../../.github/workflows/desktop-mac-app-store.yml).
Those mappings are the required-setting contract: application and installer
certificate/password pairs, the application provisioning profile, signing
identities, and the three ASC API credentials. No
separate installer provisioning profile is used by productbuild.

Both preflights run before checkout, dependency installation and compilation.
They reject missing/blank values and malformed base64 or ASC identifier/key
formats without printing values. Actual certificate/profile validity is checked
by import and packaging. Certificate secrets are scoped to preflight/import;
upload secrets are scoped to preflight, app lookup, key preparation and delivery.
Cleanup runs with `always()`, including failed preflight runs. Keep the ASC app record,
explicit App ID `org.dstack.private-ai-proxy`, team, agreements and applicable
tax/banking details ready; the initial preflight checks credential format, while
asc checks authentication and resolves exactly one app record by the bundle
identifier in `src-tauri/tauri.conf.json` before validation and delivery.

A release's committed version must be stable. CFBundleVersion is one to three
period-separated integers of at most 18 characters, and for a Mac app it must
increase with every upload, across versions
([TN2420](https://developer.apple.com/library/archive/technotes/tn2420/_index.html)).
Releases number it `100 + <Desktop release run number>` (see
[Release orchestration](distribution.md#release-orchestration)).
`Desktop release` runs only for `desktop-v*` tags and only stable tags upload.
[TestFlight candidates](#testflight-candidate) use a dotted suffix between
release numbers. ASC confirms uniqueness and ordering. For a local unsigned build of a stable
version on macOS:

```sh
APPLE_APP_STORE_BUILD_NUMBER=1 npm run dist:app-store -- --bundles app
```

The build number in the example is not an ASC reservation. The dedicated
Tauri overlay disables native updates and produces an app rather than a DMG.
The packaging script checks identifier, Developer Tools category, macOS >=14,
versions, exact executable inventory, both architectures, and profile validity
before signing children, app, then installer. The app receives App Sandbox,
network client/server, user-selected read/write, app-scoped bookmark and
profile-derived identity entitlements. Children receive only sandbox and inherit
entitlements. No temporary sandbox exception is used. Settings and credentials
live in `config.toml` and `credentials.toml` inside the app container.
See [Settings files](configuration.md).

Apple does not allow a Mac App Store distribution-signed app to launch before
App Store processing. The workflow therefore smoke-tests a temporary ad-hoc
signed copy of the same Universal MAS binaries with the shared runtime sandbox
entitlements, then signs the untouched build output for distribution. The smoke
copy omits the profile-derived identity entitlements. The packaging script
validates those on the final app, and `altool --validate-app` validates
the final pkg before upload. Apple's [current upload documentation](https://developer.apple.com/help/app-store-connect/manage-builds/upload-builds/)
still supports altool validation and upload; its [deprecation applies to notarization](https://developer.apple.com/documentation/technotes/tn3147-migrating-to-the-latest-notarization-tool).
Do not attempt to make the distribution package
locally runnable or weaken its signature to satisfy CI.

Pull requests and pushes to `main` only verify. Stable release tags and the
separate TestFlight workflow both run App Store validation before delivery.
The workflow downloads asc
[5.14.3](https://github.com/rorkai/App-Store-Connect-CLI/releases/tag/5.14.3) for the
runner's architecture and verifies a hardcoded SHA-256 from that release's
official checksums. asc uses the same API key file with keychain bypass and
strict authentication, without storing a profile. Upload requests are bounded
at 15 minutes. The upload job records the accepted version and build number in
its summary and retains the signed pkg as a workflow artifact. The stable tag's review job
waits up to 45 minutes with `asc builds wait` for that build to become `VALID`.
After a processing timeout, use **Re-run failed jobs** once the build is
`VALID`. If Apple reports `INVALID` or `FAILED`, inspect the processing error
in App Store Connect and prepare a corrected build with a higher build number.

A manual run (`gh workflow run desktop-mac-app-store.yml --ref main`) also
takes the release path up to that validation: Universal build, smoke test,
signing and `altool --validate-app`, plus the asc checksum, authentication and
read-only app lookup checks, but no upload. Run it before promoting a
stable version, and after changing the packaging. The `mac-app-store`
environment admits only `main` and `desktop-v*` tags. App Store versions are
`x.y.z`, so the run packages its ref as the stable version it leads to
(`0.2.0-beta.10` as `0.2.0`). Its build number, `99999.<run number>`, is above
every release build number, in case App Store Connect validation compares it
with earlier uploads, and never equal to one. Never upload its pkg, the
`private-ai-proxy-mac-app-store-validate-only-<run number>` artifact: App Store
Connect would then require every later build number to exceed 99999, and every
release tag's upload would fail. On another branch, or with `validate_package`
set to false, the run only verifies.

A re-run keeps the run number and therefore the build number, and ASC rejects a
second upload of the same build. If a later job of the tag's `Desktop release`
run fails after the upload succeeded, use **Re-run failed jobs**, never **Re-run
all jobs**. It re-runs only the failed jobs and their dependents
([REST: Re-run failed jobs](https://docs.github.com/en/rest/actions/workflow-runs#re-run-failed-jobs-from-a-workflow-run)),
so the successful upload is not repeated, and `GITHUB_RUN_NUMBER` does not change
on a re-run ([Variables](https://docs.github.com/en/actions/reference/workflows-and-actions/variables)).
An asc processing failure or timeout can follow a successful upload. Check App
Store Connect for the build or pending upload before retrying; do not upload
the same build number again. See [App Store job recovery](distribution.md#if-the-app-store-job-fails-on-the-tag).

## TestFlight candidate

After the latest desktop beta tag finishes successfully, review the changes
on `main` and check that its committed version still matches that beta. Run
[Desktop TestFlight](../../../.github/workflows/desktop-testflight.yml) once
with the full reviewed SHA. The workflow checks the SHA at dispatch and again
before upload. It builds the upcoming stable marketing version from `main`.

```sh
gh workflow run desktop-testflight.yml --ref main -f main_sha="$reviewed_sha"
```

The build number appends the TestFlight workflow run number to the latest
desktop release's build number. For example, release run 67 and TestFlight
run 1 produce `167.1`, leaving `168` for the next release. A re-run keeps the
same number. Check ASC for an existing or pending upload before retrying.

This workflow stops after upload. It creates no tag, publishes no Direct
packages and starts no App Store review. Check processing in App Store Connect,
confirm the exact build is available to the intended internal testing group,
then complete the [signed tests](#signed-mac-and-testflight-gates) using the
downloaded app. Record the source SHA, version, build, architectures and results.
Repeat for a new candidate if the app changes before promotion.

## Privacy and export compliance

No speculative `PrivacyInfo.xcprivacy` is supplied. The published required-reason
API enforcement platform list does not currently include macOS; privacy data
collection disclosures / Nutrition Labels apply across platforms.

Repository audit covers the `apps/desktop` npm lockfile and Cargo lockfile, native
framework wrappers, and the macOS dependency tree. No named Apple required-manifest
SDK was identified in the current shipped dependency inventory. `openssl-probe`
is a certificate-location Rust utility, not the OpenSSL SDK, and is not in the
macOS dependency tree. Rust/JavaScript wrappers and similarly named packages
must not be treated as proof of an embedded listed SDK. Recheck transitive native
code and repackaged SDKs in the actual artifact against Apple's current list.

Before submission:

- Generate the Xcode Archive privacy report from the signed release artifact /
  archive and inspect all embedded frameworks and SDKs. Add a manifest only for
  actual applicable dependency or collection declarations, backed by that audit.
- Reconcile API key storage/use, OAuth identifiers and tokens, inference content,
  usage records, account balance requests, and user-exported diagnostics with
  the privacy policy and ASC Privacy Answers. Distinguish local-only persistence
  from transmission to the user's selected service. Do not label collection
  "none" merely because the app itself has no analytics SDK.
- Audit Info.plist usage descriptions against actual protected-resource access.
  Home access uses NSOpenPanel, not blanket Full Disk Access; no camera,
  microphone, contacts or tracking permission is requested by this feature.
  Validate protected folders and any local-network privacy prompt on real macOS.
- Confirm the current `ITSAppUsesNonExemptEncryption=false` classification with
  the release owner and answer ASC export-compliance questions accordingly.

References: [SDK requirements](https://developer.apple.com/support/third-party-SDK-requirements/),
[App privacy](https://developer.apple.com/app-store/app-privacy-details/),
[Review guidelines](https://developer.apple.com/app-store/review/guidelines/).

## Signed Mac and TestFlight gates

- Verify the submitted pkg signatures, profile, entitlements and arm64/x86_64
  slices. Test both architectures through a development-signed build or
  TestFlight; a Mac App Store distribution-signed app cannot run directly before
  App Store processing.
- Confirm macOS 14+ login registration requires a user toggle, approval-required
  status opens System Settings, disabling unregisters, and login opens quietly.
- Follow the linked activation flow from both Overview and Agents: their Enable
  buttons share the same action and query. Before Enable, no picker or Home scan
  occurs and Agent connection toggles are disabled. Cancellation stays inactive;
  the supported Agent catalog remains visible before Enable; successful Enable
  replaces its states with the detected Agents without connecting them.
  Keep toggles disabled until the scan completes. Test wrong folders, symlinked
  Home, relaunch and system reboot, recoverable stale app bookmarks, regeneration
  of the backend bookmark, revoked permission and moved Home. Verify a second
  Enable while the picker is open presents no second picker. Check the inherited
  service can resolve access under its actual signature and every start has a
  matching stop; failed restoration must withdraw Agent token authority without
  touching inaccessible configuration. Disconnect and Reset retain Home access.
- Connect all supported Agents using Home token files without any PAP helper.
  Check 0600/0700 permissions, no provider secrets in Home, disconnect/reconnect
  rotation, config drift, restoration failure and recovery after relaunch.
- Quit and crash the GUI with protection active. Verify the service exits, the
  Local API port closes, and no external Agent restarts the backend.
  Disabling protection must withdraw authority and restore owned configuration.
- Verify OAuth callback behavior, balance-button eligibility, external browser
  routing to the correct scoped provider account, blocked general account portals,
  and absence of updater network calls.
- Upload to TestFlight, complete beta review as required, and repeat against the
  downloaded App Store-signed artifact. Supply reviewer credentials and precise
  instructions explaining Home access and the local proxy token model.

## Submit and rollback

Complete screenshots, support/privacy URLs, age rating, content rights, pricing
(free), United States-only storefront availability, privacy answers, export
compliance, and reviewer notes in ASC.

Before merging a stable release PR, update [Mac App Store release notes](../packaging/app-store/release_notes.txt).
Put the marketing version on the first line and write the English (US) What's
New below it, with one user-visible change per line. Cover features, interface
improvements, and fixes Mac App Store users can see. Omit CLI, Linux, Windows,
install-script, and CI changes. The workflow requires the file's version to
match the release tag before it can stage the version.

Complete the signed Mac and TestFlight gates above before promoting a stable
release. The stable `Desktop release` run then uploads the build and calls
`Desktop Mac App Store Review` automatically. The review workflow verifies the
tag is on `main` and waits for the build to become `VALID`. If the requested
version is missing and an editable Mac App Store version exists, the workflow
renames it to the requested version. Otherwise staging uses the requested
version or creates it if needed. The workflow copies metadata from the previous
live Mac version, sets What's New for every localization, and selects
`AFTER_APPROVAL`.

If another Mac version is `WAITING_FOR_REVIEW` or `IN_REVIEW`, the workflow stops.
Cancel that submission in App Store Connect or wait for review to finish, then
select **Re-run failed jobs**. A retry recognizes an already submitted version
with the same build and records its status.

The job summary includes `asc review doctor` findings. If the sole blocker is a
completed submission whose review items were all removed, `asc review submit`
can prepare a fresh submission for the version. Strict `asc validate` must still
pass before submission. Apple publishes the version after approval.

For manual recovery, dispatch `Desktop Mac App Store Review` from `main` with
the marketing version and already-uploaded CFBundleVersion. Leave **dry run**
enabled to preview staging and read the doctor findings in the job summary.
If staging would rename an editable version, the summary shows the planned
rename and the remaining staging checks run once the new version number exists.
When the version has yet to be staged, the summary explains when doctor can
evaluate it. Once the plan and blockers have been reviewed, dispatch again with
**dry run** disabled to stage and submit the existing build.

The job summary shows the planned What's New. You can preview the notes from a
branch with **dry run** enabled. Branch previews only validate the inputs and
display the notes. Leave the optional `whats_new` input empty to use the file.
For a manual dispatch, set `whats_new` to override the file. Use literal `\n`,
` • `, or actual newlines between changes. Keep the text non-empty and at most
4000 characters.

Enable automatic submission in this order.

1. Create an active GitHub tag ruleset for `refs/tags/desktop-v*` that
   restricts creation, updates, and deletion to the release-please GitHub App
   and repository administrators. GitHub runs a tag's workflow from the
   tagged commit, so the ruleset protects who can trigger a run with review
   credentials. The workflow still checks that the stable tag is on `main`.
2. Add a `desktop-v*` tag deployment policy to `app-store-review` alongside
   the existing `main` branch policy.
3. Remove the required reviewer from `app-store-review` so stable releases
   can submit automatically.

The environment scopes the separate App Store Connect App Manager key as
`ASC_REVIEW_KEY_ID`, `ASC_REVIEW_ISSUER_ID`, and `ASC_REVIEW_PRIVATE_KEY`.
The upload workflow uses its own Developer key.
Keep the workflow summary and ASC review status with the release audit.

Release only after the signed/TestFlight gates pass. Keep the prior release and
its source/version provenance. Stop phased release or remove availability in ASC
if needed; ship a corrected higher build through App Store review. Never activate
the Direct updater or install replacement code as a MAS rollback mechanism.

## Repository verification

Run from `apps/desktop`: focused Agent contract tests; `cargo test --locked
--workspace`; workspace fmt/clippy; core, runtime and desktop shell clippy and tests
with the `mac-app-store` feature; `npm run check` (TypeScript and the
renderer's Node tests, Agent Integrations among them); `npm run test:release`
(includes MAS package tests); and
`git diff --check`. In CI, `Desktop Native Shell` (`desktop-native.yml`) runs fmt, the
workspace clippy and tests, `npm run check` and `npm run test:release` on
Linux; `Desktop Mac App Store` runs the `mac-app-store` feature clippy and
tests on xcode-27, where its macOS-only code compiles. Both run for every
`apps/desktop/**` change. Use `npm run test:agents` for a focused rerun.

Agent contract tests cover both credential modes, missing helper, quoted Home
paths, restoration, revocation and rotation. Package tests validate manifest/profile
and updater/executable policy, including real plist Date/Data decoding; they do
not validate signatures. The signing and upload preflights run only in the
package job, for release tags and manual runs. macOS CI checks both the Direct
and Mac App Store builds.
Agent Integrations tests exercise inactive refresh, explicit Enable, cancellation,
silent restoration, access loss, shared query publication, request serialization,
connection gates and non-MAS behavior. Runtime access tests check that inactive
integrations cannot detect/configure Agents or issue tokens and that existing
Agent authority is withdrawn.

Record verification results against the exact source revision in CI or the
release audit. Ignored live, OS Keychain, root and subprocess fixtures do not
count as passed coverage. The macOS-only SMAppService and bookmark branches are
not executed on Linux. The MAS workflow checks those branches on xcode-27.
Signing, native APIs, browser presentation and ASC review remain separate gates
above.
