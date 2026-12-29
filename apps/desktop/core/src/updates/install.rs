//! Installs the newer release for the web UI by running this installation's
//! own `pap update`, as Tailscale's daemon runs `tailscale update --yes`
//! (`feature/clientupdate`): the request names no version, source or path, and
//! the CLI owns every update step.

use std::{
    ffi::OsString,
    fs::File,
    path::Path,
    process::{Command, Stdio},
};

use tokio::sync::Semaphore;

use super::UpdateNotice;
use crate::{
    client::CallError,
    distribution,
    launch::{child_command, detach, sibling_executable},
    paths,
    protocol::{Error, ErrorCode},
};

static INSTALLING: Semaphore = Semaphore::const_new(1);

/// Runs the updater. An update that succeeds, or fails after stopping the
/// backend, ends this process first, so only a failure before that is answered.
pub async fn install() -> Result<(), CallError> {
    let installing = INSTALLING.try_acquire().map_err(|_| {
        CallError::Api(Error::new(
            ErrorCode::Busy,
            "An update is already being installed.",
        ))
    })?;
    ensure_installable(&super::check_installation().await?)?;
    // The updater outlives a page that closes, and so does its claim.
    let updater = tokio::spawn(async move {
        let _installing = installing;
        let result = run().await;
        if let Err(error) = &result {
            tracing::warn!("The update was not installed: {error}");
        }
        result
    });
    let error = match updater.await {
        Ok(Ok(())) => return Err("No newer version was installed. Check for updates again.".into()),
        Ok(Err(error)) => error,
        Err(_) => "The updater stopped unexpectedly.".into(),
    };
    Err(format!("{error} You can run `pap update` on the host instead.").into())
}

fn ensure_installable(notice: &UpdateNotice) -> Result<(), CallError> {
    let refusal = if notice.can_install {
        return Ok(());
    } else if notice.version.is_none() {
        "No newer version is available."
    } else {
        "This installation cannot be updated from the web UI. Use the command in Settings > About."
    };
    Err(CallError::Api(Error::new(ErrorCode::InvalidState, refusal)))
}

async fn run() -> Result<(), String> {
    let program = sibling_executable(distribution::CLI).map_err(unavailable)?;
    let mut command = if runs_as_systemd_service() {
        systemd_run(&program, |name| std::env::var_os(name))
    } else {
        let mut command = child_command(&program);
        detach(&mut command);
        command
    };
    let logs = paths::logs_dir().map_err(unavailable)?;
    crate::private_fs::create_private_dir(&logs).map_err(unavailable)?;
    let path = logs.join("update.log");
    // A file, unlike a pipe, still takes the updater's output once this
    // process has stopped.
    let log = File::create(&path).map_err(unavailable)?;
    command
        .args(["--json", "update"])
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(unavailable)?)
        .stderr(log);
    #[cfg(target_os = "linux")]
    withhold_descriptors(&mut command);
    tracing::info!("Installing an update; its output is in {}", path.display());
    let status = tokio::process::Command::from(command)
        .status()
        .await
        .map_err(unavailable)?;
    if status.success() {
        return Ok(());
    }
    let output = std::fs::read_to_string(&path).map_err(unavailable)?;
    Err(reported_error(&output).unwrap_or_else(|| unavailable(status)))
}

/// Keeps this service's descriptors out of the updater. The network monitor's
/// pipe is inheritable (netwatcher 0.8), and stopping the monitor waits until
/// no process holds it. Kernels before 5.11 refuse this, which only delays the
/// shutdown until its time limit.
#[cfg(target_os = "linux")]
fn withhold_descriptors(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    // SAFETY: the closure makes one async-signal-safe system call.
    unsafe {
        command.pre_exec(|| {
            libc::syscall(
                libc::SYS_close_range,
                libc::STDERR_FILENO + 1,
                libc::c_uint::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            );
            Ok(())
        });
    }
}

/// What the page is told when the updater did not run; the reason stays in the logs.
fn unavailable(reason: impl std::fmt::Display) -> String {
    tracing::warn!("Cannot run the updater: {reason}");
    "The updater could not run. The service's logs directory has the reason.".into()
}

/// Whether this is the main process of a systemd service, which ends every
/// process it started when it stops (`KillMode=control-group`).
fn runs_as_systemd_service() -> bool {
    match std::env::var("SYSTEMD_EXEC_PID") {
        Ok(pid) => pid == std::process::id().to_string(),
        // Before systemd 248 (systemd.exec(5)), any service's control group counts.
        Err(_) => std::fs::read_to_string("/proc/self/cgroup")
            .is_ok_and(|groups| groups.lines().any(|group| group.ends_with(".service"))),
    }
}

