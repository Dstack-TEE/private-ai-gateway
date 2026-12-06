#!/usr/bin/env bash
set -euo pipefail

row="${PAP_E2E_MATRIX:?PAP_E2E_MATRIX is required}"
phase="${1:?prepare or resume is required}"
case "$phase" in prepare|resume) ;; *) echo "Unknown phase: $phase" >&2; exit 2 ;; esac
api_key=""
skip_request="${PAP_E2E_SKIP_REQUEST:-false}"
if [[ "$skip_request" != true ]]; then
  api_key="$(cat)"
  : "${api_key:?Pass the live API key on stdin}"
fi
uid="$(id -u tester)"
case "$row" in
  ubuntu-deb-opencode|fedora-rpm-bun|fedora43-rpm-bun|arch-pacman-opencode) pap=/usr/bin/pap ;;
  ubuntu-script-npm) pap=/home/tester/.local/bin/pap ;;
  ubuntu-npm-nvm) pap="$(find /home/tester/.nvm/versions/node -path '*/bin/pap' -print -quit)" ;;
esac
test -x "$pap"
agent_path=/home/tester/.local/bin:/home/tester/.npm-global/bin:/home/tester/.opencode/bin:/home/tester/.bun/bin:/usr/local/bin:/usr/bin:/bin
agent_dir=/home/tester/.opencode/bin
expected_opencode_version="$OPENCODE_V2_VERSION"
case "$row" in
  fedora-rpm-bun|fedora43-rpm-bun|ubuntu-npm-nvm) expected_opencode_version="$OPENCODE_VERSION" ;;
esac
if [[ "$row" == ubuntu-npm-nvm ]]; then
  agent_path="$(dirname "$pap"):$agent_path"
  agent_dir="$(dirname "$pap")"
fi
unit=private-ai-proxy.service
snapshot_dir=/home/tester/.pap-e2e-config-before
opencode_config=/home/tester/.config/opencode/opencode.json
opencode_snapshot="$snapshot_dir/opencode.json"
updated_version="${PAP_E2E_RELEASE_TAG#desktop-v}"
from_tag="$PAP_E2E_FROM_TAG"

as_tester() {
  local command
  printf -v command '%q ' "$@"
  runuser -l tester -c "export HOME=/home/tester PATH='$agent_path' PAP_E2E_PAP='$pap' XDG_RUNTIME_DIR=/run/user/$uid; $command"
}
userctl() { systemctl --user --machine="tester@.host" "$@"; }
check() { as_tester "$@"; }
assert_version() {
  local version="$1" actual
  actual="$(check "$pap" --version)"
  if [[ "$actual" != "private-ai-proxy $version" ]]; then
    echo "Expected private-ai-proxy $version, got $actual" >&2
    return 1
  fi
  echo "$actual"
}
assert_settings() {
  check "$pap" --json settings show | jq -e '.settings.notifications.enabled == false' >/dev/null || {
    echo "The user preference notifications.enabled=false was lost" >&2
    return 1
  }
}
save_evidence() {
  local name="$1" text="$2"
  if [[ -n "$api_key" && "$text" == *"$api_key"* ]]; then
    echo "Withheld $name because it contained the API key" >&2
    return 1
  fi
  printf '%s\n' "$text" >"/work/$name"
}

save_journal() {
  # Match the tester's service and user-manager entries in the root-readable journal.
  save_evidence backend.log "$(journalctl --no-pager -n 100 \
    _UID="$uid" _SYSTEMD_USER_UNIT="$unit" + _UID="$uid" USER_UNIT="$unit" 2>&1 || true)"
}

collect_failure_evidence() {
  local status=$?
  if ((status != 0)); then
    save_journal || true
    save_evidence unit.txt "$(userctl show "$unit" -p FragmentPath -p ExecStart -p MainPID -p ActiveState -p Result 2>&1 || true)" || true
    if [[ ! -f /work/status.json ]]; then
      save_evidence status.json "$(check "$pap" --json status 2>&1 || true)" || true
    fi
  fi
}
trap collect_failure_evidence EXIT

