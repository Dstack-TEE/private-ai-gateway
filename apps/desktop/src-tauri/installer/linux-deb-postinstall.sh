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

    # Check both APT formats, including folded URIs and disabled deb822 stanzas.
    # A second entry with a different Signed-By can break every APT command.
    uri='@REPO_URL@/apt'
    for source in "${sourcelist:-}" "$sourceparts"*.list "$sourceparts"*.sources; do
        [ -f "$source" ] || continue
        case "$source" in *.sources) deb822=1 ;; *) deb822=0 ;; esac
        found=$(awk -v uri="$uri" -v deb822="$deb822" '
            /^[[:space:]]*#/ { next }
            deb822 {
                if ($0 !~ /^[[:space:]]/ || NF == 0)
                    uris = (tolower($0) ~ /^uris:/)
                if (uris && $0 ~ /^[^[:space:]]/) sub(/^[^:]+:/, "")
            }
            (deb822 && uris) || (!deb822 && ($1 == "deb" || $1 == "deb-src")) {
                for (i = 1; i <= NF && $i !~ /^#/; i++)
                    if ($i == uri || $i == uri "/") { print "yes"; exit }
            }
        ' "$source") || exit 1
        [ -z "$found" ] || exit 0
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
    chmod 0644 "$temporary" && ln -T -- "$temporary" "$target"
)

configure_repository ||
    printf '%s\n' 'private-ai-proxy: could not configure the APT repository' >&2
exit 0
