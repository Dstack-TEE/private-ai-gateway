# Native Shell desktop packaging

Run from apps/desktop with NSH 0.10.0 on PATH or set NSH_BIN to the executable. Keep the existing package version, product identity, installer assets and signing configuration in src-tauri. The script passes the release version to NSH and the host and sidecars share PAP_BUILD_VERSION, including the App Store build number.

## Integration hooks

- Set npm dist to `node scripts/nsh-package.mjs` and dist:app-store to the same command with `--distribution mac-app-store`. Keep build:web producing runtime/web-dist/index.html and retain @tauri-apps/cli for installer generation and update signatures.
- Set nsh.json entry under src/, schemes to ["org.dstack.private-ai-proxy"], singleInstance to true and dependencies.pap-host to a local path with macos, windows and linux targets. Leave updater unset. Expose the host feature mac-app-store forwarding to desktop-core/mac-app-store. The Store build stages src/ with its own manifest and enables this feature. Keep any relative UI imports inside src/.
- Keep existing direct release environment variables, updater keys and channel-specific endpoints. The host handles feed selection, verification and installation. On Linux it must select the deb or rpm target for the installed package. The NSH executable carries no Tauri bundle marker.

## CI

- **macOS** Use the matrix PAP_BUILD_TARGET and `--bundles app,dmg`. Set PAP_BUNDLE_DIR to the absolute path of target/nsh/direct/$PAP_BUILD_TARGET/release/bundle. Keep the direct signing, DMG verification, notarization and feed steps. The minimum deployment target is 14.0.
- **Mac App Store** Use `--bundles app`. Pass the unsigned universal app in target/nsh/mac-app-store/universal-apple-darwin/release/bundle/macos to package-app-store.mjs with the existing profile and identities. The service is the only sidecar. Keep the stable version and APPLE_APP_STORE_BUILD_NUMBER gates.
- **Windows** Use `--bundles nsis` and target/nsh/direct/release/bundle. For the passive upgrade test set CARGO_TARGET_DIR to the absolute path of target/nsh/direct and add `--config target/nsh/direct/release/nsh.bundle.json` before the test version override. This includes the bytecode and assets in both installers.
- **Linux** Use native x64 and arm64 runners with GTK 4.14+ and WebKitGTK 6 development packages. Align the glibc check and install smoke images with the new build baseline. Install nfpm and prepare Linux signing before dist. Run `--bundles deb,rpm` once. It writes the final DEB, RPM, Arch package and configured updater signatures directly under release/. Remove the subsequent package-linux.mjs invocation. Align linuxPackages.desktop.depends.archlinux for AUR generation with gtk4>=4.14 and webkitgtk-6.0.

## References

- [NSH packaging and processor selection](https://github.com/longbridge/nsh/blob/v0.10.0/website/docs/packaging.md) and [Linux layout](https://github.com/longbridge/nsh/blob/v0.10.0/crates/nsh-cli/src/linux_store.rs)
- [Tauri standalone bundling and updater signatures](https://github.com/tauri-apps/tauri/blob/dev/crates/tauri-cli/src/bundle.rs)
- [electron-builder prepackaged apps](https://github.com/electron-userland/electron-builder/blob/master/packages/app-builder-lib/src/platformPackager.ts) and [Zed Linux executable and desktop integration](https://github.com/zed-industries/zed/blob/main/script/bundle-linux)
