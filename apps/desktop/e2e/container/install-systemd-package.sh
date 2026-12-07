#!/usr/bin/env bash
set -euo pipefail

row="${PAP_E2E_MATRIX:?PAP_E2E_MATRIX is required}"
action="$1"
version="${2#desktop-v}"
packages="$3"
as_tester=(runuser -u tester -- env HOME=/home/tester)

upgrade_signed_rpm() {
  local package="$1" output status=0
  local policy="${PAP_E2E_RPM_POLICY:-stock}"
  local missing_key='key ID e90a5ec37b792504: NOKEY'
  local release_key=https://raw.githubusercontent.com/Dstack-TEE/private-ai-gateway/main/apps/desktop/packaging/linux-signing-key.asc
  local -a upgrade=(rpm)
  if [[ "$policy" == signature ]]; then
    upgrade+=(--define '_pkgverify_level signature')
  fi
  upgrade+=(-U "$package")

  echo "[$row] rpm -U without pre-importing the release key ($policy policy)"
  output="$(LC_ALL=C "${upgrade[@]}" 2>&1)" || status=$?
  if [[ -n "$output" ]]; then printf '%s\n' "$output"; fi
  echo "[$row] rpm -U exit status: $status ($policy policy)"

  if [[ "$policy" == signature ]]; then
    if [[ "$status" == 0 ]] || ! grep -Eq "does not verify: .*$missing_key$" <<<"$output"; then
      echo '::error::RPM with signature enforcement must reject the upgrade for the missing release key' >&2
      return 1
    fi
    echo 'RPM rejected the upgrade without the signing key. The documented remedy is:'
    echo "sudo rpm --import $release_key"
    rpm --import "$release_key"
    "${upgrade[@]}"
    echo "[$row] rpm -U succeeded after importing the release key (signature policy)"
  else
    if [[ "$status" != 0 ]] || ! grep -Eq "^warning: .*$missing_key$" <<<"$output"; then
      echo '::error::Stock Fedora 43 RPM must upgrade successfully and warn about the missing release key' >&2
      return 1
    fi
    touch /work/rpm-stock-verified
  fi
}

case "$row" in
  *-deb-opencode)
    DEBIAN_FRONTEND=noninteractive apt-get install -y "$packages"/private-ai-proxy-cli-*.deb
    ;;
  *-rpm-bun)
    package="$packages/private-ai-proxy-cli-$version-linux-x64.rpm"
    if [[ "$row" == fedora43-rpm-bun && "$action" == upgrade && -n "${PAP_E2E_PUBLISHED_TAG:-}" ]]; then
      # Read the signature metadata without enforcing verification on the query.
      # The upgrade itself exercises the selected verification policy.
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
    bash /e2e/container/install-pacman-repo.sh "$action" "$packages/private-ai-proxy-cli-$version-linux-x64.pkg.tar.zst"
    ;;
  ubuntu-script-npm)
    channel=stable
    case "$version" in *-beta.*) channel=beta ;; esac
    # The installer runs the extracted CLI to verify its version. /tmp is noexec.
    # shellcheck disable=SC2016
    "${as_tester[@]}" TMPDIR=/var/tmp PATH=/home/tester/.local/bin:/usr/local/bin:/usr/bin:/bin \
      XDG_RUNTIME_DIR="/run/user/$(id -u tester)" \
      bash -ec '
        args=(--channel "$1" --version "$2" --install-dir "$HOME/.local/share/private-ai-proxy-custom" --bin-dir "$HOME/.local/bin")
        if [[ -z "$PAP_E2E_PUBLISHED_TAG" ]]; then
          sh /installers/install-private-ai-proxy.sh "${args[@]}" --verified-checksums "$3/SHA256SUMS"
        else
          installer="$(mktemp)"
          trap '\''rm "$installer"'\'' EXIT
          curl -fsSL -o "$installer" https://redpill.ai/private-ai-proxy/install.sh
          sh "$installer" "${args[@]}"
        fi
      ' _ "$channel" "$version" "$packages"
    ;;
  ubuntu-npm-nvm)
    # shellcheck disable=SC2016
    "${as_tester[@]}" bash -ec '
      . "$HOME/.nvm/nvm.sh"
      nvm use "$1"
      node /e2e/wait-for-npm-tarballs.mjs "$2"
      npm install --global "private-ai-proxy@$2"
    ' _ "$NODE_VERSION" "$version"
    ;;
esac
