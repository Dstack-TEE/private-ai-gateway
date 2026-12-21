# Native Shell desktop packaging

Run from apps/desktop with NSH 0.10.0 on PATH or set NSH_BIN to the executable. Keep the existing package version, product identity, installer assets and signing configuration in src-tauri. The script passes the release version to NSH and the host and sidecars share PAP_BUILD_VERSION, including the App Store build number.

The installer CLI reads Cargo metadata from `src-tauri`. Its dependency-free library target lets the CLI resolve the package name without creating a desktop binary. On macOS and Windows, `scripts/nsh-package.mjs` stages the NSH runner under that name in a distribution-specific target directory before calling `tauri bundle --no-binary-patching`. Linux packages the runner directly. CI checks the separate `ext/pap-host` workspace and generates the host SBOM from its manifest.

## Build and release

- **macOS** Run `npm run dist -- --bundles app,dmg` with PAP_BUILD_TARGET set to aarch64-apple-darwin or x86_64-apple-darwin. The workflow stages signed bundles under `target/nsh/direct/<target>/release/bundle`, verifies the DMG and notarizes release images. The NSH desktop requires macOS 14. The Direct sidecars also ship in CLI archives and npm packages, so they target macOS 13.
- **Mac App Store** Run `npm run dist:app-store -- --bundles app` with a stable version and APPLE_APP_STORE_BUILD_NUMBER. The temporary project stages `src/`, `assets/tray/` and `src-tauri/icons/icon.png`, resolves local Rust dependencies against their source paths and enables pap-host's mac-app-store feature. The service is the only sidecar. The workflow passes the unsigned universal app under `target/nsh/mac-app-store/universal-apple-darwin/release/bundle/macos` to package-app-store.mjs for sandbox signing and installer creation.
- **Windows** Run `npm run dist -- --bundles nsis`. The installer lands under `target/nsh/direct/release/bundle/nsis`. Passive upgrade tests reuse the staged runner and `target/nsh/direct/release/nsh.bundle.json` to include the NSH bytecode and assets.
- **Linux** Run `npm run dist -- --bundles deb,rpm` with nfpm, GTK 4.14+ and WebKitGTK 6 development packages installed. Native Ubuntu 24.04 x64 and arm64 jobs enforce a glibc 2.39 baseline. The release workflow prepares signing material before packaging. nfpm writes the DEB, RPM and Arch package directly under `release/` and signs the RPM before the updater signer signs the final DEB and RPM. The CLI package step shares the release key. The workflow removes signing material after both builds.

Direct releases use PAP's channel-specific desktop feeds and updater signatures. Keep the NSH updater unset in `nsh.json`. The host must determine the installed Linux package type from package ownership because the NSH runner carries no Tauri bundle marker.

## References

- [NSH packaging and processor selection](https://github.com/longbridge/nsh/blob/v0.10.0/website/docs/packaging.md) and [Linux layout](https://github.com/longbridge/nsh/blob/v0.10.0/crates/nsh-cli/src/linux_store.rs)
- [Tauri CLI binary discovery](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.13.0/crates/tauri-cli/src/interface/rust.rs) and [standalone bundling and updater signatures](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.13.0/crates/tauri-cli/src/bundle.rs)
- [electron-builder prepackaged apps](https://github.com/electron-userland/electron-builder/blob/master/packages/app-builder-lib/src/platformPackager.ts) and [Zed Linux executable and desktop integration](https://github.com/zed-industries/zed/blob/main/script/bundle-linux)