wait_for_upgraded_backend() {
  local evidence="$1" legacy="${2:-false}" status_json=""
  for _ in $(seq 1 90); do
    if status_json="$(check "$pap" --json status)" &&
      jq -e --arg version "$updated_version" --argjson skip "$skip_request" --argjson legacy "$legacy" '
        .backend.version == $version and
        (if $legacy then .loginService.active == true and .gateway.status == "stopped" and
            .gateway.sessionActive == false and ($skip or .gateway.protection.phase == "notProtected")
         elif $skip then .loginService.active == true
         else .gateway.protection.phase == "protected" and .gateway.status == "verified" and .gateway.sessionActive == true
         end)
      ' <<<"$status_json" >/dev/null; then
      save_evidence "$evidence" "$status_json"
      return 0
    fi
    sleep 1
  done
  save_evidence "$evidence" "$status_json"
  echo "The $updated_version backend did not reach the expected state within 90 seconds" >&2
  return 1
}

installer_restarts_backend() { check "$pap" service installer-restart --help >/dev/null 2>&1; }

prepare_upgrade_user() {
  local user="$1" user_id
  useradd --create-home "$user"
  user_id="$(id -u "$user")"
  systemctl start "user@$user_id.service"
  runuser -u "$user" -- env XDG_RUNTIME_DIR="/run/user/$user_id" systemctl --user enable "$unit"
}

assert_backend_replaced() {
  local user="$1" old_pid="$2" new_pid
  for _ in $(seq 1 45); do
    new_pid="$(systemctl --user --machine="$user@.host" show "$unit" -p MainPID --value)"
    if [[ "$new_pid" != "$old_pid" && "/proc/$new_pid/exe" -ef /usr/libexec/private-ai-proxy/private-ai-proxy-service ]]; then
      echo "[$row] Restarted $user's backend from PID $old_pid to $new_pid"
      return 0
    fi
    sleep 1
  done
  echo "The package transaction did not replace $user's supervised backend" >&2
  return 1
}

assert_arch_chroot_skipped() (
  root="$(mktemp -d)"
  trap 'rm -rf "$root"' EXIT
  # Expose the booted container's /run so the chroot guard is exercised.
  unshare --mount --propagation private bash -euc '
    root="$1"
    mkdir "$root"/{usr,proc,run}
    ln -s usr/bin "$root/bin"
    ln -s usr/lib "$root/lib"
    ln -s usr/lib "$root/lib64"
    for directory in usr proc run; do
      mount --bind "/$directory" "$root/$directory"
    done
    chroot "$root" /usr/bin/systemd-notify --booted
    chroot "$root" /usr/bin/systemd-detect-virt --chroot
    output="$(chroot "$root" /usr/libexec/private-ai-proxy/pacman-restart)"
    test -z "$output"
  ' _ "$root"
)

