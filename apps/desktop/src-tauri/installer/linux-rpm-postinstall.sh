#!/bin/sh
configure_repository() (
    keyring='@KEYRING@.asc'
    [ -r "$keyring" ] || exit 1
    defaults=/etc/default/private-ai-proxy
    if [ -f "$defaults" ] &&
        grep -Eq '^[[:space:]]*repo_add_once[[:space:]]*=[[:space:]]*"false"[[:space:]]*($|#)' "$defaults"; then
        exit 0
    fi

    if command -v zypper >/dev/null 2>&1 && [ -d /etc/zypp/repos.d ]; then
        directory=/etc/zypp/repos.d
    elif [ -d /etc/yum.repos.d ]; then
        directory=/etc/yum.repos.d
    else
        exit 0
    fi
    target="$directory/private-ai-proxy.repo"
    [ ! -e "$target" ] && [ ! -L "$target" ] || exit 0
    uri='@REPO_URL@/rpm'

    # Preserve a known ID even when disabled to avoid duplicating it.
    existing_repo() (
        set -f
        enabled=1
        matching_url=0
        in_baseurl=0
        while read -r line || [ -n "$line" ]; do
            case "$line" in
                ''|\#*|\;*) continue ;;
                '[private-ai-proxy]'|'[private-ai-proxy-beta]') exit 0 ;;
                \[*)
                    [ "$enabled:$matching_url" != 1:1 ] || exit 0
                    enabled=1
                    matching_url=0
                    in_baseurl=0
                    ;;
                enabled[[:space:]=]*)
                    set -- ${line#*=}
                    case "${1:-}" in 0|[Ff][Aa][Ll][Ss][Ee]|[Nn][Oo]|[Oo][Ff][Ff]) enabled=0 ;; *) enabled=1 ;; esac
                    in_baseurl=0
                    ;;
                baseurl[[:space:]=]*)
                    in_baseurl=1
                    line=${line#*=}
                    ;;
                *=*) in_baseurl=0 ;;
            esac
            [ "$in_baseurl" = 1 ] || continue
            for url in $line; do
                case "$url" in
                    \#*|\;*) break ;;
                    "$uri"|"$uri"/*) matching_url=1 ;;
                esac
            done
        done
        [ "$enabled:$matching_url" = 1:1 ]
    )

    # Read both directories without invoking a package manager in its transaction.
    for source in /etc/yum.repos.d/*.repo /etc/zypp/repos.d/*.repo; do
        [ -f "$source" ] || continue
        [ -r "$source" ] || exit 1
        if existing_repo < "$source"; then exit 0; fi
    done

    write_repo() {
        cat <<EOF
[$1]
name=Private AI Proxy $2
baseurl=$uri/$2/\$basearch
enabled=1
autorefresh=1
type=rpm-md
gpgcheck=1
repo_gpgcheck=1
pkg_gpgcheck=1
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
    chmod 0644 "$temporary" && ln -T -- "$temporary" "$target"
)

configure_repository ||
    printf '%s\n' 'private-ai-proxy: could not configure the RPM repository' >&2
exit 0
