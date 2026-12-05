#!/usr/bin/env bash
set -euo pipefail

action="${1:?install or upgrade is required}"
package="${2:?Arch package path is required}"
repo=/var/lib/pap-e2e-pacman
export GNUPGHOME=/root/pap-e2e-pacman-signing
gpg=(gpg --batch --pinentry-mode loopback --passphrase '')

case "$action" in
  install)
    install -d -m 0700 "$GNUPGHOME"
    "${gpg[@]}" --quick-generate-key 'Private AI Proxy E2E <e2e@example.test>' ed25519 sign 0
    fingerprint="$(gpg --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10; exit }')"
    pacman-key --init
    gpg --armor --export "$fingerprint" > "$GNUPGHOME/key.asc"
    pacman-key --add "$GNUPGHOME/key.asc"
    pacman-key --lsign-key "$fingerprint"
    mkdir -p "$repo"
    # Keep package downloads inside this disposable container.
    cat > /etc/pacman.conf <<EOF
[options]
Architecture = auto

[private-ai-proxy]
SigLevel = Required DatabaseRequired
Server = file://$repo
EOF
    ;;
  upgrade) ;;
  *) echo "Unknown pacman repository action: $action" >&2; exit 2 ;;
esac

cp -- "$package" "$repo/"
cd "$repo"
file="${package##*/}"
"${gpg[@]}" --detach-sign "$file"
repo-add --include-sigs private-ai-proxy.db.tar.gz "$file"
for extension in db files; do
  alias="private-ai-proxy.$extension"
  rm -- "$alias"
  "${gpg[@]}" --yes --detach-sign --output "$alias.sig" "$alias.tar.gz"
  mv -- "$alias.tar.gz" "$alias"
done

if [[ "$action" == install ]]; then
  pacman -Syu --noconfirm private-ai-proxy-cli
else
  pacman -Syu --noconfirm
fi
