# Shared by the desktop updater and the CLI's printed update command.
set -eu
fingerprint=$1
local_key=$2
key_url=$3
mode=$4
argument=$5

key=
if ! rpmkeys --list "$fingerprint" >/dev/null 2>&1; then
    if [ "$mode" = prepare ]; then
        scratch=$argument
    else
        scratch=$(mktemp -d)
        trap 'rm -r -- "$scratch"' EXIT
    fi
    key=$local_key
    if [ ! -f "$key" ]; then
        key="$scratch/linux-signing-key.asc"
        curl -fsSL --proto '=https' --proto-redir '=https' --max-time 30 -o "$key" -- "$key_url"
    fi
    keys=$(gpg --no-options --batch --homedir "$scratch" --with-colons --show-keys -- "$key")
    # Legacy RPM stores a virtual package named for the primary key's short
    # ID and creation timestamp. Derive both from the verified certificate.
    if ! key_package=$(printf '%s\n' "$keys" | awk -F: -v expected="$fingerprint" '
        $1 == "pub" { primary++; created = $6; next_fingerprint = 1 }
        $1 == "sec" { invalid = 1 }
        $1 == "fpr" && next_fingerprint { actual = $10; next_fingerprint = 0 }
        END {
            if (primary != 1 || invalid || actual != expected || created !~ /^[0-9]+$/) exit 1
            printf "gpg-pubkey-%s-%08x", tolower(substr(actual, length(actual) - 7)), created
        }
    '); then
        echo "The Private AI Proxy RPM key has an unexpected primary fingerprint or timestamp." >&2
        exit 1
    fi
    if rpm -q "$key_package" >/dev/null 2>&1; then
        key=
    fi
fi

if [ "$mode" = prepare ]; then
    printf '%s' "$key"
else
    if [ -n "$key" ]; then
        sudo rpm --import "$key"
    fi
    sudo rpm -U "$argument"
fi
