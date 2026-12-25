#!/usr/bin/env bash
# Runs a command that downloads build dependencies, and runs it again only when
# Maven Central or the Gradle plugin portal answered 429 or 5xx. At most 3
# tries, with growing pauses. Any other failure, a compile error included, ends
# the step on the first try.
#
# Usage: retry-download.sh command [args...]
# DOWNLOAD_RETRY_PAUSES: the two pauses in seconds (default "60 180").
set -uo pipefail

read -r -a pauses <<<"${DOWNLOAD_RETRY_PAUSES:-60 180}"
tries=3
log="$(mktemp)"
trap 'rm -f "$log"' EXIT

repos="https://(repo\.maven\.apache\.org|repo1\.maven\.org|plugins\.gradle\.org|plugins-artifacts\.gradle\.org)/"

for ((try = 1; ; try++)); do
  echo "Download try $try of $tries"
  "$@" 2>&1 | tee "$log"
  rc=${PIPESTATUS[0]}
  [ "$rc" -eq 0 ] && exit 0
  if grep -qE '^e: |Compilation error' "$log"; then
    echo "::error::compile error: not retried"
    exit "$rc"
  fi
  # Gradle prints the status on the line after the URL it could not fetch.
  if ! grep -A1 -E "Could not (GET|HEAD) '$repos" "$log" |
    grep -qE 'Received status code (429|5[0-9][0-9]) from server'; then
    echo "::error::not a 429 or 5xx answer from Maven Central or the Gradle plugin portal: not retried"
    exit "$rc"
  fi
  if [ "$try" -ge "$tries" ]; then
    echo "::error::the repository still answered 429 or 5xx after $tries tries"
    exit "$rc"
  fi
  pause="${pauses[try - 1]}"
  echo "::warning::the repository answered 429 or 5xx; trying again in $pause seconds"
  sleep "$pause"
done
