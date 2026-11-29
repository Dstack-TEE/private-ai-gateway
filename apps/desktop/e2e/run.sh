#!/usr/bin/env bash
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: apps/desktop/e2e/run.sh [--tag desktop-vX.Y.Z | --deb PATH]
                               [--agents ID,...] [--opencode-v2]
                               [--systemd [--matrix ROW] [--tag TAG | --run RUN_ID | --packages DIR] [--from-tag TAG] [--skip-request]]

Installs the Linux x64 desktop package in a fresh ubuntu:24.04 container,
connects every supported coding agent to a live RedPill profile, and checks
replies, usage records, fail-closed behavior, restoration and token revocation.

  --tag TAG      Download this release's package and SHA256SUMS. Default: the
                 newest published desktop-v* release, beta or stable.
  --deb PATH     Test a local package; PATH's directory must hold its SHA256SUMS.
  --agents IDS   Install and test only these comma-separated agent ids.
  --opencode-v2  Install OpenCode 2 (OPENCODE_V2_VERSION) instead of OpenCode 1.
  --systemd       Run the systemd user-service installation matrix in containers.
  --matrix ROW    Select one systemd row (see --systemd --help).

Environment:
  PAP_E2E_API_KEY  RedPill API key (required). It reaches only the stdin of
                   `pap profiles add` inside the container.
  GH_REPO          Repository for --tag. Default: Dstack-TEE/private-ai-gateway

  *_VERSION       Override a versions.env default with an exact release version.

Requirements: Node.js 22+, docker, sha256sum, and gh unless --deb is given.
EOF
}

tag=""
deb=""
agents=""
opencode_v2=false
systemd_mode=false
matrix=""
run_id=""
packages_dir=""
from_tag=""
skip_request=false
while (($#)); do
  case "$1" in
    --tag) tag="${2:?--tag needs a value}"; shift 2 ;;
    --deb) deb="${2:?--deb needs a value}"; shift 2 ;;
    --agents) agents="${2:?--agents needs a value}"; shift 2 ;;
    --opencode-v2) opencode_v2=true; shift ;;
    --systemd) systemd_mode=true; shift ;;
    --matrix) matrix="${2:?--matrix needs a value}"; shift 2 ;;
    --run) run_id="${2:?--run needs a workflow run id}"; shift 2 ;;
    --packages) packages_dir="${2:?--packages needs a directory}"; shift 2 ;;
    --from-tag) from_tag="${2:?--from-tag needs a value}"; shift 2 ;;
    --skip-request) skip_request=true; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done
if [[ "$systemd_mode" == true ]]; then
  [[ -z "$deb" ]] || { echo "--deb cannot be combined with --systemd" >&2; exit 2; }
  e2e_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  args=()
  [[ -n "$tag" ]] && args+=(--tag "$tag")
  [[ -n "$matrix" ]] && args+=(--matrix "$matrix")
  [[ -n "${run_id:-}" ]] && args+=(--run "$run_id")
  [[ -n "${packages_dir:-}" ]] && args+=(--packages "$packages_dir")
  [[ -n "$from_tag" ]] && args+=(--from-tag "$from_tag")
  [[ "${skip_request:-false}" == true ]] && args+=(--skip-request)
  exec "$e2e_dir/systemd-run.sh" "${args[@]}"
fi
if [[ -n "$run_id" || -n "$packages_dir" || -n "$from_tag" ]]; then
  echo "--run, --packages and --from-tag require --systemd" >&2
  exit 2
fi
if [[ -n "$tag" && -n "$deb" ]]; then
  echo "Pass --tag or --deb, not both" >&2
  exit 2
fi
if [[ -n "$agents" && ! "$agents" =~ ^[a-z-]+(,[a-z-]+)*$ ]]; then
  echo "--agents takes comma-separated agent ids" >&2
  exit 2
fi
if [[ -z "${PAP_E2E_API_KEY:-}" ]]; then
  echo "Set PAP_E2E_API_KEY to a RedPill API key" >&2
  exit 2
