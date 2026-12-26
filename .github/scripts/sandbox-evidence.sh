#!/usr/bin/env bash
# OS-sandbox evidence for CI (.github/workflows/ci.yml); also runs locally.
#
# Runs the tests that launch real commands inside this platform's OS sandbox
# (bubblewrap on Linux, Seatbelt on macOS, AppContainer on Windows) with
# HARNESS_REQUIRE_SANDBOX=1, so a missing sandbox makes them FAIL instead of
# skipping. Each group must pass at least the expected number of tests (a
# filter that matched nothing cannot pass) and print no SKIPPED line. The
# per-OS tier and verified_on_platform value go to the job summary.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../../gateway"
export HARNESS_REQUIRE_SANDBOX=1
summary="${GITHUB_STEP_SUMMARY:-/dev/null}"

case "$(uname -s)" in
  Linux) os=linux ;;
  Darwin) os=macos ;;
  MINGW* | MSYS* | CYGWIN*) os=windows ;;
  *) echo "unsupported OS $(uname -s)"; exit 1 ;;
esac

{
  echo "### Sandbox evidence ($os)"
  echo
  echo "| group | filter | passed | required |"
  echo "|---|---|---|---|"
} >>"$summary"

failed=0
evidence=""
python_verdict=""
errors="$(mktemp)"
trap 'rm -f "$errors"' EXIT
run_group() {
  local name="$1" filter="$2" min="$3" out rc passed
  echo "::group::$name ($filter)"
  set +e
  # Two streams: in one, a panic's backtrace can cut into an evidence line.
  out="$(cargo test --locked -- "$filter" --nocapture 2>"$errors")"
  rc=$?
  set -e
  out+=$'\n'"$(cat "$errors")"
  printf '%s\n' "$out"
  echo "::endgroup::"
  passed="$(printf '%s\n' "$out" | grep -oE 'test result: [a-zA-Z]+\. [0-9]+ passed' | awk '{s += $4} END {print s + 0}')"
  echo "| $name | \`$filter\` | $passed | >= $min |" >>"$summary"
  evidence+="$(printf '%s\n' "$out" | grep -E '^(SANDBOX_EVIDENCE|APPCONTAINER_PROBE)' || true)"$'\n'
  python_verdict+="$(printf '%s\n' "$out" | grep -oE 'real run verdict: .*' || true)"
  if [ "$rc" -ne 0 ]; then
    echo "::error::$name: cargo test failed (exit $rc)"
    failed=1
  elif [ "$passed" -lt "$min" ]; then
    echo "::error::$name: only $passed tests passed, expected at least $min"
    failed=1
  elif grep -q 'SKIPPED' <<<"$out"; then
    echo "::error::$name: a test printed SKIPPED although HARNESS_REQUIRE_SANDBOX=1"
    failed=1
  else
    echo "$name: $passed passed (required >= $min)"
  fi
}

cargo test --locked --no-run

# Tier report (prints SANDBOX_EVIDENCE ... verified_on_platform=...).
run_group "tier report" "sandbox::tests::os_confinement::sandbox_evidence_report" 1
# Agent shell command cannot read the gateway data dir through a link.
run_group "data dir token" "principal::tests::real_sandbox_cannot_read_data_dir_token" 1
# Agent shell command cannot read another agent's fork through a link.
run_group "agent fork isolation" "worktrees::agent_lifecycle::tests::os_sandbox_keeps_a_leased_agent_out_of_another_fork" 1
# Model-written Python: no write outside its folder, no loopback.
run_group "code verifier" "api::code_verify::tests::real_run_escape_attempts_are_contained_or_not_verified" 1
# Background commands through the real router (#73): approval, stop really
# ends the process, per-agent isolation, GateLog, HEAD binding, forks;
# revoking an agent (and its helpers) or its expiry ends its running
# commands, and an agent out of calls can still stop its own. The
# tests that run a program need the OS sandbox (SKIPPED/panic otherwise).
run_group "background commands" "sandbox::lifecycle::tests::" 35
# Workspace link swap: a command cannot replace its workspace or home
# folder with a link (rmdir + symlink on Linux/macOS, junction on
# Windows), and a swapped folder is refused at the next run.
run_group "workspace link swap" "sandbox::tests::workspace_swap::" 4
# Pi availability probe (#77): the probe's environment, dumped inside the
# OS sandbox, holds no secret, token or model-routing variable.
run_group "Pi probe environment" "agents::external::tests::probe_environment_has_no_secret_or_token" 1

