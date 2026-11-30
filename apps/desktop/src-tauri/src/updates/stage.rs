//! The verified update package kept on disk until it installs, as Ollama's
//! `UpdateStageDir` keeps its download: a restart, or an install at quit, uses
//! it without downloading again. Nothing here is trusted: the package is
//! verified again before it is installed (`Update::verify`), and the release
//! metadata only restores an update through `Updater::restore_update`, which
//! requires the signature to bind its version.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use desktop_core::config::UpdateChannel;
use serde::{Deserialize, Serialize};

const PACKAGE: &str = "package";
const RELEASE: &str = "release.json";

/// The release metadata saved beside the package.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct StagedRelease {
    pub channel: UpdateChannel,
    /// The feed's manifest as the updater received it (`Update::raw_json`).
    pub release: serde_json::Value,
    /// Whether the app has announced this release in a notification.
    #[serde(default)]
    pub notified: bool,
}

/// Where the app keeps the package: `updates` in its data directory.
pub(super) fn dir() -> Result<PathBuf, String> {
    Ok(desktop_core::paths::app_data_dir()?.join("updates"))
}

/// Replaces whatever `dir` holds with `release` and its `package`.
pub(super) fn save(dir: &Path, release: &StagedRelease, package: &[u8]) -> io::Result<()> {
    clear(dir)?;
    fs::create_dir_all(dir)?;
    write(dir, PACKAGE, package)?;
    write_release(dir, release)
}

/// The staged release, when `dir` holds a readable one.
pub(super) fn release(dir: &Path) -> Option<StagedRelease> {
    let text = fs::read(dir.join(RELEASE)).ok()?;
    serde_json::from_slice(&text).ok()
}

/// The staged package's bytes, unverified.
pub(super) fn package(dir: &Path) -> io::Result<Vec<u8>> {
    fs::read(dir.join(PACKAGE))
}

/// Records that the staged release was announced.
pub(super) fn mark_notified(dir: &Path) -> io::Result<()> {
    let mut release = release(dir).ok_or(io::ErrorKind::NotFound)?;
    release.notified = true;
    write_release(dir, &release)
}

/// Removes the staged release, if any.
pub(super) fn clear(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn write_release(dir: &Path, release: &StagedRelease) -> io::Result<()> {
    write(dir, RELEASE, &serde_json::to_vec(release)?)
}

/// Writes `name` whole or not at all.
fn write(dir: &Path, name: &str, content: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(content)?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_release_is_read_back_until_it_is_cleared() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("updates");
        assert_eq!(release(&dir), None);
        let first = StagedRelease {
            channel: UpdateChannel::Beta,
            release: serde_json::json!({ "version": "1.1.0" }),
            notified: false,
        };
        save(&dir, &first, b"old").unwrap();
        let second = StagedRelease {
            channel: UpdateChannel::Stable,
            release: serde_json::json!({ "version": "1.2.0" }),
            notified: false,
        };
        save(&dir, &second, b"new").unwrap();
        assert_eq!(release(&dir), Some(second));
        assert_eq!(package(&dir).unwrap(), b"new");

        mark_notified(&dir).unwrap();
        assert!(release(&dir).unwrap().notified);

        clear(&dir).unwrap();
        assert_eq!(release(&dir), None);
        clear(&dir).unwrap();
    }
}
