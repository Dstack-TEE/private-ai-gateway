#!/usr/bin/env bash
set -euo pipefail

row="${PAP_E2E_MATRIX:?PAP_E2E_MATRIX is required}"
action="$1"
version="${2#desktop-v}"
packages="$3"
as_tester=(runuser -u tester -- env HOME=/home/tester)

case "$row" in
  ubuntu-deb-opencode)
    DEBIAN_FRONTEND=noninteractive apt-get install -y "$packages"/private-ai-proxy-cli-*.deb
    ;;
  fedora-rpm-bun|fedora43-rpm-bun)
    package=("$packages"/private-ai-proxy-cli-*.rpm)
    if dnf -y "$action" "${package[@]}" > /tmp/pap-dnf.log 2>&1; then
      cat /tmp/pap-dnf.log
    else
      result=$?
      cat /tmp/pap-dnf.log >&2
      if [[ "$row" == fedora43-rpm-bun && "$action" == upgrade ]]; then
        rpmkeys --checksig --verbose "${package[@]}" > /tmp/pap-rpm-signature.log 2>&1 || true
        cat /tmp/pap-rpm-signature.log >&2
        if grep -Eiq 'NOKEY|public key.*(not installed|not available)|no key' /tmp/pap-dnf.log /tmp/pap-rpm-signature.log; then
          echo 'RPM signing key missing. Run the documented one-time import before retrying:' >&2
          echo 'sudo rpm --import https://raw.githubusercontent.com/Dstack-TEE/private-ai-gateway/main/apps/desktop/packaging/linux-signing-key.asc' >&2
        fi
      fi
      exit "$result"
    fi
    ;;
  arch-pacman-opencode)
    pacman -U --noconfirm "$packages"/private-ai-proxy-cli-*.pkg.tar.zst
    ;;
  ubuntu-script-npm)
    channel=stable
    case "$version" in *-beta.*) channel=beta ;; esac
    # The installer runs the extracted CLI to verify its version. /tmp is noexec.
    "${as_tester[@]}" TMPDIR=/var/tmp PATH=/home/tester/.local/bin:/usr/local/bin:/usr/bin:/bin \
      bash -ec '
        installer="$(mktemp)"
        trap '\''rm "$installer"'\'' EXIT
        curl -fsSL -o "$installer" https://redpill.ai/private-ai-proxy/install.sh
        sh "$installer" --channel "$1" --version "$2" --install-dir "$HOME/.local/share/private-ai-proxy-custom" --bin-dir "$HOME/.local/bin"
      ' _ "$channel" "$version"
    ;;
  ubuntu-npm-nvm)
    "${as_tester[@]}" bash -ec '
      . "$HOME/.nvm/nvm.sh"
      nvm use "$1"
      npm install --global "private-ai-proxy@$2"
    ' _ "$NODE_VERSION" "$version"
    ;;
esac
