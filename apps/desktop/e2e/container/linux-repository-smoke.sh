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
        ;;
    zypper)
        source=/etc/zypp/repos.d/private-ai-proxy.repo
        command="sudo zypper refresh && sudo zypper update $name"
        ;;
    *) exit 2 ;;
esac

if [[ "$manager" != apt ]]; then
    install_package() { rpm -U "$package"; }
    remove_package() { rpm -e "$name"; }
fi

echo "Installing a downloaded package with no repository configured"
install_package
case "$manager" in
    apt)
        grep -Fx "URIs: $repository/apt" "$source"
        grep -Fx "Signed-By: $keyring.gpg" "$source"
        refresh_repo "$source"
        ;;
    dnf)
        grep -Fx '[private-ai-proxy]' "$source"
        grep -Fx "gpgkey=file://$keyring.asc" "$source"
        grep -Fx 'gpgcheck=1' "$source"
        grep -Fx 'repo_gpgcheck=0' "$source"
        dnf --repo=private-ai-proxy makecache </dev/null
        status=0
        dnf --repo=private-ai-proxy check-update </dev/null || status=$?
        [[ "$status" == 0 || "$status" == 100 ]]
        ;;
    zypper)
        test ! -e "$source"
        test ! -e /etc/yum.repos.d/private-ai-proxy.repo
        repos=$(zypper --non-interactive --no-refresh repos)
        [[ "$repos" != *private-ai-proxy* ]]
        ;;
esac
if [[ "$manager" != zypper ]]; then
    pap update | grep -F "$command"
fi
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
case "$manager" in
    apt)
        # Load all sources together so APT checks for conflicting Signed-By values.
        apt-get indextargets --no-release-info >/dev/null
        refresh_repo "$manual"
        ;;
    dnf) dnf -y --repo=private-ai-proxy makecache ;;
    zypper)
        curl -fsSL "$repository/key.asc" -o /tmp/pap-key.asc
        rpm --import /tmp/pap-key.asc
        zypper --non-interactive refresh private-ai-proxy </dev/null
        ;;
esac
pap update | grep -F "$command"
# Also verify that erase leaves a manually managed file at the default path.
mv "$manual" "$source"
remove_package
test "$(sha256sum < "$source")" = "$original"
rm "$source"

if [[ "$manager" == zypper ]]; then exit 0; fi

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

if [[ "$manager" == dnf ]]; then
    echo "Installing a signed package from the configured DNF repository"
    rm /etc/default/private-ai-proxy
    install_package
    installed=$(rpm -q --qf '%{VERSION}-%{RELEASE}' "$name")
    available=$(dnf -q --repo=private-ai-proxy repoquery --latest-limit=1 --qf '%{version}-%{release}' "$name")
    if [[ "$installed" == "$available" ]]; then
        dnf -y --repo=private-ai-proxy reinstall "$name"
    else
        dnf -y --repo=private-ai-proxy distro-sync "$name"
    fi
    test "$(rpm -q --qf '%{VERSION}-%{RELEASE}' "$name")" = "$available"
fi
