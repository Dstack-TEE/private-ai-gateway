# Terminal dashboard

A read-only terminal view of the Private AI Proxy background service, built
with the [Native Shell 0.10 terminal target](https://nsh.dev/docs/tui). It
shows protection, the active profile, the Local API endpoint, session usage,
coding agents and a searchable model list.

This is a development entry point, run from source. It is not part of any
package, installer or release, and it does not change the desktop app, the web
UI or the `pap` CLI.

## Run

Requirements: `nsh` 0.10.0 and the Rust toolchain in
[`rust-toolchain.toml`](../rust-toolchain.toml). The dashboard reads a running
background service of the same version; it never starts, stops or configures
one. Start it with `pap service start` (or the desktop app) first.

```sh
cd apps/desktop/tui
nsh run --target tui
```

The first run builds the terminal development host with the
[`pap-tui`](ext/pap-tui) crate. The screen fits 80 × 24 and grows with the
terminal.

| Key | Does |
| --- | --- |
| `1` `2` `3` | Overview, Agents, Models |
| `/` | Search models |
| `r` | Read the service again (it also refreshes every 5 seconds) |
| `q`, Ctrl+C | Quit and restore the terminal |
| Tab, arrows | Move between controls ([NSH keyboard](https://nsh.dev/docs/tui#keyboard)) |

## Design

- `App.tsx` is the screen; `status.ts` holds the snapshot type and formatting.
- [`ext/pap-tui`](ext/pap-tui/src/lib.rs) is a native module with one call,
  `PapTui.snapshot()`. On a blocking thread it uses the core management client
  (`desktop_core::client::Client`) as the CLI does: the version handshake,
  then `GetState` and `ListAgents` on the same service instance. It returns a
  small projection: no credentials or credential references, no file paths,
  no request content, and no service error text. The service URL is reduced to
  its host.
- When no service runs, or one of another version answers, the screen says so
  with the command to run, and `r` retries.

There is no new endpoint or protocol: the dashboard is another client of the
existing management API over the local socket or named pipe.

## Test

```sh
(cd ext/pap-tui && cargo test)   # the projection keeps secrets out
nsh check .                      # type check
nsh test .                       # the screen, headless, with a stand-in module
```
