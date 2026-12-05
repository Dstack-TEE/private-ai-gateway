#!/usr/bin/env bash
set -euo pipefail

manager="$1"
package="$2"
name=private-ai-proxy-cli
repository=https://pkg.redpill.ai
keyring=/usr/share/keyrings/private-ai-proxy-archive-keyring
export DEBIAN_FRONTEND=noninteractive

case "$manager" in
    apt)
        apt-get update
        apt-get install -y --no-install-recommends ca-certificates curl
        source=/etc/apt/sources.list.d/private-ai-proxy.sources
        command="sudo apt update && sudo apt install --only-upgrade $name"
        install_package() { dpkg -i "$package"; }
        remove_package() { dpkg --purge "$name"; }
        refresh_repo() {
            apt-get -o APT::Update::Error-Mode=any -o Dir::Etc::sourcelist="$1" -o Dir::Etc::sourceparts=- update
        }
        ;;
    dnf)
        source=/etc/yum.repos.d/private-ai-proxy.repo
        command="sudo dnf upgrade --refresh $name"
        refresh_repo() { dnf -y makecache --repo=private-ai-proxy; }
        ;;
    zypper)
        source=/etc/zypp/repos.d/private-ai-proxy.repo
        command="sudo zypper refresh && sudo zypper update $name"
        refresh_repo() { zypper --non-interactive --gpg-auto-import-keys refresh private-ai-proxy; }
        ;;
    *) exit 2 ;;
esac

if [[ "$manager" != apt ]]; then
    install_package() { rpm -U "$package"; }
    remove_package() { rpm -e "$name"; }
fi

echo "Installing a downloaded package with no repository configured"
install_package
test -f "$source"
case "$manager" in
    apt)
        grep -Fx "URIs: $repository/apt" "$source"
        grep -Fx "Signed-By: $keyring.gpg" "$source"
        ;;
    *)
        grep -Fx '[private-ai-proxy]' "$source"
        grep -Fx "gpgkey=file://$keyring.asc" "$source"
        ;;
esac
refresh_repo "$source"
pap update | grep -F "$command"
remove_package
test ! -e "$source"

echo "Installing with a pre-existing repository"
case "$manager" in
    apt)
        manual="${source%/*}/pap-manual.sources"
        mkdir -p /etc/apt/keyrings
        curl -fsSL "$repository/private-ai-proxy-archive-keyring.gpg" -o "/etc/apt/keyrings/${keyring##*/}.gpg"
        curl -fsSL "$repository/apt/private-ai-proxy.sources" -o "$manual"
        ;;
    *)
        manual="${source%/*}/pap-manual.repo"
        curl -fsSL "$repository/rpm/private-ai-proxy.repo" -o "$manual"
        ;;
esac
original=$(sha256sum < "$manual")
install_package
test ! -e "$source"
test "$(sha256sum < "$manual")" = "$original"
if [[ "$manager" == apt ]]; then
    # Load all sources together so APT checks for conflicting Signed-By values.
    apt-get -o APT::Update::Error-Mode=any update
else
    refresh_repo "$manual"
fi
pap update | grep -F "$command"
# Also verify that erase leaves a manually managed file at the default path.
mv "$manual" "$source"
remove_package
test "$(sha256sum < "$source")" = "$original"
rm "$source"

echo "Installing with automatic repository setup disabled"
if [[ "$manager" == apt ]]; then
    printf '%s\n' "$name shared/private-ai-proxy/add-repository boolean false" | debconf-set-selections
else
    mkdir -p /etc/default
    printf '%s\n' 'repo_add_once="false"' > /etc/default/private-ai-proxy
fi
install_package
test ! -e "$source"
remove_package
