#!/usr/bin/env bash
set -euo pipefail

usage() {
  echo 'Usage: submit-release.sh winget|aur RELEASE_TAG [--dry-run|--submit] [--pkgrel N (AUR only)]' >&2
  exit 2
}

(( $# >= 2 )) || usage
target="$1"
tag="$2"
shift 2
mode=
pkgrel=
case "$target" in
  winget|aur) ;;
  *) usage ;;
esac
while (( $# )); do
  case "$1" in
    --dry-run|--submit)
      [[ -z "$mode" ]] || usage
      mode="$1"
      shift
      ;;
    --pkgrel)
      [[ "$target" == aur && -z "$pkgrel" && "${2:-}" =~ ^[1-9][0-9]*$ ]] || usage
      pkgrel="$2"
      shift 2
      ;;
    *) usage ;;
  esac
done
mode="${mode:---dry-run}"
: "${GH_TOKEN:?Set GH_TOKEN to a GitHub token with read access to the release}"
if [[ "$target" == aur && "$mode" == --submit ]]; then
  if [[ -n "${AUR_SSH_KEY_FILE:-}" ]]; then
    if [[ ! -f "$AUR_SSH_KEY_FILE" || ! -r "$AUR_SSH_KEY_FILE" ]]; then
      echo 'AUR_SSH_KEY_FILE must name a readable SSH private key file' >&2
      exit 1
    fi
  else
    : "${AUR_SSH_PRIVATE_KEY:?Set AUR_SSH_KEY_FILE or AUR_SSH_PRIVATE_KEY for AUR submission}"
  fi
fi

desktop="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
repository="${GITHUB_REPOSITORY:-Dstack-TEE/private-ai-gateway}"
build=(docker build --quiet --platform linux/amd64 --file "$desktop/packaging/release-submit.Dockerfile")
volume="$(docker volume create)"
trap 'docker volume rm "$volume" >/dev/null' EXIT
run=(docker run --rm --platform linux/amd64 --mount "type=volume,source=$volume,target=/work")

if [[ "$target" == winget ]]; then
  image="$("${build[@]}" --target winget "$desktop")"
  owner="${WINGET_FORK_OWNER:-redpill-ai}"
  "${run[@]}" --env GH_TOKEN "$image" node scripts/package-winget.mjs /work/winget "$repository" "$tag"
  release_token="$GH_TOKEN"
  submission_token="$release_token"
  if [[ "$mode" == --submit ]]; then
    submission_token="${WINGET_TOKEN:-$release_token}"
  fi
  GITHUB_TOKEN="$release_token" GH_TOKEN="$submission_token" "${run[@]}" --env GITHUB_TOKEN --env GH_TOKEN "$image" \
    bash scripts/submit-winget.sh /work/winget "$owner" "$mode"
else
  image="$("${build[@]}" --target release "$desktop")"
  "${run[@]}" --env GH_TOKEN "$image" node scripts/package-aur.mjs /work/aur "$repository" "$tag" "${pkgrel:-1}"
  arch="$("${build[@]}" --target aur-verify "$desktop")"
  "${run[@]}" "$arch" bash scripts/verify-aur.sh /work/aur
  publish=("${run[@]}" --interactive --tmpfs /tmp "$image"
    bash scripts/publish-aur.sh /work/aur packaging/aur/known_hosts "$mode")
  if [[ "$mode" == --dry-run ]]; then
    "${publish[@]}" </dev/null
  elif [[ -n "${AUR_SSH_KEY_FILE:-}" ]]; then
    "${publish[@]}" < "$AUR_SSH_KEY_FILE"
  else
    printf '%s\n' "$AUR_SSH_PRIVATE_KEY" | "${publish[@]}"
  fi
fi
