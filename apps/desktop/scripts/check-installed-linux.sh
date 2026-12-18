#!/usr/bin/env bash
set -euo pipefail
deb="release/private-ai-proxy-${VERSION}-linux-$PAP_CLI_ARCH.deb"
package=$(dpkg-deb -f "$deb" Package)
if dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -q 'install ok installed'; then
  echo 'Refusing to replace an existing installation'
  exit 1
fi
scratch=$(mktemp -d "$RUNNER_TEMP/pap-installed.XXXXXX")
read -r -a binaries <<< "$PAP_BINARIES"
read -r -a aliases <<< "$PAP_ALIASES"
cleanup() {
  local status=$?
  if dpkg-query -W "$package" >/dev/null 2>&1; then
    sudo apt-get remove -y "$package" || status=1
  fi
  for binary in private-ai-proxy-desktop "${binaries[@]}" "${aliases[@]}"; do
    if [[ -e "/usr/bin/$binary" ]]; then status=1; fi
  done
  rm -rf "$scratch"
  return "$status"
}
trap cleanup EXIT
# Replay the in-app updater's transaction over the published stable
# package. The updater stops its own backend first: packages up to
# 0.1.7-beta.n refuse to upgrade while another of their processes runs.
cp "$RUNNER_TEMP/desktop-stable-feed.json" "$scratch/latest.json"
stable_url="$(jq -er --arg target "linux-$(uname -m)-deb" '.platforms[$target].url' "$scratch/latest.json")"
curl -fsSL -o "$scratch/stable.deb" "$stable_url"
sudo apt-get install -y "$scratch/stable.deb"
sudo dpkg -i "$deb"
test "$(dpkg-query -W -f='${Version}' "$package")" = "$(dpkg-deb -f "$deb" Version)"
test -s /usr/lib/org.dstack.private-ai-proxy/nsh/bundle.nshc
test -s /usr/lib/org.dstack.private-ai-proxy/nsh/app.json
/usr/bin/pap --json cli status | jq -e '.installed and .systemManaged' >/dev/null
node scripts/packaged-sidecars-smoke.mjs /usr/bin
# Install again over the running app and backend, as later in-app updates do.
xvfb-run -a dbus-run-session -- node scripts/native-backend-smoke.mjs /usr/bin sudo dpkg -i "$deb"
