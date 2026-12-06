#!/bin/sh
mode=${1:-reload}
# The systemd runtime directory is the test used by sd_booted(). Unlike
# systemd-notify --booted, it also works on older DEB and RPM systems.
if [ ! -d /run/systemd/system ] || /usr/bin/systemd-detect-virt --chroot 2>/dev/null; then
    exit 0
fi

managers=$(/usr/bin/timeout -k 1s 5s /usr/bin/systemctl list-units --state=running \
    --plain --no-legend 'user@*.service' </dev/null 2>/dev/null) || exit 0
[ -n "$managers" ] || exit 0

while read -r manager _; do
    case "$manager" in user@*.service) ;; *) continue ;; esac
    uid=${manager#user@}
    uid=${uid%.service}
    case "$uid" in ''|*[!0-9]*) continue ;; esac
    (
        # Pacman already reloads user managers. DEB and RPM need a reload
        # here, before asking the manager to use the installed unit.
        if [ "$mode" = reload ]; then
            /usr/bin/timeout -k 1s 5s /usr/bin/systemctl --user --machine="$uid@.host" daemon-reload || exit 0
        fi
        /usr/bin/timeout -k 1s 5s /usr/bin/systemctl --user --machine="$uid@.host" \
            --no-block try-restart private-ai-proxy.service
    ) </dev/null >/dev/null 2>&1 &
done <<EOF
$managers
EOF
wait

if [ "$mode" = pacman ] && [ -e /usr/bin/private-ai-proxy-desktop ]; then
    printf '%s\n' 'Reopen any open Private AI Proxy desktop app to finish the upgrade.'
fi
