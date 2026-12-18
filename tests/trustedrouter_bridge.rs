//! Hermetic soundness guard for the trustedrouter provider verifier bridge.

use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn which(bin: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[test]
fn trustedrouter_bridge_is_sound() {
    let uv = which("uv").expect(
        "uv is required for trustedrouter verifier tests; install the pinned CI tool or run through uv",
    );

    let out = Command::new(uv)
        .args([
            "run",
            "python",
            "tests/provider_verifier/trustedrouter_soundness.py",
        ])
        .current_dir(repo_root())
        .env_remove("PRIVATE_AI_VERIFIER_DIR")
        .output()
        .expect("failed to invoke trustedrouter soundness tests via uv");

    if !out.status.success() {
        eprintln!(
            "trustedrouter soundness test stdout:\n{}",
            String::from_utf8_lossy(&out.stdout)
        );
        eprintln!(
            "trustedrouter soundness test stderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        panic!("trustedrouter bridge soundness check failed");
    }
}
