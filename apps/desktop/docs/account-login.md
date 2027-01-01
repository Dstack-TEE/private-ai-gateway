# Account login

Phala and RedPill profiles offer account sign-in alongside manual API keys. Custom
endpoints use manual keys. The API key tab provides a Get API key button for
Phala and RedPill, opening their official dashboard in the system browser;
Phala keys are created under Private AI → API Keys. Account sign-in continues
to use the existing official authorization flow. Provider buttons with their icons stay in the form
content. Phala completes automatically after browser authorization, which already
selects its workspace and, for Private AI subscribers, the key's billing method. RedPill displays a standard workspace selector and Save,
including when only one workspace is available. An active API subscription
adds a billing method selector with Subscription selected by default. Failed persistence
keeps the authorization available through Retry, without signing in again.
Manual keys and ordinary profile edits use Save. Persistence does not start gateway verification. Preset endpoint URLs are hidden. The runtime owns the
browser authorization, verification and `credentials.toml`; the renderer only
receives presentation and non-secret account metadata.

## Authorization

Phala uses device authorization at `cloud-api.phala.com`, with
`client_id=private-ai-proxy` and `scope=redpill:api-key`.
Polling honors pending, slowdown (five more seconds for every later request,
RFC 8628 §3.5) and expiry. `temporarily_unavailable` means Cloud could not
confirm that it created the key: the approval stands, so polling goes on with the
same device code, slowed down in the same way. Cloud counts every such attempt
towards its limit on new keys and may leave an unused key behind. The endpoints take JSON bodies and nest errors under
`detail`, as Phala's own CLI expects, so this polling is not the `oauth2`
crate's form-encoded RFC 8628 client. Its returned token is an inference
key, used as issued. Account metadata must load successfully before the
authorization is ready. The approval is spent once Cloud returns the key, so the
runtime keeps the key and repeats only the metadata read after a timeout, a
connection failure, 429 or a server error, until the authorization expires. Any
other refusal ends the sign-in, even when its body cannot be read. Cloud can hold
a poll for 25 seconds and then create the key, which it returns only once, so that
request may take up to two minutes. A Phala sign-in still waiting after 30 seconds
says, in the app and the CLI, that Phala Cloud may not have finished yet; it can
be cancelled at any time, and an expired one says so. A
workspace without a slug is accepted; its billing link is then hidden.

RedPill uses public OAuth client `cGrHCOWG3S91oa0A` on `clerk.redpill.ai` with
the device authorization grant (RFC 8628); there is no local callback listener.
Discovery must advertise the device code grant and public token exchange, and
the device authorization and token endpoints must be on the issuer's origin.
The `oauth2` crate requests the device code and polls the token endpoint,
honoring pending, slowdown and expiry. The verification link must be on
`https://accounts.redpill.ai`; the app shows it with the user code.
Requests do not follow redirects. The requested scopes are
`openid profile user:org:read`; no client secret or refresh token is used.
Clerk tokens stay in runtime memory. Once the workspace is resolved,
the runtime exchanges the grant for an inference key at
`POST https://service.redpill.ai/api/oauth/key`.

Organization selection is Clerk's OAuth extension, not an OAuth/OIDC standard.
The API reads the selected organization from trusted userinfo, checks current
membership and permissions, and provisions first-time users using the same
server-side projection as dashboard login. Opening the dashboard first is not
required. The API rechecks workspace access during issuance.

## Stable credentials and saving

Phala uses ordinary inference keys. Each authorization creates a new key named
with its `client_id`. There is no activation, remote cancellation, automatic key
expiry or installation binding. Cancelling login, replacing a key or removing a
profile only discards local credentials; unused keys must be managed in the Phala
dashboard. New keys do not inherit the previous key's budget.

RedPill device profiles derive an installation UUID from the local installation
(the owner-only `installation-id` file, written once and atomically) and
profile IDs. RedPill owns its managed credential lifecycle, including activation,
revocation and expiry of abandoned pending credentials. The retry queue below
applies to RedPill only.