if [[ "$phase" == prepare ]]; then
  echo "[$row] install"
  for _ in $(seq 1 60); do
    if userctl show-environment >/dev/null 2>&1; then break; fi
    sleep 1
  done
  userctl show-environment >/dev/null
  initial_tag="${from_tag:-$PAP_E2E_RELEASE_TAG}"
  assert_version "${initial_tag#desktop-v}"
  as_tester opencode --version | grep -Eq "v?${expected_opencode_version%%.*}\."
  mkdir -m 700 "$snapshot_dir"
  if [[ ! -e "$opencode_config" ]]; then
    check mkdir -p "${opencode_config%/*}"
    printf '%s\n' '{"autoupdate":false,"provider":{"user":{"name":"Original user provider"}}}' \
      | check tee "$opencode_config" >/dev/null
  fi
  cp "$opencode_config" "$opencode_snapshot"
  if [[ "$skip_request" == true ]]; then
    echo "[$row] no request: taking a configuration snapshot"
    check "$pap" service enable
    check "$pap" service start
  else
    echo "[$row] profile, connect and real request"
    mkdir -p /home/tester/e2e
    cp -a /e2e/. /home/tester/e2e/
    chown -R tester:tester /home/tester/e2e
    check npm ci --prefix /home/tester/e2e --ignore-scripts --no-audit --no-fund --silent
    printf '%s' "$api_key" | runuser -l tester -c "env PAP_E2E_KEEP_SERVICE=1 PAP_E2E_PAP='$pap' PAP_E2E_AGENTS=opencode HOME=/home/tester PATH='$agent_path' XDG_RUNTIME_DIR=/run/user/$uid /usr/local/bin/node --test-reporter=spec /home/tester/e2e/agents.test.mjs"
  fi
  check "$pap" --yes settings set notifications.enabled false
  assert_settings
  userctl is-enabled "$unit"
  userctl is-active "$unit"
  main_pid="$(userctl show "$unit" --property=MainPID --value)"
  test "$main_pid" -gt 0
  service_environment="$(tr '\0' '\n' < "/proc/$main_pid/environ")"
  if grep -Fq "$agent_dir" <<<"$service_environment"; then
    echo "service environment unexpectedly contains $agent_dir" >&2
    exit 1
  fi
  if ! grep -q private-ai-proxy <(as_tester ps -o pid=,args= -p "$main_pid"); then
    echo "MainPID $main_pid is not the Private AI Proxy backend" >&2
    exit 1
  fi

  if [[ -n "$from_tag" ]]; then
    echo "[$row] upgrade $from_tag -> $PAP_E2E_RELEASE_TAG"
    native_restarts=false
    package="/pkg/private-ai-proxy-cli-$updated_version-linux-x64"
    case "$row" in
      fedora*-rpm-bun)
        scriptlet="$(rpm -qp --nosignature --queryformat '%{POSTTRANS}' "$package.rpm")"
        if [[ "$scriptlet" == *mark-restart-user-units* ]]; then native_restarts=true; fi
        ;;
      arch-pacman-opencode)
        members="$(bsdtar -tf "$package.pkg.tar.zst")"
        if grep -Fxq 'usr/libexec/private-ai-proxy/pacman-restart' <<<"$members"; then native_restarts=true; fi
        ;;
    esac
    if [[ "$native_restarts" == true ]]; then
      # An enabled but stopped unit must stay inactive in another user manager.
      prepare_upgrade_user pap-idle
      idle_ctl=(systemctl --user --machine=pap-idle@.host)
      test "$("${idle_ctl[@]}" show "$unit" -p ActiveState --value)" = inactive
      cp "$opencode_config" "$snapshot_dir/opencode-before-upgrade.json"
      if [[ "$row" == arch-pacman-opencode ]]; then
        prepare_upgrade_user pap-active
        other_ctl=(systemctl --user --machine=pap-active@.host)
        "${other_ctl[@]}" start "$unit"
        other_pid="$("${other_ctl[@]}" show "$unit" -p MainPID --value)"
        test "$other_pid" -gt 0
      fi
    fi
    bash /e2e/container/install-systemd-package.sh upgrade "$PAP_E2E_RELEASE_TAG" /pkg
    if [[ "$native_restarts" == true ]]; then
      assert_backend_replaced tester "$main_pid"
      if [[ "$row" == arch-pacman-opencode ]]; then
        assert_backend_replaced pap-active "$other_pid"
        assert_arch_chroot_skipped
      fi
      "${idle_ctl[@]}" is-enabled "$unit"
      test "$("${idle_ctl[@]}" show "$unit" -p ActiveState --value)" = inactive
      wait_for_upgraded_backend upgraded-status.json
      cmp "$snapshot_dir/opencode-before-upgrade.json" "$opencode_config"
      if [[ "$row" == arch-pacman-opencode ]]; then
        "${other_ctl[@]}" disable --now "$unit"
      fi
    elif [[ "$row" == arch-pacman-opencode || "$row" == ubuntu-deb-opencode ]]; then
      test "$(userctl show "$unit" -p MainPID --value)" = "$main_pid"
    fi
    assert_version "$updated_version"
    if [[ "$row" == ubuntu-script-npm ]]; then
      receipt="$(dirname "$(readlink -f "$pap")")/.private-ai-proxy-receipt"
      if [[ "$(cat "$receipt")" != "$(printf 'unix-script\n%s\n%s' "$updated_version" /home/tester/.local/share/private-ai-proxy-custom)" ]]; then
        echo "The upgraded script install did not record the expected receipt" >&2
        exit 1
      fi
      if installer_restarts_backend; then
        wait_for_upgraded_backend upgraded-status.json
        upgraded_pid="$(userctl show "$unit" --property=MainPID --value)"
        test "$upgraded_pid" -gt 0 && test "$upgraded_pid" != "$main_pid" || {
          echo "The installer did not restart the supervised backend" >&2
          exit 1
        }
        echo "[$row] installer restarted the backend from PID $main_pid to $upgraded_pid before reboot"
      elif [[ -z "$PAP_E2E_PUBLISHED_TAG" ]]; then
        echo "The candidate CLI is missing the installer restart capability" >&2
        exit 1
      fi
    fi
    userctl is-enabled "$unit"
  else
    echo "::notice::[$row] No published stable desktop release older than $PAP_E2E_RELEASE_TAG"
  fi
  if [[ "$row" == arch-pacman-opencode && -z "$PAP_E2E_PUBLISHED_TAG" ]]; then
    # Detection requires the official server. Keep the file repo first and
    # check the candidate's CLI with networking disabled.
    printf 'Server = https://pkg.redpill.ai/arch/stable/$arch\n' >> /etc/pacman.conf
    unshare --net runuser -u tester -- env HOME=/home/tester "$pap" update |
      grep -Fx 'sudo pacman -Syu'
  fi
  exit 0
