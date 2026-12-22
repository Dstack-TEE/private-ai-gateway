# Private AI Proxy in the terminal

The terminal app runs independently of the desktop window. Install the
[Private AI Proxy CLI](../docs/cli-distribution.md) with its matching service
and credential helper. Put `private-ai-proxy` on PATH, then use
[Native Shell 0.10.0](https://nsh.dev/docs/tui) from this directory.

```sh
cd apps/desktop/tui
nsh run --target tui
```

The TUI uses the current user's real PAP installation and agent configuration.
When the service is offline, select **Start service**, press Enter and confirm
with `y`. Open **Profiles** to sign in or add an API key. Select **Start
protection** on Home, then choose an agent and review its configuration changes.

| Key | Controls |
| --- | --- |
| `1` Home | Session totals, verification details, protection, service and login supervision |
| `2` Agents | Connections, default model, repairs, restoration and configuration paths |
| `3` Models | Verified catalog, model details and prices. Press `/` to search by ID, name or kind |
| `4` Profiles | Account sign-in, API keys, switching, verification, editing, removal and backups |
| `5` Usage | Filters, pages, requests, signed receipts, CSV export and history deletion |
| `6` Settings | Current values, Local API and web listeners, notifications, startup, appearance, update channel, schema and reset |
| `7` Tools | Tokens and passwords, diagnostics, CLI registration, app opening and updates |

Use ↑/↓ or `j`/`k` to move, Page Up/Down for longer lists and Enter to select.
Press Esc to go back, `r` to refresh and `q` to quit. The main lists refresh
every five seconds. For file operations enter an absolute path. Exports create
new files. During account login, follow the authorization URL in the terminal.
Use Esc to stop waiting. An unused authorization expires automatically.

## How it works

The terminal project uses NSH's process API to invoke the fixed executable
`private-ai-proxy` with separate arguments. It uses the desktop contract types
and the [management CLI](../docs/cli.md#coverage) for enforcement, including
platform-specific restrictions. Run it from a trusted PATH in the same
environment as your agents. Its process capability forwards PAP, XDG, session
and agent environment overrides so path and credential checks work as in the CLI.

Changes and secret reveals require `y`. Single-agent changes submit the revision
from the displayed dry run. API keys and passwords use masked fields and stdin.
A requested token or password stays on screen for up to 20 seconds. Press Esc
to dismiss it sooner.

## Check and package

```sh
nsh check .
nsh test .
nsh package --target tui --name pap-tui
```

The package includes the terminal runtime. It still needs the CLI on PATH.
The headless tests use a stand-in for the process module. For an end-to-end
check use a disposable container with the CLI, service and helper, then start
and stop the service, change a setting and check the result with `private-ai-proxy
settings show`. Check terminal restoration at 80 × 24 and 120 × 36.