Save validates the configuration and credential format. It writes the new key
to `credentials.toml`, then the profile to `config.toml`
([Settings files](configuration.md)); if the profile write fails, the previous
key is put back. Account saves run independently of an individual IPC
request; the client polls an operation ID for a definite outcome. A concurrent
save receives an explicit busy failure. Saving reconnects protection only if it
was previously running.

RedPill activation and retirement use a persistent retry queue in the owner-only
`local-state.json` in the app data directory, which stays on this device.
Cleanup compares secrets against every currently saved profile before
revocation, so reselecting a stable key cannot cause a stale queue entry to
disable it. Activation precedes retirement.
Ordinary network failures retain records silently for bounded background retries;
unavailable activation is reported once and requires sign-in again.

Deleting a RedPill profile, clearing its credential, replacing its account key or
changing workspace queues retirement of the old managed key. Local removal works offline;
remote revocation completes after connectivity returns while the runtime is
running. Phala keys and manual API keys are only removed locally. Cancelling staged login does
not revoke a saved credential. Aborting an unsaved issued key is best effort;
a failed request never prevents closing the editor. Unfinished authorization is bounded by
server expiry. No operation revokes the user's Clerk OAuth grant.

## Release dependencies and validation

RedPill requires its managed-credential backend; Phala uses its existing device flow:

