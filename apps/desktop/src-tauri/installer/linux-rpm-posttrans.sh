#!/bin/sh
# Expanded %systemd_user_posttrans_with_restart. The new package marks the
# unit so upgrades from packages without a restart scriptlet work as well.
helper=/usr/lib/systemd/systemd-update-helper
[ "$1" -ge 2 ] && [ -x "$helper" ] || exit 0

# EL 9 ships the helper but has no RPM transaction triggers for user units.
if [ -r /etc/os-release ]; then
    . /etc/os-release
    [ "${PLATFORM_ID:-}" != platform:el9 ] || exit 0
fi

"$helper" mark-restart-user-units private-ai-proxy.service || :
