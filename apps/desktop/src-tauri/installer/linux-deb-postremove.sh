#!/bin/sh
case "$1" in remove|purge) ;; *) exit 0 ;; esac

remove_repository() {
    # A replacement package can already own the shared keyring. Without it,
    # an active source would cause apt update to fail after ordinary removal.
    [ ! -e '@KEYRING@.gpg' ] || return 0
    settings=$(apt-config shell sourceparts Dir::Etc::sourceparts/d) || return 1
    eval "$settings"
    [ -n "${sourceparts:-}" ] || return 1
    target="${sourceparts}private-ai-proxy.sources"
    if [ -f "$target" ] && [ ! -L "$target" ] &&
        grep -Fxq '# Created by the Private AI Proxy package' "$target"; then
        rm -f -- "$target"
    fi
}

remove_repository ||
    printf '%s\n' 'private-ai-proxy: could not remove the APT repository' >&2

if [ "$1" = purge ] && [ -r /usr/share/debconf/confmodule ]; then
    . /usr/share/debconf/confmodule
    db_purge || true
fi
exit 0