- [redpill-api #103](https://github.com/redpill-ai/redpill-api/pull/103): migration
  `98d712b3c4e5`, API and Celery worker/beat; existing `ENCRYPTION_KEY` configuration.
  Configure `OAUTH_CLIENTS` to allow public client `cGrHCOWG3S91oa0A` with label
  `Private AI Proxy`. The shared `/api/oauth` API isolates credentials per client.
- [Phala #2138](https://github.com/Phala-Network/phala-cloud-monorepo/pull/2138):
  client-based key naming only; no new migration, lifecycle endpoint or worker.

The Clerk public app is registered, but registration does not deploy the API
endpoints. No provider credentials belong in renderer state, `config.toml`,
command arguments, agent configuration or logs.

Focused checks cover real PostgreSQL concurrency and migrations, provisioning,
permission failures, budget preservation, pending expiry, local HTTP authorization
contracts, offline deletion, stable-key reselection, save concurrency and the
renderer flow. Real consent through inference and billed usage remains a release acceptance
check.

## Organization, workspace and billing

RedPill selects the organization in Clerk's OAuth consent screen. After sign-in,
`GET /api/oauth/account` returns only workspaces accessible to that actor in
that organization. One workspace is preselected; multiple workspaces require a
choice. Save sends that workspace ID and the API rechecks its ownership and membership. The saved profile retains non-secret
organization/workspace names. Changing organization requires signing in again;
saved RedPill profiles load their workspace options using their managed key.
Choosing another workspace and clicking Save starts fresh authorization.
Review the organization and workspace, then click **Save** to finish.
Only a personal organization with an active plan can choose Subscription
and optionally use balance beyond the plan. RedPill reports weekly usage
for these plans, including 0% at the start of a week. Other organizations
use Balance. If billing details are unavailable, retry the lookup or choose
**Save with Balance**. Use **Switch**
in the account menu to reconnect with a different billing method. Subscription
and balance use separate RedPill keys for the same installation UUID. A
subscription key counts toward the plan's key limit. Cancellation or failure
preserves the saved profile. Deploy the API's managed-key account
read support before releasing this editor change. Phala
has no separate organization tier: its workspace (team) is selected in the browser.

### Phala key billing

Phala Cloud's device approval page chooses the workspace, the billing method
(Subscription or Balance) and, for Subscription, whether to use the balance
beyond the plan (off by default). Cloud rechecks the choice when it issues the
key. The app never sends a billing choice to Phala, never converts a key and
never starts a payment; `--funding` and `--balance-use` are refused for Phala.
To change the billing method, sign in again: the new authorization issues a
fresh key, and earlier keys keep their own billing.

`GET https://cloud-api.phala.com/api/v1/private_ai/self` reports the key's
billing with optional top-level fields, read on sign-in and on every balance
refresh:

| Field | Meaning |
| --- | --- |
| `funding` | `credits` or `subscription` |
| `overflow_to_credits` | Whether a subscription key bills the balance beyond the plan |
| `used_percent` | Weekly plan usage, an integer from 0 to 100 |
| `resets_at` | Next weekly reset, ISO 8601 UTC |
| `plan_name` | Plan name |
| `subscription_inactive` | The subscription no longer covers requests |

Older Phala servers omit them all, and Cloud omits any it does not know; the
app then shows what it showed before (workspace balance and promotional
credits) and assumes no billing method. An unknown `funding` value or a
malformed field stays unknown, including `subscription_inactive`. Plan fields count only for a subscription key.
The current report takes precedence over the billing method saved with the
profile, so a stale profile shows the key's actual billing. A key's billing never
changes, so the last report stays when a later refresh fails or omits it, until
the credential is replaced. Phala's presentation
reuses RedPill's: weekly usage and reset for Subscription, the balance button
for Balance, and **Subscription inactive** when the plan has lapsed. The profile
editor shows the billing method and balance use as text, with a line saying that
they were chosen in Phala Cloud and that signing in again changes them.

Phala refusals name what to do in Phala Cloud. A declined approval, which Cloud
also returns when it cannot issue the chosen key, asks the user to check the
Private AI plan and sign in again. Each of Cloud's own refusals has a fixed message:
plan keys unavailable, plan key limit reached, payment pending or past due, plan
state unknown, no active plan, Private AI turned off, not the workspace owner, and
the hourly or daily limit on sign-in attempts (`ERR-05-002`). 401 means the key is
no longer accepted. Other refusals show only the
HTTP status and Phala's `ERR-NN-NNN` support code, never response text.

Balances load in the profile editor after authorization or when opening a saved
account, and in Overview while protection is active. The display refreshes
every minute and whenever the window becomes active, as on
returning from the billing page.
While protection is active, Overview also reads usage for a saved API key from
its gateway's `GET /v1/usage` through the running verifier. Subscription usage
includes the plan name when available. A reported key balance is read-only.
A temporary failure keeps the last displayed key usage, if available. A response
with no usable usage clears the display. Neither case opens an alert.
The runtime coalesces concurrent windows by login ID or profile ID plus
credential reference and, for API keys, the gateway URL. Successful results
live for 30 seconds and failures for 10.
A replaced credential cannot reuse an old cache entry. Balance reads do not update
profile settings or hold the authorization lock during network requests. The renderer discards results when the target changes.

Loading and unavailable states never masquerade as a zero balance. Balance
failures stay local to this display and
cannot interrupt protection. RedPill shows weekly subscription usage as a
percentage with the reset time. Balance-funded profiles and older servers
continue to show the organization's credit balance in USD. The local API
relays RedPill's subscription refusals and reset times to agents, and the
Usage view records the documented refusal messages. Saved app keys require current live Clerk
billing-read and workspace permissions, so a later permission grant no longer
requires another sign-in. The API limits balance requests to ten per minute per
bearer credential across workers using Redis; Redis failure only makes balance
unavailable. Phala shows workspace balance and promotional credits separately.

There is one authorization session per runtime, not per account. Repeated clicks
are blocked in the hook; another window receives an explicit instruction to
finish or cancel the existing sign-in for a different profile. Reopening the same
profile replaces its pending session, including one left by a closed native window.
A save or balance operation cannot make a
second begin request wait and unexpectedly launch another flow afterward. Users
can intentionally create separate profiles for the same account. Browser OAuth
success is not gateway verification: the runtime still verifies the selected
provider when starting or reconnecting protection. Saving alone never claims the
provider is verified and never silently changes the selected tenant.

Top up opens the system browser at RedPill's `/credits` page or Phala's `/{workspaceSlug}/billing`
page, both of which include recharge controls. These sites use their own browser
session; the app shows which organization/workspace to select there. No invented
tenant query parameters, credentials in URLs, automatic checkout, or payment
mutation is used.


## Device code and CLI

Both providers show the verification link and user code in the account panel.
The sign-in can be approved from any browser, including on another device, so a
remote service machine needs no callback forwarding. Copy sign-in link is
available if the system browser launcher fails.

CLI account login shares the runtime authorization and save state:

```sh
pap profiles login work --provider redpill
pap profiles login personal --provider phala
pap profiles login work --provider redpill --workspace 123 --no-browser
pap profiles login work --funding balance
pap profiles login work --funding subscription --balance-use
pap start --profile work
```

Login prints/opens the verification URL and prints the device code. Multiple
workspaces prompt in an interactive terminal; automation supplies --workspace.
An existing RedPill profile reuses its saved billing method on sign-in.
Use `--funding subscription` or `--funding balance` to select one explicitly.
When there is no saved or explicit choice, pap prompts users with an active
subscription for a billing method in interactive mode. In noninteractive mode,
RedPill selects its default.
With Subscription billing, `--balance-use` lets other models, and use after the
weekly limit, bill the account balance up to an optional spending limit set in
the RedPill console; `--no-balance-use` keeps the key within the plan. Balance use
is off by default, is saved with the profile like the billing method, and is
reused on sign-in. Without a saved or explicit choice, interactive mode asks
"Use balance beyond the plan? [y/N]". Either flag with Balance billing is an
error. Changing it later takes a new sign-in, as changing the billing method
does.
No-browser supports remote terminals. CLI JSON mode returns
non-secret profile state; login links/prompts go to stderr. A lost save response
is reconciled by operation ID. Explicit `pap profiles verify` remains available;
normal UI Save does not verify. Starting protection always performs attestation
and connection checks before exposing inference to agents.

## Account identity and billing permissions

The organization card displays its name, avatar and permitted billing information
using official shadcn Item and Avatar components. Personal identity is not rendered.
Its menu contains only Manage (the organization's console) and Switch (fresh
authorization). The larger organization avatar, vertically centered name and
right-aligned balance share one row. Balance refresh is automatic; the editor
has no Top up or Refresh balance action. Manage uses the organization ID from the
account response and remains available without billing-read permission. RedPill names and avatar URLs come from the API's
verified Clerk membership response; opening the editor refreshes saved identity
metadata. Missing or failed avatars fall back to initials. Only HTTPS Clerk image
hosts are accepted, allowed explicitly by CSP, and images send no referrer.

OAuth scopes remain `openid profile user:org:read`. Key management, billing read
and billing management are separate live organization permissions. A denied
balance response becomes a typed null result: no balance or Top up is rendered.
A billing reader sees the balance; the editor exposes no Top up action.
Permission changes are rechecked by the API on refresh, subject to the existing
30-second runtime cache. Network failures remain errors, not zero balances or
permission denials. Balance request failures hide the balance entry and retry on
the normal refresh schedule; they do not add a form error. RedPill account and
balance responses require organization IDs and slugs; balance responses also
require explicit billing permissions. Billing links use
`/{organizationSlug}/credits`,
so the browser's previously selected organization cannot redirect the user's
intended billing scope. The billing website still authorizes all mutations.

Manage opens `/{organizationSlug}`. Account and balance responses must supply
`organization_slug` for these links; missing slugs do not fall back to another tenant.

## Readiness and returning from authorization

Profile readiness means a saved credential is available, not that a previous
verification timestamp exists. The main view, profile list, tray and CLI use that
rule. Saving a profile does not perform attestation; starting protection does.

Device authorization completes by polling, so the browser never returns to the
app. The scheme in `nsh.json` lets NSH receive `{bundle identifier}://oauth/return`.
That link only focuses the app and open account editor. It carries no code or
token and cannot finish authorization.

Phala billing links use the workspace slug returned by `/private_ai/self`;
`/cost` is Usage History and must not be used for topping up.
