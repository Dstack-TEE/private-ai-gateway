#!/bin/sh
set -eu

REPOSITORY="Dstack-TEE/private-ai-gateway"
# This installer runs standalone. CI checks these against packaging/distribution.json.
BINARIES="private-ai-proxy private-ai-proxy-service private-ai-proxy-helper"
ALIASES="pap aci"
COMMANDS="private-ai-proxy $ALIASES"
CHANNEL="stable"
VERSION=""
INSTALL_DIR="${XDG_DATA_HOME:-${HOME:?HOME is required}/.local/share}/private-ai-proxy"
BIN_DIR="${HOME}/.local/bin"
SKIP_SERVICE_STOP=false
VERIFIED_CHECKSUMS=""

usage() {
  cat <<'USAGE'
Install the Private AI Proxy CLI for the current user.

Usage:
  install-private-ai-proxy.sh [options]

Options:
  --channel stable|beta  Release channel for discovery and version validation.
  --version VERSION      Install an exact published version.
  --install-dir PATH     Versioned installation root.
  --bin-dir PATH         Directory for private-ai-proxy, pap, and aci links.
  --skip-service-stop    Used by pap update after it stops and locks the background service.
  -h, --help             Show this help.

The installer does not require root and never edits shell startup files.
USAGE
}

fail() {
  printf 'private-ai-proxy installer: %s\n' "$*" >&2
  exit 1
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --channel)
      [ "$#" -ge 2 ] || fail "--channel requires a value"
      CHANNEL=$2
      shift 2
      ;;
    --channel=*) CHANNEL=${1#*=}; shift ;;
    --version)
      [ "$#" -ge 2 ] || fail "--version requires a value"
      VERSION=$2
      shift 2
      ;;
    --version=*) VERSION=${1#*=}; shift ;;
    --install-dir)
      [ "$#" -ge 2 ] || fail "--install-dir requires a value"
      INSTALL_DIR=$2
      shift 2
      ;;
    --install-dir=*) INSTALL_DIR=${1#*=}; shift ;;
    --bin-dir)
      [ "$#" -ge 2 ] || fail "--bin-dir requires a value"
      BIN_DIR=$2
      shift 2
      ;;
    --bin-dir=*) BIN_DIR=${1#*=}; shift ;;
    --skip-service-stop) SKIP_SERVICE_STOP=true; shift ;;
    --verified-checksums)
      [ "$#" -ge 2 ] || fail "--verified-checksums requires a path"
      VERIFIED_CHECKSUMS=$2
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    *) fail "unknown option: $1" ;;
  esac
done

case "$CHANNEL" in
  stable|beta) ;;
  *) fail "channel must be stable or beta" ;;
