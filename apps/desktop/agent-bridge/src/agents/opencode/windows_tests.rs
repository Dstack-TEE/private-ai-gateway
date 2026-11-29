use super::*;

fn run(command: &mut Command) {
    let result = command.output().unwrap();
    assert!(
        result.status.success(),
        "{command:?}: {} {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

fn probe(bin: &Path, command: &str) -> OpenCodeVersion {
    let executable = find_opencode_on_path(&[bin.to_path_buf()]).unwrap();
    assert_eq!(executable, bin.join(command));
    assert_eq!(
        validate_opencode_executable(&executable).unwrap(),
        executable
    );
    let client = ToolEnvironment::Client(Arc::new(BTreeMap::from([(
        "PATH".into(),
        bin.to_str().unwrap().into(),
    )])));
    OpenCodeVersion::detect(&client, None).unwrap()
}

#[test]
#[ignore = "requires npm, rustc and access to create a directory on the Windows CI drive"]
fn windows_opencode_resolves_npm_shim_and_native_executable() {
    let root = tempfile::tempdir().unwrap();
    let package = root.path().join("package");
    fs::create_dir(&package).unwrap();
    fs::write(
        package.join("package.json"),
        r#"{"name":"pap-opencode-fixture","version":"1.0.0","bin":{"opencode":"cli.cjs"}}"#,
    )
    .unwrap();
    fs::write(
        package.join("cli.cjs"),
        "#!/usr/bin/env node\nif (process.argv[2] === '--version') console.log('1.19.6');\n",
    )
    .unwrap();
    let prefix = root.path().join("prefix");
    let npm = which::which("npm.cmd").unwrap();
    run(Command::new(npm)
        .current_dir(root.path())
        .args(["install", "--prefix"])
        .arg(&prefix)
        .args([
            "--offline",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-package-lock",
            "--install-links",
        ])
        .arg(&package));
    assert!(matches!(
        probe(&prefix.join("node_modules/.bin"), "opencode.cmd"),
        OpenCodeVersion::V1
    ));
    println!("npm-generated opencode.cmd resolved and reported OpenCode 1");

    // Reproduce the inherited ACL of a user-created C:\tools installation.
    let drive = env_path("SystemDrive").unwrap().join(r"\");
    let tools = tempfile::Builder::new()
        .prefix("pap-tools-")
        .tempdir_in(drive)
        .unwrap();
    let source = root.path().join("opencode.rs");
    fs::write(
        &source,
        r#"fn main() { assert_eq!(std::env::args().nth(1).as_deref(), Some("--version")); println!("2.4.2"); }"#,
    )
    .unwrap();
    run(Command::new("rustc")
        .current_dir(root.path())
        .arg(&source)
        .arg("-o")
        .arg(tools.path().join("opencode.exe")));
    assert!(matches!(
        probe(tools.path(), "opencode.exe"),
        OpenCodeVersion::V2
    ));
    println!("opencode.exe in a drive-root tools directory resolved and reported OpenCode 2");
}
