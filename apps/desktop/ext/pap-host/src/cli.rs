//! Command-line access: the bundled `pap` sidecar registers and unregisters
//! the `pap` command. On macOS a launch registers it once a backend answers,
//! unless the user turned that off.

use std::{process::Stdio, sync::Arc, time::Duration};

use desktop_core::ui_api::blocking as run_blocking;
use desktop_core::{
    client::{CallError, Client},
    contracts::{CliRegistration, CommandRegistration},
    protocol::{rpc, Preference},
};
use tokio::io::AsyncReadExt;
static STARTUP: tokio::sync::Mutex<Option<String>> = tokio::sync::Mutex::const_new(None);
const INSTALL: [&str; 3] = ["cli", "install", "--json"];

/// `pap cli` only reads and writes a few local files; one still running after
/// this is stuck, and holding the registration lock.
const TIMEOUT: Duration = Duration::from_secs(30);

/// `pap cli --json` prints one small JSON object.
const MAX_OUTPUT: u64 = 64 * 1024;

async fn run(arguments: &[&str]) -> Result<CommandRegistration, String> {
    let directory = std::env::current_exe()
        .ok()
        .and_then(|executable| executable.parent().map(ToOwned::to_owned))
        .ok_or("The bundled pap command is unavailable in this installation")?;
    let mut command = tokio::process::Command::new(
        directory.join(format!("private-ai-proxy{}", std::env::consts::EXE_SUFFIX)),
    );
    command.args(arguments);
    let stdout = output(command, TIMEOUT).await?;
    serde_json::from_slice(&stdout)
        .map_err(|_| "The pap command returned an invalid response".to_string())
}

/// The output of `command` once it succeeds. One that writes more than
/// `MAX_OUTPUT` or runs past `timeout` is killed, and at most `MAX_OUTPUT`
/// and a byte is ever read.
async fn output(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    // CREATE_NO_WINDOW: the console-subsystem `pap` opens no console window.
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = command
        .spawn()
        .map_err(|_| "The pap command could not complete")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("The pap command could not complete")?;
    let finished = tokio::time::timeout(timeout, async {
        let mut output = Vec::new();
        stdout.take(MAX_OUTPUT + 1).read_to_end(&mut output).await?;
        if output.len() as u64 > MAX_OUTPUT {
            return Ok(None);
        }
        Ok::<_, std::io::Error>(Some((child.wait().await?, output)))
    })
    .await;
    let error = match finished {
        Ok(Ok(Some((status, output)))) if status.success() => return Ok(output),
        Ok(Ok(Some(_))) => {
            return Err("The pap command could not update command-line access".to_string())
        }
        Ok(Ok(None)) => "The pap command returned an invalid response",
        Ok(Err(_)) => "The pap command could not complete",
        Err(_) => "The pap command did not finish in time",
    };
    let _ = child.kill().await;
    Err(error.to_string())
}

/// Rejects registering the command for a copy of the app that runs from a
/// disk image or a translocated location, which goes away.
#[cfg(target_os = "macos")]
fn stable_location() -> Result<(), String> {
    let executable = std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| "Cannot locate the installed application".to_string())?;
    if desktop_core::paths::transient_macos_app_path(&executable) {
        return Err(
            "Move Private AI Proxy to a stable location before installing the pap command"
                .to_string(),
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub async fn startup(client: &Arc<Client>) {
    let mut error = STARTUP.lock().await;
    if let Ok(settings) = desktop_core::ui_api::call(client, rpc::Settings).await {
        if settings.auto_cli_registration.unwrap_or(true) {
            *error = match stable_location() {
                Ok(()) => run(&INSTALL).await.err(),
                Err(reason) => Some(reason),
            };
        }
    }
}
pub async fn registration(
    client: Arc<Client>,
    installed: Option<bool>,
) -> Result<CliRegistration, CallError> {
    let mut error = STARTUP.lock().await;
    let Some(installed) = installed else {
        return Ok(CliRegistration {
            registration: run(&["cli", "status", "--json"]).await?,
            startup_error: error.clone(),
        });
    };
    #[cfg(target_os = "macos")]
    if installed {
        stable_location()?;
    }
    let registration = if installed {
        let registration = run(&INSTALL).await?;
        set_automatic(client, true).await?;
        registration
    } else {
        set_automatic(client, false).await?;
        run(&["cli", "uninstall", "--json", "--yes"]).await?
    };
    *error = None;
    Ok(CliRegistration {
        registration,
        startup_error: None,
    })
}

async fn set_automatic(client: Arc<Client>, enabled: bool) -> Result<(), String> {
    run_blocking(move || {
        client.call(rpc::SetPreference {
            change: Preference::AutoCliRegistration(enabled),
        })?;
        Ok(())
    })
    .await
}
