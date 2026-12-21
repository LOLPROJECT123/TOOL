#!/usr/bin/env bash
# Linux / macOS sandbox evidence for PR #73 (background commands, RunOptions).
#
# Run from anywhere inside the repo on a Linux machine with bubblewrap, or on
# a Mac (Seatbelt, /usr/bin/sandbox-exec is part of macOS):
#
#     bash gateway/scripts/verify-sandbox-unix.sh
#
# It builds the gateway, runs the cfg(unix) sandbox tests with
# HARNESS_REQUIRE_UNIX_SANDBOX=1 (a missing sandbox tool is a FAILURE, not a
# skip), then the full test suite, and writes everything to one log file to
# paste into the PR. It installs nothing and needs no network once the cargo
# dependencies are fetched (it uses --offline if they are already present).
#
# What the tests prove (gateway/src/sandbox/tests/run_opts.rs, mod unix, and
# gateway/src/sandbox/lifecycle/tests.rs):
#   - process tree kill on cancel, timeout, dropped run, and after exit
#     (a shell plus background `sleep`s, checked with pgrep)
#   - caller env reaches the command (bwrap --setenv / Seatbelt env), the
#     gateway's own env does not, HOME is the gateway-owned agent home
#   - the home is writable in workspace_write, not in read_only; a folder
#     outside workspace and home can be neither read nor written
#   - background commands through the real router: stop really ends the
#     process (pgrep), GateLog outcome, session isolation; approvals bound
#     to the workspace HEAD (#27), spawn/stop charged to the call budget,
#     a helper stays in its parent's fork and session
#
# CI runs the same tests on every push (.github/scripts/sandbox-evidence.sh,
# Ubuntu + macOS arm64/Intel). This script is for checking another Linux
# distribution or macOS version locally; please post the log either way.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
gateway="$(cd "$here/.." && pwd)"
cd "$gateway"

os="$(uname -s)"
log="$gateway/target/verify-sandbox-unix-$(date +%Y%m%d-%H%M%S).log"
mkdir -p "$gateway/target"
: >"$log"
say() { printf '%s\n' "$*" | tee -a "$log"; }
fail() { say "FAILED: $*"; say "Log: $log"; exit 1; }

say "== verify-sandbox-unix.sh =="
say "date:   $(date -u +%Y-%m-%dT%H:%M:%SZ)"
say "commit: $(git -C "$gateway" rev-parse HEAD 2>/dev/null || echo unknown)"
say "uname:  $(uname -a)"
command -v cargo >/dev/null || fail "cargo not found (install Rust from https://rustup.rs)"
say "rustc:  $(rustc -V)"
command -v pgrep >/dev/null || fail "pgrep not found (procps on Linux); the tree-kill tests need it"

case "$os" in
  Linux)
    command -v bwrap >/dev/null || fail "bwrap not found. Install bubblewrap (e.g. apt install bubblewrap / dnf install bubblewrap) and rerun."
    say "bwrap:  $(bwrap --version)"
    # Unprivileged user namespaces must work (Ubuntu 24.04+ AppArmor may block them).
    if ! bwrap --unshare-all --die-with-parent --ro-bind / / /bin/true 2>>"$log"; then
      fail "bwrap cannot create a sandbox here (unprivileged user namespaces blocked?). See the log."
    fi
    say "bwrap smoke test: ok"
    ;;
  Darwin)
    [ -x /usr/bin/sandbox-exec ] || fail "/usr/bin/sandbox-exec not found"
    say "macOS:  $(sw_vers -productVersion 2>/dev/null || echo unknown)"
    /usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true 2>>"$log" || fail "sandbox-exec cannot run a trivial profile"
    say "sandbox-exec smoke test: ok"
    ;;
  *) fail "unsupported OS $os (Linux or macOS only)";;
esac

offline=""
if cargo fetch --offline >/dev/null 2>&1; then offline="--offline"; fi
export HARNESS_REQUIRE_UNIX_SANDBOX=1
export RUST_BACKTRACE=1

say ""
say "== build (cargo test --no-run $offline) =="
cargo test $offline --no-run 2>&1 | tee -a "$log" || fail "build"

run_filter() {
  local name="$1" filter="$2" min="$3"
  say ""
  say "== $name (cargo test $filter) =="
  local out
  set +e
  out="$(cargo test $offline -- "$filter" --nocapture --test-threads=1 2>&1)"
  local rc=$?
  set -e
  printf '%s\n' "$out" >>"$log"
  printf '%s\n' "$out" | grep -E '^test |test result|SKIPPED|panicked' || true
  [ $rc -eq 0 ] || fail "$name"
  # Guard against a filter that matched nothing or tests that skipped.
  local ran
  ran="$(printf '%s\n' "$out" | grep -oE 'test result: ok\. [0-9]+ passed' | awk '{s += $4} END {print s + 0}')"
  [ "$ran" -ge "$min" ] || fail "$name: only $ran tests passed, expected at least $min"
  if printf '%s\n' "$out" | grep -q 'SKIPPED'; then fail "$name: a test skipped although proof was required"; fi
  say "$name: $ran passed"
}

run_filter "unix sandbox evidence" "sandbox::tests::run_opts::unix::" 7
run_filter "background commands via the router" "sandbox::lifecycle::tests::" 29
run_filter "GateLog" "sandbox::tests::gatelog::" 6

say ""
say "== full suite =="
set +e
cargo test $offline 2>&1 | tee -a "$log" | grep -E 'test result|FAILED|panicked'
rc=${PIPESTATUS[0]}
set -e
[ "$rc" -eq 0 ] || fail "full suite (see log for the failing tests)"

say ""
say "ALL PASSED on $os. Post this log on PR #73: $log"
