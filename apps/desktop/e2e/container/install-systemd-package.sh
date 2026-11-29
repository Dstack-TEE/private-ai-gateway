#!/usr/bin/env bash
set -euo pipefail

row="${PAP_E2E_MATRIX:?PAP_E2E_MATRIX is required}"
action="$1"
version="${2#desktop-v}"
packages="$3"
as_tester=(runuser -u tester -- env HOME=/home/tester)

upgrade_signed_rpm() {
  local package="$1" output status=0
  local release_key=https://raw.githubusercontent.com/Dstack-TEE/private-ai-gateway/main/apps/desktop/packaging/linux-signing-key.asc
  echo "[$row] rpm -U $package without pre-importing the release key"
  output="$(LC_ALL=C rpm -U "$package" 2>&1)" || status=$?
  if [[ -n "$output" ]]; then printf '%s\n' "$output"; fi
  echo "[$row] rpm -U exit status: $status"
  if [[ "$status" == 0 ]]; then
    echo 'rpm -U succeeded without the key. The documented missing-key rejection did not occur.' \
      > /work/rpm-upgrade-failure
  elif grep -Eiq 'NOKEY|public key.*(not installed|not available)|no key' <<<"$output"; then
    echo 'rpm -U failed without the signing key. The documented remedy is:' >&2
    echo "sudo rpm --import $release_key" >&2
    echo 'rpm -U rejected the signed upgrade without the key. The lifecycle was checked after importing it.' \
      > /work/rpm-upgrade-failure
    rpm --import "$release_key"
    rpm -U "$package"
  else
    return "$status"
  fi
}

case "$row" in
  ubuntu-deb-opencode)
    DEBIAN_FRONTEND=noninteractive apt-get install -y "$packages"/private-ai-proxy-cli-*.deb
    ;;
  fedora-rpm-bun|fedora43-rpm-bun)
    package="$packages/private-ai-proxy-cli-$version-linux-x64.rpm"
    if [[ "$row" == fedora43-rpm-bun && "$action" == upgrade && -n "${PAP_E2E_PUBLISHED_TAG:-}" ]]; then
      # Read the signature metadata without enforcing verification on the query.
      # The upgrade itself uses RPM's stock verification policy.
      signature="$(rpm -qp --nosignature --queryformat '%|OPENPGP?{signed}:{unsigned}|' "$package")"
      if [[ "$signature" == signed ]]; then
        upgrade_signed_rpm "$package"
        exit 0
      fi
      echo "[$row] Published target is unsigned, using the local-file DNF upgrade"
    fi
    dnf -y "$action" "$package"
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
