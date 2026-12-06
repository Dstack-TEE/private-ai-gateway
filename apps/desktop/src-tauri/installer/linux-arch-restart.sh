#!/bin/sh
# The alpm hook runs after 30-systemd-daemon-reload-user.hook.
if /usr/bin/systemd-detect-virt --chroot 2>/dev/null || ! /usr/bin/systemd-notify --booted 2>/dev/null; then
    exit 0
fi

managers=$(/usr/bin/timeout -k 1s 5s /usr/bin/systemctl list-units --state=running \
    --plain --no-legend 'user@*.service' 2>/dev/null) || exit 0
[ -n "$managers" ] || exit 0

while read -r manager _; do
    case "$manager" in user@*.service) ;; *) continue ;; esac
    uid=${manager#user@}
    uid=${uid%.service}
    case "$uid" in ''|*[!0-9]*) continue ;; esac
    # Bound the client call and let the user manager wait for the backend drain.
    /usr/bin/timeout -k 1s 5s /usr/bin/systemctl --user --machine="$uid@.host" \
        --no-block try-restart private-ai-proxy.service </dev/null >/dev/null 2>&1 &
done <<EOF
$managers
EOF
wait

printf '%s\n' 'Reopen any open Private AI Proxy desktop app to finish the upgrade.'
