# Verify the tagged release asset before invoking the installer or apt.
set -eu
release=$1
key_url=$2
fingerprint=$3
asset=$4
shift 4

scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
cd "$scratch"
scratch=$PWD
download() {
    curl -fsSL --proto '=https' --proto-redir '=https' --max-time 120 -o "$1" -- "$2"
}

download release-key.asc "$key_url"
download SHA256SUMS "$release/SHA256SUMS"
download SHA256SUMS.asc "$release/SHA256SUMS.asc"
gpg --no-options --batch --homedir "$PWD" --dearmor --output release-key.gpg release-key.asc
status=$(gpgv --homedir "$PWD" --keyring "$PWD/release-key.gpg" --status-fd 1 SHA256SUMS.asc SHA256SUMS)
if ! printf '%s\n' "$status" | awk -v key="$fingerprint" '
    $1 == "[GNUPG:]" && $2 == "VALIDSIG" && $NF == key { valid = 1 }
    END { exit !valid }
'; then
    echo "SHA256SUMS was not signed by the Private AI Proxy release key" >&2
    exit 1
fi

download "$asset" "$release/$asset"
checksum=$(awk -v asset="$asset" '
    NF == 2 && $2 == asset && length($1) == 64 && $1 ~ /^[0-9a-fA-F]+$/ {
        print $1 "  " $2
        matches++
    }
    END { exit !(matches == 1) }
' SHA256SUMS)
if command -v sha256sum >/dev/null 2>&1; then
    printf '%s\n' "$checksum" | sha256sum --check
else
    printf '%s\n' "$checksum" | shasum -a 256 --check
fi
"$@"
