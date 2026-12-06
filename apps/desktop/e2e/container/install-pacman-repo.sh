#!/usr/bin/env bash
set -euo pipefail

action="${1:?install or upgrade is required}"
package="${2:?Arch package path is required}"
repo=/var/lib/pap-e2e-pacman
export GNUPGHOME=/root/pap-e2e-pacman-signing
gpg=(gpg --batch --pinentry-mode loopback --passphrase '')

case "$action" in
  install|upgrade) ;;
  *) echo "Unknown pacman repository action: $action" >&2; exit 2 ;;
esac

if [[ "$action" == install && ! -r "$GNUPGHOME/key.asc" ]]; then
    install -d -m 0700 "$GNUPGHOME"
    "${gpg[@]}" --quick-generate-key 'Private AI Proxy E2E <e2e@example.test>' ed25519 sign 0
    fingerprint="$(gpg --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10; exit }')"
    pacman-key --init
    gpg --armor --export "$fingerprint" > "$GNUPGHOME/key.asc"
    pacman-key --add "$GNUPGHOME/key.asc"
    pacman-key --lsign-key "$fingerprint"
    mkdir -p "$repo"
    # Keep the distro repositories available for the desktop dependencies.
    cat >> /etc/pacman.conf <<EOF

[private-ai-proxy]
SigLevel = Required DatabaseRequired
Server = file://$repo
EOF
fi

cp -- "$package" "$repo/"
cd "$repo"
file="${package##*/}"
name="$(pacman -Qpq "$file")"
"${gpg[@]}" --yes --detach-sign "$file"
repo-add --include-sigs private-ai-proxy.db.tar.gz "$file"
for extension in db files; do
  alias="private-ai-proxy.$extension"
  rm -- "$alias"
  "${gpg[@]}" --yes --detach-sign --output "$alias.sig" "$alias.tar.gz"
  mv -- "$alias.tar.gz" "$alias"
done

expected=0
if [[ "$action" == install ]]; then
  # Fresh and previous-version fixtures can publish different signed
  # databases in the same second. Refresh both the database and signature.
  pacman -Syyu --noconfirm "$name" 2>&1 | tee /tmp/pap-pacman.log
else
  pacman -Syu --noconfirm 2>&1 | tee /tmp/pap-pacman.log
  # Older published packages may print the reminder even for the CLI.
  if [[ -n "$PAP_E2E_PUBLISHED_TAG" ]]; then exit 0; fi
  if [[ "$name" == private-ai-proxy ]]; then expected=1; fi
fi
actual="$(grep -Fc 'Reopen any open Private AI Proxy desktop app to finish the upgrade.' /tmp/pap-pacman.log || true)"
if [[ "$actual" != "$expected" ]]; then
  echo "Expected $expected desktop reopen reminders, found $actual" >&2
  exit 1
fi