esac
case "$INSTALL_DIR" in /*) ;; *) fail "--install-dir must be an absolute path" ;; esac
case "$BIN_DIR" in /*) ;; *) fail "--bin-dir must be an absolute path" ;; esac
command -v curl >/dev/null 2>&1 || fail "curl is required"
command -v tar >/dev/null 2>&1 || fail "tar is required"

curl_get() {
  curl --fail --silent --show-error --location --retry 3 --connect-timeout 10 --max-time 120 --proto '=https' --tlsv1.2 "$@"
}

if [ -z "$VERSION" ]; then
  if [ "$CHANNEL" = stable ]; then
    latest=$(curl_get --head --output /dev/null --write-out '%{url_effective}' "https://github.com/$REPOSITORY/releases/latest") || fail "cannot resolve the latest stable release"
    VERSION=${latest#"https://github.com/$REPOSITORY/releases/tag/desktop-v"}
  else
    VERSION=$(curl_get "https://github.com/$REPOSITORY/releases/download/desktop-updates-beta/latest-version") || fail "cannot read the beta release feed; use --version to select a published release"
  fi
fi

case "$VERSION" in *[!0-9.beta-]*) fail "invalid version $VERSION" ;; esac
if [ "$CHANNEL" = stable ]; then
  printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || fail "version $VERSION does not match the stable channel"
else
  printf '%s' "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?$' || fail "version $VERSION does not match the beta channel"
fi

case "$(uname -s)" in
  Darwin) PLATFORM=macos ;;
  Linux) PLATFORM=linux ;;
  *) fail "supported operating systems are macOS and Linux" ;;
esac
case "$(uname -m)" in
  arm64|aarch64) ARCH=arm64 ;;
  x86_64|amd64) ARCH=x64 ;;
  *) fail "supported architectures are arm64 and x86_64" ;;
esac

BASE="private-ai-proxy-cli-$VERSION-$PLATFORM-$ARCH"
ARCHIVE="$BASE.tar.gz"
RELEASE_URL="https://github.com/$REPOSITORY/releases/download/desktop-v$VERSION"
TMP_ROOT=${TMPDIR:-/tmp}
TEMP_DIR=$(mktemp -d "$TMP_ROOT/private-ai-proxy-install.XXXXXX") || fail "cannot create a temporary directory"
STAGE_DIR=""
RECEIPT_TEMP=""
cleanup() {
  if [ -n "$STAGE_DIR" ] && [ -d "$STAGE_DIR" ]; then rm -rf "$STAGE_DIR"; fi
  if [ -n "$RECEIPT_TEMP" ]; then rm -f "$RECEIPT_TEMP"; fi
  # shellcheck disable=SC2086
  for command_name in $COMMANDS; do
    temporary_link="$BIN_DIR/.$command_name.$$"
    if [ -L "$temporary_link" ]; then rm -f "$temporary_link"; fi
  done
  rm -rf "$TEMP_DIR"
}
trap cleanup EXIT HUP INT TERM

archive_path="$TEMP_DIR/$ARCHIVE"
staged_archive=""
if [ -n "$VERIFIED_CHECKSUMS" ]; then
  case "$VERIFIED_CHECKSUMS" in /*) ;; *) VERIFIED_CHECKSUMS="./$VERIFIED_CHECKSUMS" ;; esac
  staged_archive="$(dirname "$VERIFIED_CHECKSUMS")/$ARCHIVE"
fi
if [ -f "$staged_archive" ]; then
  cp "$staged_archive" "$archive_path" || fail "cannot stage $ARCHIVE"
else
  curl_get --output "$archive_path" "$RELEASE_URL/$ARCHIVE" || fail "cannot download $ARCHIVE"
fi
if [ -z "$VERIFIED_CHECKSUMS" ]; then
  VERIFIED_CHECKSUMS="$TEMP_DIR/SHA256SUMS"
  curl_get --output "$VERIFIED_CHECKSUMS" "$RELEASE_URL/SHA256SUMS" || fail "cannot download SHA256SUMS"
fi

EXPECTED_SHA=$(awk -v name="$ARCHIVE" '$2 == name { print $1 }' "$VERIFIED_CHECKSUMS")
[ "$(printf '%s\n' "$EXPECTED_SHA" | grep -c .)" -eq 1 ] || fail "SHA256SUMS must contain exactly one entry for $ARCHIVE"
if command -v sha256sum >/dev/null 2>&1; then
  ACTUAL_SHA=$(sha256sum "$archive_path" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
  ACTUAL_SHA=$(shasum -a 256 "$archive_path" | awk '{ print $1 }')
else
  fail "sha256sum or shasum is required"
fi
[ "$ACTUAL_SHA" = "$EXPECTED_SHA" ] || fail "checksum mismatch for $ARCHIVE"

mkdir "$TEMP_DIR/extracted"
tar -tzf "$archive_path" | sort > "$TEMP_DIR/archive.list"
{
  printf '%s/\n' "$BASE"
  # shellcheck disable=SC2086
  for entry in $BINARIES $ALIASES; do
    printf '%s/%s\n' "$BASE" "$entry"
  done
} > "$TEMP_DIR/expected.list"
sort "$TEMP_DIR/expected.list" -o "$TEMP_DIR/expected.list"
cmp -s "$TEMP_DIR/archive.list" "$TEMP_DIR/expected.list" || fail "archive contains unexpected paths"
tar -xzf "$archive_path" -C "$TEMP_DIR/extracted"
SOURCE_DIR="$TEMP_DIR/extracted/$BASE"
# shellcheck disable=SC2086
for executable in $BINARIES; do
  if [ ! -f "$SOURCE_DIR/$executable" ] || [ ! -x "$SOURCE_DIR/$executable" ]; then
    fail "archive is missing executable $executable"
  fi
done
# shellcheck disable=SC2086
for alias in $ALIASES; do
  if [ ! -L "$SOURCE_DIR/$alias" ] || [ "$(readlink "$SOURCE_DIR/$alias")" != private-ai-proxy ]; then
    fail "archive has an invalid $alias alias"
  fi
done
[ "$("$SOURCE_DIR/private-ai-proxy" --version)" = "private-ai-proxy $VERSION" ] || fail "downloaded CLI reports an unexpected version"

VERSIONS_DIR="$INSTALL_DIR/versions"
TARGET_DIR="$VERSIONS_DIR/$VERSION"
mkdir -p "$VERSIONS_DIR" "$BIN_DIR"
versions_real=$(CDPATH='' cd -P "$VERSIONS_DIR" && pwd -P) || fail "cannot resolve $VERSIONS_DIR"

old_executable=""
# shellcheck disable=SC2086
for command_name in $COMMANDS; do
  command_path="$BIN_DIR/$command_name"
  if [ -e "$command_path" ] || [ -L "$command_path" ]; then
    [ -L "$command_path" ] || fail "$command_path exists and is not managed by this installer"
    link_target=$(readlink "$command_path")
    case "$link_target" in /*/private-ai-proxy) ;; *) fail "$command_path has an invalid managed target" ;; esac
    link_directory=${link_target%/private-ai-proxy}
    link_version=${link_directory##*/}
    printf '%s' "$link_version" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?$' || fail "$command_path has an invalid managed target"
    link_versions_real=$(CDPATH='' cd -P "${link_directory%/*}" && pwd -P) || fail "$command_path points outside $VERSIONS_DIR"
    [ "$link_versions_real" = "$versions_real" ] || fail "$command_path points outside $VERSIONS_DIR"
    link_target="$VERSIONS_DIR/$link_version/private-ai-proxy"
    if [ -n "$old_executable" ] && [ "$old_executable" != "$link_target" ]; then
      fail "managed command links do not point to the same installation"
    fi
    old_executable=$link_target
  fi
done

restart_backend=false
if [ -n "$old_executable" ] && [ -x "$old_executable" ]; then
  if [ "$SKIP_SERVICE_STOP" = false ]; then
    if "$SOURCE_DIR/private-ai-proxy" service installer-restart --help >/dev/null 2>&1; then
      restart_backend=true
    else
      "$old_executable" --yes service stop >/dev/null || fail "cannot stop the existing Private AI Proxy service"
    fi
  fi
elif [ "$SKIP_SERVICE_STOP" = true ]; then
  fail "--skip-service-stop requires an existing installation"
fi

if [ -e "$TARGET_DIR" ]; then
  [ -d "$TARGET_DIR" ] || fail "$TARGET_DIR exists and is not a directory"
  # shellcheck disable=SC2086
  for executable in $BINARIES; do
    [ -x "$TARGET_DIR/$executable" ] && cmp -s "$SOURCE_DIR/$executable" "$TARGET_DIR/$executable" ||
      fail "$TARGET_DIR/$executable does not match the release"
  done
  RECEIPT_TEMP=$(mktemp "$TARGET_DIR/.install-receipt.XXXXXX") || fail "cannot stage the install receipt"
  printf 'unix-script\n%s\n%s' "$VERSION" "$INSTALL_DIR" > "$RECEIPT_TEMP"
  mv -f "$RECEIPT_TEMP" "$TARGET_DIR/.private-ai-proxy-receipt"
  RECEIPT_TEMP=""
else
  STAGE_DIR="$VERSIONS_DIR/.stage-$VERSION-$$"
  [ ! -e "$STAGE_DIR" ] || fail "staging directory already exists: $STAGE_DIR"
  mkdir "$STAGE_DIR"
  # shellcheck disable=SC2086
  for executable in $BINARIES; do
    cp "$SOURCE_DIR/$executable" "$STAGE_DIR/$executable"
    chmod 755 "$STAGE_DIR/$executable"
  done
  printf 'unix-script\n%s\n%s' "$VERSION" "$INSTALL_DIR" > "$STAGE_DIR/.private-ai-proxy-receipt"
  mv "$STAGE_DIR" "$TARGET_DIR"
  STAGE_DIR=""
fi

# shellcheck disable=SC2086
for command_name in $COMMANDS; do
  command_path="$BIN_DIR/$command_name"
  temporary_link="$BIN_DIR/.$command_name.$$"
  ln -s "$TARGET_DIR/private-ai-proxy" "$temporary_link"
  mv -f "$temporary_link" "$command_path"
done

if [ "$restart_backend" = true ]; then
  # A failed restart may leave the old backend running from its version directory.
  PATH="$BIN_DIR:$PATH" "$BIN_DIR/private-ai-proxy" service installer-restart ||
    fail "cannot restart the existing Private AI Proxy service. Version $VERSION is installed." \
      "Run 'pap start' if protection is down." \
      "If the old background service is still running, rerun this installer with the same options."
fi

if [ -n "$old_executable" ]; then
  old_directory=$(dirname "$old_executable")
  case "$old_directory" in
    "$VERSIONS_DIR"/*)
      if [ "$old_directory" != "$TARGET_DIR" ]; then rm -rf "$old_directory"; fi
      ;;
  esac
fi

printf 'Installed Private AI Proxy %s\n' "$VERSION"
printf 'Commands: %s/pap, %s/private-ai-proxy, %s/aci\n' "$BIN_DIR" "$BIN_DIR" "$BIN_DIR"
case ":${PATH:-}:" in
  *:"$BIN_DIR":*) ;;
  *) printf 'Add %s to PATH, then open a new shell.\n' "$BIN_DIR" ;;
esac
printf 'Next:\n'
printf '  pap profiles login <id>     sign in to RedPill or Phala (or: pap profiles add)\n'
printf '  pap start                   verify the service and start protection\n'
printf '  pap agents connect <agent>  route a coding agent through it (pap agents list)\n'
