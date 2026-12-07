#!/usr/bin/env bash
set -euo pipefail
mkdir -p release
app_bundle="$(find "$PAP_BUNDLE_DIR/macos" -type d -name '*.app' -print -quit)"
dmg="$(find "$PAP_BUNDLE_DIR/dmg" -type f -name '*.dmg' -print -quit)"
test -d "$app_bundle"
test -f "$dmg"
test -f "$app_bundle/Contents/Resources/Assets.car"
test -f "$app_bundle/Contents/Resources/icon.icns"
test "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIconName' "$app_bundle/Contents/Info.plist")" = Icon
codesign --verify --deep --strict --verbose=2 "$app_bundle"
codesign_details="$(codesign --display --verbose=4 "$app_bundle" 2>&1)"
if [[ -n "$RELEASE_CHANNEL" ]]; then
  grep -q '^Authority=Developer ID Application:' <<<"$codesign_details"
  if grep -q '^Signature=adhoc$' <<<"$codesign_details"; then
    echo 'Production package was signed ad-hoc instead of with Developer ID'
    exit 1
  fi
  xcrun stapler validate "$app_bundle"
  xcrun stapler validate "$dmg"
  spctl --assess --type execute --verbose=4 "$app_bundle"
  spctl --assess --type open --context context:primary-signature --verbose=4 "$dmg"
else
  grep -q '^Signature=adhoc$' <<<"$codesign_details"
fi
registration_home="$(mktemp -d "$RUNNER_TEMP/pap-registration.XXXXXX")"
registration_log="$RUNNER_TEMP/private-ai-proxy-registration.log"
registration_stop_log="$RUNNER_TEMP/private-ai-proxy-registration-stop.log"
registration_pid=
isolated() { HOME="$registration_home" PRIVATE_AI_PROXY_HOME="$registration_home" "$@"; }
# Waits up to five seconds for the packaged app to exit.
registration_exited() {
  for _ in {1..50}; do
    kill -0 "$registration_pid" 2>/dev/null || return 0
    sleep 0.1
  done
  return 1
}
cleanup_registration() {
  local status=$?
  trap - EXIT
  if [[ -n "$registration_pid" ]]; then
    kill -TERM "$registration_pid" 2>/dev/null || true
    registration_exited || kill -KILL "$registration_pid" 2>/dev/null || true
    if registration_exited; then
      wait "$registration_pid" 2>/dev/null || true
    else
      echo 'Packaged app did not exit during registration smoke cleanup.' >&2
      status=1
    fi
  fi
  if pgrep -f -- "$app_bundle/Contents/MacOS/private-ai-proxy-desktop" >&2; then
    echo 'A packaged app process survived the registration smoke.' >&2
    status=1
  fi
  if isolated "$app_bundle/Contents/MacOS/private-ai-proxy" --yes service stop >"$registration_stop_log" 2>&1; then
    rm -rf "$registration_home"
  else
    echo "Packaged backend cleanup failed; isolated state retained at $registration_home" >&2
    cat "$registration_log" >&2 || true
    cat "$registration_stop_log" >&2 || true
    status=1
  fi
  rm -f "$registration_log" "$registration_stop_log"
  return "$status"
}
trap cleanup_registration EXIT
isolated "$app_bundle/Contents/MacOS/private-ai-proxy" --json cli status | jq -e '.installed == false'
# A simple command, not a function, so that $! is the app itself.
HOME="$registration_home" PRIVATE_AI_PROXY_HOME="$registration_home" \
  "$app_bundle/Contents/MacOS/private-ai-proxy-desktop" >"$registration_log" 2>&1 &
registration_pid=$!
for _ in {1..100}; do
  [[ -L "$registration_home/.local/bin/private-ai-proxy" ]] && break
  if ! kill -0 "$registration_pid" 2>/dev/null; then
    cat "$registration_log"
    exit 1
  fi
  sleep 0.1
done
cli="$(realpath "$app_bundle/Contents/MacOS/private-ai-proxy")"
read -r -a aliases <<< "$PAP_ALIASES"
for command in private-ai-proxy "${aliases[@]}"; do
  test -L "$registration_home/.local/bin/$command"
  test "$(readlink "$registration_home/.local/bin/$command")" = "$cli"
done
isolated "$app_bundle/Contents/MacOS/private-ai-proxy" --json cli status | jq -e '.installed == true'
kill -0 "$registration_pid"
cleanup_registration
hdiutil verify "$dmg"
node scripts/verify-dmg-layout.mjs "$dmg"
base="private-ai-proxy-${VERSION}-macos-$PAP_CLI_ARCH"
cp "$dmg" "release/$base.dmg"
if [[ -n "$RELEASE_CHANNEL" ]]; then
  updater="$(find "$PAP_BUNDLE_DIR/macos" -maxdepth 1 -name '*.app.tar.gz' -print -quit)"
  test -n "$updater"
  mv "$updater" "release/$base.app.tar.gz"
  mv "$updater.sig" "release/$base.app.tar.gz.sig"
fi