fi

e2e_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/pap-e2e.XXXXXX")"
container="$(basename "$work")"
network=bridge
versions=(--env-file "$work/versions.env")
if [[ "$opencode_v2" == true ]]; then
  versions+=(--env PAP_E2E_OPENCODE_V2=1)
fi
cleanup() {
  if [[ -s "$work/versions.env" ]]; then
    echo
    echo "Versions under test (final summary)"
    versions_table
  fi
  docker rm --force "$container" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

versions_table() {
  while IFS='=' read -r name version; do
    printf '  %-24s %s\n' "$name" "$version"
  done <"$work/versions.env"
}
env -u PAP_E2E_API_KEY node "$e2e_dir/resolve-versions.mjs" >"$work/versions.env"
echo "Versions under test"
versions_table

mkdir "$work/pkg"
if [[ -n "$deb" ]]; then
  cp "$deb" "$(dirname "$deb")/SHA256SUMS" "$work/pkg/"
else
  repo="${GH_REPO:-Dstack-TEE/private-ai-gateway}"
  if [[ -z "$tag" ]]; then
    tag="$(gh release list --repo "$repo" --exclude-drafts --limit 100 --json tagName \
      --jq '[.[].tagName | select(startswith("desktop-v"))][0] // empty')"
    if [[ -z "$tag" ]]; then
      echo "No published desktop-v* release in $repo; pass --tag or --deb" >&2
      exit 1
    fi
  fi
  gh release download "$tag" --repo "$repo" --dir "$work/pkg" \
    --pattern "private-ai-proxy-${tag#desktop-v}-linux-x64.deb" --pattern SHA256SUMS
fi
(cd "$work/pkg" && sha256sum --check --ignore-missing --strict SHA256SUMS)

# AGENT_PATH holds the installer-writable directories the agents run from.
# Agent installs, agent commands and pap agent connects use it. Processes
# that see the key run from absolute paths with the system PATH.
docker run --detach --init --name "$container" --network "$network" "${versions[@]}" \
  --env PAP_E2E_AGENTS="$agents" --env DISABLE_AUTOUPDATER=1 --env OPENCODE_DISABLE_AUTOUPDATE=1 \
  --env DSH_TELEMETRY_DISABLED=1 \
  --env AGENT_PATH=/home/tester/.local/bin:/home/tester/.npm-global/bin:/home/tester/.opencode/bin \
  --volume "$e2e_dir:/e2e:ro" --volume "$work/pkg:/pkg:ro" ubuntu:24.04 sleep infinity >/dev/null
docker exec "$container" /e2e/container/prepare.sh

as_tester=(docker exec --user tester --workdir /home/tester --env PATH=/usr/local/bin:/usr/bin:/bin)
"${as_tester[@]}" "$container" /e2e/container/install-agents.sh
"${as_tester[@]}" "$container" bash -c \
  'cp -r /e2e ~/e2e && npm ci --prefix ~/e2e --ignore-scripts --no-audit --no-fund --silent'
# Nothing an installer started may still run when the key arrives.
docker exec "$container" bash -c 'pkill --signal KILL --uid tester
  timeout 10 bash -c "while pgrep --uid tester >/dev/null; do sleep 0.2; done" ||
    { pgrep --list-full --uid tester >&2; echo "Test user processes survived" >&2; exit 1; }'
# The test asks for the outage it checks by printing a marker line; it
# confirms the service is unreachable, and later reachable again, itself.
printf '%s' "$PAP_E2E_API_KEY" |
  "${as_tester[@]}" --interactive "$container" /usr/local/bin/node --test-reporter=spec e2e/agents.test.mjs |
  while IFS= read -r line; do
    case "$line" in
      "::pap-e2e network down")
        echo "Disconnecting the container from $network"
        docker network disconnect "$network" "$container"
        ;;
      "::pap-e2e network up")
        echo "Reconnecting the container to $network"
        docker network connect "$network" "$container"
        ;;
      *) printf '%s\n' "$line" ;;
    esac
  done
