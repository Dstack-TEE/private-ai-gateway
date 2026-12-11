#!/bin/sh
# On upgrades RPM passes a nonzero number of remaining package instances.
[ "$1" = 0 ] || exit 0
state=/var/lib/rpm-state/private-ai-proxy
rm -f -- "$state/restart" 2>/dev/null || :
rmdir -- "$state" 2>/dev/null || :
[ ! -e '@KEYRING@.asc' ] || exit 0

target=/etc/yum.repos.d/private-ai-proxy.repo
if [ -f "$target" ] && [ ! -L "$target" ] &&
    grep -Fxq '# Created by the Private AI Proxy package' "$target"; then
    rm -f -- "$target" ||
        printf '%s\n' "private-ai-proxy: could not remove $target" >&2
fi
exit 0