fi

userctl is-enabled "$unit"
for _ in $(seq 1 60); do
  if userctl is-active "$unit" >/dev/null 2>&1; then break; fi
  sleep 1
done
userctl is-active "$unit"

echo "[$row] status and doctor"
if [[ "$row" == ubuntu-script-npm && -n "$from_tag" ]] && ! installer_restarts_backend; then
  wait_for_upgraded_backend status.json true
  if [[ "$skip_request" != true ]]; then
    check "$pap" --yes start
    wait_for_upgraded_backend status.json
  fi
else
  wait_for_upgraded_backend status.json
fi
doctor_json="$(check "$pap" --json doctor)"
assert_settings
save_evidence doctor.json "$doctor_json"
save_journal
if [[ "$skip_request" == true ]]; then
  cmp -s "$opencode_snapshot" "$opencode_config" || { echo "Upgrade changed the user's OpenCode config" >&2; exit 1; }
else
  check "$pap" --json agents list | jq -e 'any(.[]; .id == "opencode" and .connected == true)' >/dev/null || {
    echo "Upgrade lost the OpenCode connection" >&2
    exit 1
  }
fi
if [[ "$row" == ubuntu-npm-nvm ]]; then
  # The registration fields describe PAP's own link. npm manages its own
  # command shim, so check the shell path and the native executable it runs.
  expected_command_path="${pap%/*}/private-ai-proxy"
  actual_command_path="$(check command -v private-ai-proxy)"
  if [[ "$actual_command_path" != "$expected_command_path" ]]; then
    echo "Expected npm command at $expected_command_path, got $actual_command_path" >&2
    exit 1
  fi
  npm_root="$(check npm root --global)"
  jq -e --arg package "$npm_root/private-ai-proxy/" '.cli.executable | startswith($package)' <<<"$doctor_json" >/dev/null || {
    echo "Doctor did not find the CLI executable in the installed npm package" >&2
    exit 1
  }
else
  expected_command_path=/usr/bin/private-ai-proxy
  if [[ "$row" == ubuntu-script-npm ]]; then expected_command_path=/home/tester/.local/bin/private-ai-proxy; fi
  jq -e --arg expected "$expected_command_path" '.cli.installed == true and .cli.commandPath == $expected' <<<"$doctor_json" >/dev/null || {
    echo "Doctor did not identify the expected command installation path $expected_command_path" >&2
    exit 1
  }
fi
if jq -e '.settings.warnings | tostring | test("environment mismatch|path"; "i")' <<<"$doctor_json" >/dev/null; then
  echo "doctor reported an environment mismatch" >&2
  exit 1
fi

echo "[$row] relogin and resume"
loginctl terminate-user tester
for _ in $(seq 1 60); do
  if userctl is-active "$unit" >/dev/null 2>&1; then break; fi
  sleep 1
