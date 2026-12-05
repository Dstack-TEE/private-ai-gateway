#!/bin/sh
# On upgrades RPM passes a nonzero number of remaining package instances.
[ "$1" = 0 ] && [ ! -e '@KEYRING@.asc' ] || exit 0

for target in /etc/yum.repos.d/private-ai-proxy.repo /etc/zypp/repos.d/private-ai-proxy.repo; do
    if [ -f "$target" ] && [ ! -L "$target" ] &&
        grep -Fxq '# Created by the Private AI Proxy package' "$target"; then
        rm -f -- "$target" ||
            printf '%s\n' "private-ai-proxy: could not remove $target" >&2
    fi
done
exit 0
