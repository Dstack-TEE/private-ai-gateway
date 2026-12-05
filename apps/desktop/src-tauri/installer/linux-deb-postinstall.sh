#!/bin/sh
[ "$1" = configure ] || exit 0

if [ -r /usr/share/debconf/confmodule ]; then
    . /usr/share/debconf/confmodule
    if db_get shared/private-ai-proxy/add-repository && [ "$RET" = false ]; then
        exit 0
    fi
fi

configure_repository() (
    keyring='@KEYRING@.gpg'
    [ -r "$keyring" ] || exit 1
    settings=$(apt-config shell sourceparts Dir::Etc::sourceparts/d sourcelist Dir::Etc::sourcelist/f) || exit 1
    eval "$settings"
    [ -n "${sourceparts:-}" ] || exit 1
    target="${sourceparts}private-ai-proxy.sources"
    [ ! -e "$target" ] && [ ! -L "$target" ] || exit 0

    # Treat even commented or disabled matches as existing to avoid a conflicting Signed-By.
    uri='@REPO_URL@/apt'
    for source in "${sourcelist:-}" "$sourceparts"*.list "$sourceparts"*.sources; do
        [ -f "$source" ] || continue
        grep -qF -- "$uri" "$source"
        case $? in
            0) exit 0 ;;
            1) ;;
            *) exit 1 ;;
        esac
    done

    mkdir -p -- "$sourceparts" || exit 1
    temporary=$(mktemp -- "${sourceparts}.private-ai-proxy.XXXXXX") || exit 1
    trap 'rm -f -- "$temporary"' 0
    cat > "$temporary" <<EOF || exit 1
# Created by the Private AI Proxy package
Types: deb
URIs: $uri
Suites: @APT_SUITES@
Components: main
Signed-By: $keyring
EOF
    chmod 0644 "$temporary" && mv -nT -- "$temporary" "$target"
)

configure_repository ||
    printf '%s\n' 'private-ai-proxy: could not configure the APT repository' >&2
exit 0