done
userctl is-active "$unit"
wait_for_upgraded_backend resumed-status.json
if [[ "$skip_request" != true ]]; then
  as_tester opencode run 'Reply with exactly: PAP-OK' | grep -Fq PAP-OK
fi

echo "[$row] uninstall"
case "$row" in
  ubuntu-script-npm|ubuntu-npm-nvm)
    check "$pap" --yes service disable --for-uninstall
    check "$pap" --yes service stop
    check "$pap" --yes stop --offline --for-uninstall
    ;;
esac
# The native package managers run the per-user cleanup in the removal hook.
case "$row" in
  ubuntu-deb-opencode) apt-get remove -y private-ai-proxy-cli >/dev/null ;;
  fedora-rpm-bun|fedora43-rpm-bun) dnf remove -y private-ai-proxy-cli >/dev/null ;;
  arch-pacman-opencode) pacman -R --noconfirm private-ai-proxy-cli >/dev/null ;;
  ubuntu-script-npm) rm -f /home/tester/.local/bin/{pap,aci,private-ai-proxy}; rm -rf /home/tester/.local/share/private-ai-proxy-custom ;;
  ubuntu-npm-nvm) check npm uninstall --global private-ai-proxy >/dev/null ;;
esac
active_state="$(userctl show "$unit" --property=ActiveState --value)"
if [[ "$active_state" != inactive ]]; then
  echo "Expected an inactive service after uninstall, got $active_state" >&2
  exit 1
fi
for unit_path in "/usr/lib/systemd/user/$unit" "/home/tester/.config/systemd/user/$unit" \
  "/home/tester/.config/systemd/user/default.target.wants/$unit"; do
  if [[ -e "$unit_path" || -L "$unit_path" ]]; then
    echo "Uninstall left unit file or link $unit_path" >&2
    exit 1
  fi
done
for bin_dir in /home/tester/.local/bin "${pap%/*}"; do
  for link in pap aci private-ai-proxy; do
    if [[ -e "$bin_dir/$link" || -L "$bin_dir/$link" ]]; then
      echo "Uninstall left command or link $bin_dir/$link" >&2
      exit 1
    fi
  done
done
test ! -e /home/tester/.local/share/private-ai-proxy-custom
if [[ -d /home/tester/.nvm/versions/node ]] && find /home/tester/.nvm/versions/node -path '*/bin/pap' -print -quit | grep -q .; then
  echo "npm installation left a pap link" >&2
  exit 1
fi
for dotfile in .bashrc .profile .bash_profile; do
  if [[ -e "$snapshot_dir/../.pap-e2e-dotfiles-before/$dotfile.missing" ]]; then
    test ! -e "/home/tester/$dotfile"
  else
    cmp "$snapshot_dir/../.pap-e2e-dotfiles-before/$dotfile" "/home/tester/$dotfile"
  fi
done
assert_opencode_restored() {
  local snapshot="$1" config="$2" expected='{}' actual='{}'
  local normalize='
    if length == 1 and (.[0] | type) == "object" then
      .[0] | del(.autoupdate, .["$schema"])
    else
      error("Expected one OpenCode configuration object")
    end
  '
  if [[ -e "$snapshot" ]]; then
    if [[ ! -e "$config" ]]; then
      echo "Uninstall removed the original OpenCode config" >&2
      return 1
    fi
    expected="$(jq -csSe "$normalize" "$snapshot")" || return 1
  fi
  if [[ -e "$config" || -L "$config" ]]; then
    actual="$(jq -csSe "$normalize" "$config")" || return 1
  fi
  if [[ "$actual" != "$expected" ]]; then
    echo "Uninstall did not restore the OpenCode config" >&2
    return 1
  fi
}
assert_opencode_restored "$opencode_snapshot" "$opencode_config"
rm -rf "$snapshot_dir"
rm -rf /home/tester/.pap-e2e-dotfiles-before
if [[ -n "${PAP_E2E_RPM_POLICY:-}" && "$row" == fedora43-rpm-bun ]]; then
  echo "[$row] PASS ($PAP_E2E_RPM_POLICY policy)"
else
  echo "[$row] PASS"
fi