/// Runs `program` in a transient unit of the user manager, which stopping this
/// service does not end. The unit starts with the manager's environment, which
/// may have changed since this service started. So it is given, set or unset,
/// what locates this process's command, settings and data. A backend missed
/// only through another `XDG_RUNTIME_DIR` still holds the data directory's
/// lock, which refuses the update.
fn systemd_run(program: &Path, environment: impl Fn(&str) -> Option<OsString>) -> Command {
    let mut command = child_command("systemd-run");
    command.args([
        "--user",
        "--unit=private-ai-proxy-update",
        // A backend that the updater itself starts outlives it.
        "--property=KillMode=process",
        "--wait",
        "--pipe",
        "--collect",
        "--quiet",
    ]);
    for name in [
        "PATH",
        "HOME",
        paths::HOME_OVERRIDE_ENV,
        paths::APP_DATA_OVERRIDE_ENV,
        paths::CONFIG_OVERRIDE_ENV,
        paths::XDG_CONFIG_HOME,
        paths::XDG_DATA_HOME,
    ] {
        command.arg(match environment(name) {
            Some(value) => {
                let mut variable = OsString::from(format!("--setenv={name}="));
                variable.push(value);
                variable
            }
            None => format!("--property=UnsetEnvironment={name}").into(),
        });
    }
    command.arg(program);
    command
}

/// The error `pap --json` reported last. The rest of its output, such as the
/// installer's, stays in the log.
fn reported_error(output: &str) -> Option<String> {
    let message = output.lines().rev().find_map(|line| {
        let report: serde_json::Value = serde_json::from_str(line).ok()?;
        Some(report.pointer("/error/message")?.as_str()?.to_owned())
    })?;
    Some(format!("{}.", message.trim_end_matches('.')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::UpdateChannel, updates::Installation};

    #[test]
    fn only_an_offered_release_is_installed() {
        let refusal = |version: Option<&str>, can_install| {
            ensure_installable(&UpdateNotice {
                installation: Installation::InstallScript,
                channel: UpdateChannel::Stable,
                current_version: "0.16.0".into(),
                version: version.map(Into::into),
                commands: Vec::new(),
                can_install,
                package_url: None,
                download_url: None,
            })
            .err()
            .map(|error| error.into_api())
        };
        assert_eq!(refusal(Some("0.17.0"), true), None);
        for version in [None, Some("0.17.0")] {
            assert_eq!(
                refusal(version, false).unwrap().code,
                ErrorCode::InvalidState
            );
        }
    }

    #[test]
    fn the_transient_unit_names_this_installation_and_nothing_secret() {
        let command = systemd_run(
            Path::new("/opt/pap dir/private-ai-proxy"),
            |name| match name {
                "PATH" => Some("/home/me/.local/bin:/usr/bin".into()),
                paths::XDG_DATA_HOME => Some("/data".into()),
                "HOME"
                | paths::HOME_OVERRIDE_ENV
                | paths::APP_DATA_OVERRIDE_ENV
                | paths::CONFIG_OVERRIDE_ENV
                | paths::XDG_CONFIG_HOME => None,
                other => panic!("{other} would show in the process list"),
            },
        );
        assert_eq!(command.get_program(), "systemd-run");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "--user",
                "--unit=private-ai-proxy-update",
                "--property=KillMode=process",
                "--wait",
                "--pipe",
                "--collect",
                "--quiet",
                "--setenv=PATH=/home/me/.local/bin:/usr/bin",
                "--property=UnsetEnvironment=HOME",
                "--property=UnsetEnvironment=PRIVATE_AI_PROXY_HOME",
                "--property=UnsetEnvironment=PRIVATE_AI_PROXY_DATA_DIR",
                "--property=UnsetEnvironment=PRIVATE_AI_PROXY_CONFIG_DIR",
                "--property=UnsetEnvironment=XDG_CONFIG_HOME",
                "--setenv=XDG_DATA_HOME=/data",
                "/opt/pap dir/private-ai-proxy",
            ]
        );
    }

    #[test]
    fn only_the_updaters_own_error_is_reported() {
        let output = "curl: (22) raw\n\
            {\"error\":{\"code\":\"command_failed\",\"message\":\"Could not download SHA256SUMS\"}}\n";
        assert_eq!(
            reported_error(output).unwrap(),
            "Could not download SHA256SUMS."
        );
        assert_eq!(
            reported_error("Failed to connect to bus: No medium found\n"),
            None
        );
    }
}
