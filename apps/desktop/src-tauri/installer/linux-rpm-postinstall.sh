#!/bin/sh
# Older RPM passes the same argument to %posttrans on install and upgrade.
state=/var/lib/rpm-state/private-ai-proxy
if [ "$1" -ge 2 ]; then
    (mkdir -p -- "$state" && touch -- "$state/restart") 2>/dev/null || :
else
    rm -f -- "$state/restart" 2>/dev/null || :
fi

configure_repository() (
    grep -qsE '^[[:space:]]*repo_add_once[[:space:]]*=[[:space:]]*"false"[[:space:]]*($|#)' /etc/default/private-ai-proxy && exit 0

    directory=/etc/yum.repos.d
    if { [ -d /etc/zypp/repos.d ] && command -v zypper >/dev/null 2>&1; } ||
        [ ! -d "$directory" ] ||
        ! { command -v dnf >/dev/null 2>&1 || command -v yum >/dev/null 2>&1; }; then
        printf '%s\n' 'private-ai-proxy: skipping automatic RPM repository setup on a system without DNF or Yum as its package manager' >&2
        exit 0
    fi
    keyring='@KEYRING@.asc'
    [ -r "$keyring" ] || exit 1
    target="$directory/private-ai-proxy.repo"
    [ ! -e "$target" ] && [ ! -L "$target" ] || exit 0
    uri='@REPO_URL@/rpm'

    # Preserve URLs and IDs even when disabled to avoid overriding existing configuration.
    for source in /etc/yum.repos.d/*.repo /etc/zypp/repos.d/*.repo; do
        [ -f "$source" ] || continue
        grep -qF -e "$uri" -e '[private-ai-proxy]' -e '[private-ai-proxy-beta]' -- "$source"
        case $? in
            0) exit 0 ;;
            1) ;;
            *) exit 1 ;;
        esac
    done

    # DNF 4 needs a separate per-repository keyring to verify metadata and can
    # prompt before refresh. Verify downloaded RPMs using the shipped key.
    write_repo() {
        cat <<EOF
[$1]
name=Private AI Proxy $2
baseurl=$uri/$2/\$basearch
enabled=1
type=rpm-md
gpgcheck=1
repo_gpgcheck=0
gpgkey=file://$keyring
EOF
    }

    temporary=$(mktemp -- "$directory/.private-ai-proxy.XXXXXX") || exit 1
    trap 'rm -f -- "$temporary"' 0
    printf '%s\n' '# Created by the Private AI Proxy package' > "$temporary" || exit 1
    write_repo private-ai-proxy stable >> "$temporary" || exit 1
    if [ '@RPM_BETA_REPO@' = yes ]; then
        printf '\n' >> "$temporary" && write_repo private-ai-proxy-beta beta >> "$temporary" || exit 1
    fi
    chmod 0644 "$temporary" && mv -nT -- "$temporary" "$target"
)

configure_repository ||
    printf '%s\n' 'private-ai-proxy: could not configure the RPM repository' >&2
exit 0