case "$os" in
  linux | macos)
    # Read/write/network/env/timeout confinement through run_isolated.
    run_group "run_isolated confinement" "sandbox::tests::os_confinement::unix::" 5
    # RunOptions (#73): process-tree kill on cancel/timeout/drop/exit,
    # caller env (bwrap --setenv / Seatbelt), gateway-owned HOME,
    # home and workspace writes follow the mode.
    run_group "RunOptions" "sandbox::tests::run_opts::unix::" 7
    ;;
  windows)
    # AppContainer confinement and ACL lifecycle (the helper is #[ignore]d
    # on purpose: it only runs as a child process of the other tests).
    run_group "AppContainer" "sandbox::win_appcontainer::tests::" 21
    # git --version, git's and cmd's working-directory lookup inside the
    # AppContainer through run_isolated (prints APPCONTAINER_PROBE lines).
    run_group "AppContainer git/cwd probe" "sandbox::tests::os_confinement::windows::" 1
    # RunOptions (#73) in the AppContainer: env, home ACE lifecycle,
    # job-object tree kill on cancel and drop, output cap, crash recovery.
    run_group "RunOptions" "sandbox::tests::run_opts::windows::" 6
    ;;
esac

# Private git folders (bubblewrap; switched on inside these tests only).
if [ "$os" = linux ]; then
  run_group "private git folders" "sandbox::tests::git_private_runs::linux::" 27
  for want in first-process mounts covered data-in-project gateway-killed gateway-killed-plain alive-at-start wrong-start no-record file-system descriptors launcher-thread sixteen-at-once left-before-start follow-step folder-deleted end-to-end; do
    if ! grep -q "^SANDBOX_EVIDENCE_PRIVATE_RUN os=linux case=$want " <<<"$evidence"; then
      echo "::error::no SANDBOX_EVIDENCE_PRIVATE_RUN case=$want line"
      failed=1
    fi
  done
fi

# TOOL's data folder in a workspace that holds it (bubblewrap).
if [ "$os" = linux ]; then
  run_group "data folder" "sandbox::tests::data_folder::" 10
  # One line for a run that may write, one for a read-only run.
  if [ "$(grep -c '^SANDBOX_EVIDENCE_DATA_FOLDER os=linux ' <<<"$evidence")" -ne 2 ]; then
    echo "::error::expected two SANDBOX_EVIDENCE_DATA_FOLDER lines"
    failed=1
  fi
fi
# No command in a workspace that holds TOOL's data folder (Seatbelt).
if [ "$os" = macos ]; then
  run_group "data folder" "sandbox::tests::data_folder::macos_starts_no_command" 1
  if ! grep -q '^SANDBOX_EVIDENCE_DATA_FOLDER os=macos ' <<<"$evidence"; then
    echo "::error::no SANDBOX_EVIDENCE_DATA_FOLDER line"
    failed=1
  fi
fi

# Conditions the result depends on (Windows: the CI-only NUL and mount point
# manager grants and the pinned Git for Windows; see ci.yml).
if [ "$os" = windows ]; then
  conditions="SANDBOX_EVIDENCE_CONDITIONS os=windows device_dacls=\"${HARNESS_CI_DEVICE_GRANT:-stock DACLs, no CI grant}\" git=\"$(git --version)\""
  if [ -n "${HARNESS_CI_DEVICE_GRANT:-}" ]; then
    conditions+=" scope=\"verified with the CI-only NUL + MountPointManager grants (Windows 11-class device DACLs), not stock Windows Server\""
  fi
  evidence+="$conditions"$'\n'
  # Did the pinned Python (first on PATH, see ci.yml) start inside the
  # AppContainer? Taken from the code verifier's real run. Reported only.
  if [ -n "${PINNED_PYTHON_VERSION:-}" ]; then
    started=no
    if grep -q 'real run verdict: Passed on WindowsAppContainer' <<<"$python_verdict"; then
      started=yes
    else
      echo "::warning::the pinned Python did not start inside the AppContainer: ${python_verdict:0:600}"
    fi
    evidence+="SANDBOX_EVIDENCE_PYTHON os=windows pinned=$PINNED_PYTHON_VERSION on_path=\"$(command -v python)\" started_in_appcontainer=$started"$'\n'
  fi
  # The AppContainer must have run the pinned Git for Windows.
  if [ -n "${GIT_FOR_WINDOWS_VERSION:-}" ] &&
    ! grep -qF "APPCONTAINER_PROBE git --version -> exit 0: git version $GIT_FOR_WINDOWS_VERSION" <<<"$evidence"; then
    echo "::error::the AppContainer did not run the pinned Git for Windows $GIT_FOR_WINDOWS_VERSION"
    failed=1
  fi
fi

{
  echo
  echo '```'
  printf '%s\n' "$evidence" | sed '/^$/d'
  echo '```'
} >>"$summary"
printf '%s\n' "$evidence" | sed '/^$/d'
grep -q '^SANDBOX_EVIDENCE os=' <<<"$evidence" || failed=1
# The real in-sandbox swap attempt must have run on this OS.
if ! grep -q "^SANDBOX_EVIDENCE_SWAP os=$os " <<<"$evidence"; then
  echo "::error::no SANDBOX_EVIDENCE_SWAP line: the workspace link swap was not attempted inside the sandbox"
  failed=1
fi

exit "$failed"
