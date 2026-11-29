#!/usr/bin/env bash
# Shared GitHub release selection for the systemd and NSIS rows.
previous_stable() {
  local repo="$1" target="$2" requested="${3:-}" releases selected
  local stable='^desktop-v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'
  if [[ ! "$target" =~ ^desktop-v[0-9]+\.[0-9]+\.[0-9]+(-beta\.[1-9][0-9]*)?$ ]]; then
    echo "Invalid target release: $target" >&2
    return 1
  fi
  releases="$(gh release list --repo "$repo" --exclude-drafts --exclude-pre-releases --limit 100 \
    --json tagName,publishedAt)" || return
  selected="$(jq -r --arg stable "$stable" --arg target "$target" --arg requested "$requested" '
    def version: ltrimstr("desktop-v") | split("-")[0] | split(".") | map(tonumber);
    map(select((.tagName | test($stable)) and
      (.tagName | version) < ($target | version) and
      ($requested == "" or .tagName == $requested)))
    | max_by(.publishedAt).tagName // empty
  ' <<<"$releases")" || return
  if [[ -n "$requested" && -z "$selected" ]]; then
    echo "$requested must be a published stable desktop release older than $target" >&2
    return 1
  fi
  printf '%s\n' "$selected"
}

download_release_package() {
  local repo="$1" tag="$2" asset="$3" directory="$4" entry
  shift 4
  gh release download "$tag" --repo "$repo" --dir "$directory" --pattern "$asset" --pattern SHA256SUMS || return
  (
    cd "$directory" || exit
    entry="$(awk -v filename="$asset" '$2 == filename { print; count++ } END { exit(count != 1) }' SHA256SUMS)" || {
      echo "SHA256SUMS must contain exactly one entry for $asset" >&2
      exit 1
    }
    printf '%s\n' "$entry" | "$@"
  )
}
