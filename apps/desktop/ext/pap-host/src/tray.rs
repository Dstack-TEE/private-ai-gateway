#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(target_os = "linux")]
const HOST_QUERY_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether a panel shows StatusNotifier items (stock GNOME has none). The
/// host can start or stop at any time, so it is asked each time; a failed
/// query counts as none.
#[cfg(target_os = "linux")]
pub async fn host_registered() -> bool {
    match tokio::time::timeout(HOST_QUERY_TIMEOUT, status_notifier_host()).await {
        Ok(Ok(registered)) => registered,
        Ok(Err(error)) => {
            tracing::debug!("No StatusNotifier host: {error}");
            false
        }
        Err(_) => {
            tracing::debug!("The StatusNotifier watcher did not answer in time");
            false
        }
    }
}

/// The system always shows the tray (the menu bar on macOS).
#[cfg(not(target_os = "linux"))]
pub async fn host_registered() -> bool {
    true
}

#[cfg(target_os = "linux")]
#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait StatusNotifierWatcher {
    #[zbus(property(emits_changed_signal = "false"))]
    fn is_status_notifier_host_registered(&self) -> zbus::Result<bool>;
}

#[cfg(target_os = "linux")]
async fn status_notifier_host() -> zbus::Result<bool> {
    let connection = zbus::Connection::session().await?;
    StatusNotifierWatcherProxy::new(&connection)
        .await?
        .is_status_notifier_host_registered()
        .await
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn missing_panel_keeps_the_window_reachable() {
    // Give only this test process an unavailable bus, independent of the runner's panel.
    if std::env::var_os("PAP_TRAY_TEST_CHILD").is_none() {
        let directory = tempfile::tempdir().unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tray::missing_panel_keeps_the_window_reachable"])
            .env("PAP_TRAY_TEST_CHILD", "1")
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/missing", directory.path().display()),
            )
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let answer = crate::runtime()
        .unwrap()
        .block_on(crate::PapHost::call("tray_available".into(), "{}".into()))
        .unwrap();
    let reply: serde_json::Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(reply["result"], false);
}
