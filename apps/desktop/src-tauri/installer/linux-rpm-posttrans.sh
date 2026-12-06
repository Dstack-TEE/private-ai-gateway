#!/bin/sh
state=/var/lib/rpm-state/private-ai-proxy
[ -f "$state/restart" ] || exit 0
rm -f -- "$state/restart" 2>/dev/null || exit 0
rmdir -- "$state" 2>/dev/null || :
/usr/libexec/private-ai-proxy/restart-user-service || :
