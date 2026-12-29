#!/usr/bin/env bash
# ci-retry-flaky-tests.sh: one second look, alone, at a few red tests in CI (task 2448).
#
# Usage:
#   ci-retry-flaky-tests.sh <cargo-test-log> <allow-list> [--crate-dir <dir>] [--cargo-args "<words>"]
#                           [--summary <file>] [--self-test]
#
# Call it only after a red `cargo test`, with the log of that run and the allow-list. The rules:
#   - A red test on the list has two more tries, a red test that is not on it has ONE, each alone (--exact).
#   - More than 3 red tests that are not on the list: exit 1 at once, nothing is run again, each is named.
#   - A log that names no red test: exit 1 (the build failed, or a test binary died).
#   - A second look is good only when cargo ended with 0 and at least one test passed in it: a name that no binary has
#     runs nothing and stays red.
#   - The first red is printed before the second look. A test that is green alone is named in a warning and in the
#     summary; one that is red again is named in both too. No test turns green without its name.
# Exit 0: every red test was green alone. Exit 1: red. Exit 2: called wrongly.
#
# --cargo-args: words for `cargo test`, split on spaces, put before the `--` (for example "--bins").
#
# The allow-list (scripts/ci-flaky-windows-cf-tests.txt) is one test path per line; lines
# starting with # and blank lines are ignored. The test path is everything before the first
# whitespace on a non-comment line.
#
# --self-test: run the built-in fixture tests and exit.
set -euo pipefail

# ── Parse arguments ──────────────────────────────────────────────────────────────────
log=""
allowlist=""
crate_dir="."
summary=""
cargo_args=()
self_test=false

# More red tests than this that are not on the list are no chance: they get no second look.
readonly MOST_UNLISTED=3

while [[ $# -gt 0 ]]; do
  case "$1" in
    --crate-dir) crate_dir="$2"; shift 2 ;;
    --summary)   summary="$2";   shift 2 ;;
    --cargo-args) read -ra cargo_args <<< "$2"; shift 2 ;;
    --self-test) self_test=true;  shift ;;
    *)
      if [[ -z "$log" ]]; then
        log="$1"
      elif [[ -z "$allowlist" ]]; then
        allowlist="$1"
      else
        echo "ci-retry-flaky-tests: unknown argument: $1" >&2; exit 2
      fi
      shift ;;
  esac
done

# ── Helpers ──────────────────────────────────────────────────────────────────────────

# Parse the allow-list into an associative array.
declare -A allowed
load_allowlist() {
  local file="$1"
  allowed=()
  while IFS= read -r raw || [[ -n "$raw" ]]; do
    local line="${raw%%#*}"
    line="${line## }"
    line="${line%% *}"      # first word before whitespace
    line="${line## }"
    [[ -z "$line" ]] && continue
    allowed["$line"]=1
  done < "$file"
}

# A cargo test log without its colours.
plain_log() {
  sed 's/\x1b\[[0-9;]*m//g' "$1"
}

# Extract failed test names from a cargo test log.
extract_failures() {
  local logfile="$1"
  local in_summary=false
  local saw_first_failures=false
  while IFS= read -r raw; do
    local line="$raw"
    line="${line#"${line%%[![:space:]]*}"}"                # ltrim
    line="${line%"${line##*[![:space:]]}"}"                # rtrim
    if [[ "$line" == "failures:" ]]; then
      if $saw_first_failures; then
        in_summary=true
      else
        saw_first_failures=true
      fi
      continue
    fi
    if $in_summary; then
      if [[ "$line" =~ ^test\ result: ]]; then
        # Reset for the next binary in the same log; do not stop here.
        in_summary=false
        saw_first_failures=false
        continue
      fi
      [[ -z "$line" ]] && continue
      echo "$line"
    fi
  done < <(plain_log "$logfile")
}

# Print what the full run said about one red test: the last 40 lines of its part, where the panic stands.
print_first_red() {
  local logfile="$1" name="$2"
  echo "== first red: $name"
  plain_log "$logfile" | awk -v head="---- $name stdout ----" '
    { sub(/\r$/, "") }
    $0 == head { inside = 1; next }
    /^---- .* ----$/ || $0 == "failures:" { inside = 0 }
    inside { print }
  ' | tail -n 40
}

# ── The retry runner (replaceable by a stub in self-test) ────────────────────────────

# Whether a second look counts as green: cargo ended with 0 and at least one test passed.
# Arguments: <exit code of cargo> <its output>
ran_and_passed() {
  local code="$1" output="$2" line sum=0
  [[ "$code" -eq 0 ]] || return 1
  while IFS= read -r line; do
    if [[ "$line" =~ ^test\ result:.*\ ([0-9]+)\ passed ]]; then
      sum=$((sum + BASH_REMATCH[1]))
    fi
  done <<< "$output"
  [[ $sum -ge 1 ]]
}

# Run one test alone. The self-test puts a stub in its place.
# Arguments: <crate_dir> <test_name>
# Returns: 0 if the test ran and passed, 1 otherwise.
retry_one_test() {
  local dir="$1" name="$2" output code=0
  output="$(cd "$dir" && CARGO_TERM_COLOR=never cargo test --locked ${cargo_args[@]+"${cargo_args[@]}"} -- --exact "$name" 2>&1)" || code=$?
  printf '%s\n' "$output"
  ran_and_passed "$code" "$output"
}

# ── Classify failures ────────────────────────────────────────────────────────────────

# Tell the failures on the allow-list from the others. A name that is red in two binaries counts once.
# Sets: unlisted (array), to_retry (assoc array).
declare -A to_retry
unlisted=()
classify_failures() {
  local failures_text="$1"
  local -A seen=()
  unlisted=()
  to_retry=()
  while IFS= read -r name; do
    [[ -z "$name" || -n "${seen[$name]+x}" ]] && continue
    seen["$name"]=1
    if [[ -z "${allowed[$name]+x}" ]]; then
      unlisted+=("$name")
    else
      to_retry["$name"]=1
    fi
  done <<< "$failures_text"
}

# ── Retry loop ───────────────────────────────────────────────────────────────────────

# Returns: 0 if all retried tests passed, 1 if any still fail.
# Sets: passed_on_retry (array), still_failing (array), summary_line (string).
passed_on_retry=()
still_failing=()
summary_line=""

run_retry_loop() {
  local dir="$1"
  local retried_count=$((${#to_retry[@]} + ${#unlisted[@]}))
  local test_name tries attempt ok
  passed_on_retry=()
  still_failing=()

  for test_name in "${!to_retry[@]}" "${unlisted[@]}"; do
    tries=1
    [[ -n "${to_retry[$test_name]+x}" ]] && tries=2
    ok=false
    for ((attempt = 1; attempt <= tries; attempt++)); do
      echo "ci-retry-flaky-tests: retry $attempt/$tries of $test_name"
      if retry_one_test "$dir" "$test_name"; then
        ok=true
        passed_on_retry+=("$test_name")
        break
      fi
    done
    if ! $ok; then
      still_failing+=("$test_name")
    fi
  done

  summary_line="flaky-retry: $retried_count test(s) retried, ${#passed_on_retry[@]} passed on retry: ${passed_on_retry[*]:-none}"
  echo "$summary_line"

  [[ ${#still_failing[@]} -eq 0 ]]
}

# ── The decision ─────────────────────────────────────────────────────────────────────

# Arguments: <log> <allow-list> <crate_dir> <summary file, or empty>
# Returns: 0 if every red test was green alone, 1 otherwise.
decide() {
  local log_file="$1" list_file="$2" dir="$3" summary_file="$4"
  local red name listed answer=0
  [[ -n "$summary_file" ]] || summary_file=/dev/null

  load_allowlist "$list_file"
  red="$(extract_failures "$log_file")"
  if [[ -z "$red" ]]; then
    echo "ci-retry-flaky-tests: the run was red and its log names no test" >&2
    return 1
  fi
  classify_failures "$red"

  if [[ ${#unlisted[@]} -gt $MOST_UNLISTED ]]; then
    echo "ci-retry-flaky-tests: ${#unlisted[@]} failure(s) NOT on the allow-list, more than $MOST_UNLISTED failures that are not on the list: no second look, failing now:" >&2
    for name in "${unlisted[@]}"; do
      echo "  $name" >&2
    done
    return 1
  fi

  echo "ci-retry-flaky-tests: ${#to_retry[@]} listed test(s) failed: up to 2 more tries each; ${#unlisted[@]} not on the list: 1 more try each."
  for name in "${!to_retry[@]}" "${unlisted[@]}"; do
    print_first_red "$log_file" "$name"
  done

  run_retry_loop "$dir" || answer=1
  echo "$summary_line" >> "$summary_file"
  # A blank line, so that the names below are a list in the summary.
  echo >> "$summary_file"

  for name in "${passed_on_retry[@]}"; do
    listed=""
    [[ -n "${to_retry[$name]+x}" ]] && listed=" (on the list)"
    # %2C is the comma: a bare one ends the title in a workflow command.
    echo "::warning title=Red in the full run%2C green alone::$name$listed"
    echo "- \`$name\`: red in the full run, green alone$listed" >> "$summary_file"
  done
  if [[ $answer -ne 0 ]]; then
    echo "ci-retry-flaky-tests: ${#still_failing[@]} test(s) still failing:" >&2
    for name in "${still_failing[@]}"; do
      echo "  $name: red again alone" >&2
      echo "- \`$name\`: red in the full run, red again alone" >> "$summary_file"
    done
  fi
  return "$answer"
}

# ── Self-test ────────────────────────────────────────────────────────────────────────

run_self_tests() {
  local tmp
  tmp="$(mktemp -d)"
  local pass=0
  local fail=0

  # Create a fixture allow-list
  cat > "$tmp/allow.txt" <<'ALLOWEOF'
# A comment
windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces   # 2448
windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept                       # 2448
ALLOWEOF

  # Fixture: a log with one listed failure
  cat > "$tmp/log-listed.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test something::passes ... ok
test windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces ... FAILED

failures:

---- windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces stdout ----
thread 'windows_cf::...' panicked at src/windows_cf/ld0105_f2b_native_tests.rs:385:9:
assertion failed

failures:
    windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces

test result: FAILED. 1809 passed; 1 failed; 5 ignored; 0 measured; 0 filtered out; finished in 240.11s
LOGEOF

  # ── Case (a): a listed failure is extracted and classified as retryable ─────
  load_allowlist "$tmp/allow.txt"
  local failures
  failures="$(extract_failures "$tmp/log-listed.txt")"
  classify_failures "$failures"

  if [[ ${#to_retry[@]} -eq 1 && ${#unlisted[@]} -eq 0 ]]; then
    echo "PASS case (a): a listed failure is extracted and classified for retry"
    pass=$((pass + 1))
  else
    echo "FAIL case (a): expected 1 retryable / 0 unlisted, got ${#to_retry[@]} / ${#unlisted[@]}"
    fail=$((fail + 1))
  fi

  # ── Case (b): an unlisted failure is told apart from the listed ones ───────
  cat > "$tmp/log-unlisted.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test some_other::test ... FAILED

failures:

---- some_other::test stdout ----
thread 'some_other::test' panicked at ...

failures:
    some_other::test

test result: FAILED. 1809 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 100.00s
LOGEOF

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-unlisted.txt")"
  classify_failures "$failures"

  if [[ ${#unlisted[@]} -eq 1 && ${#to_retry[@]} -eq 0 ]]; then
    echo "PASS case (b): an unlisted failure is counted as not on the list"
    pass=$((pass + 1))
  else
    echo "FAIL case (b): expected 0 retryable / 1 unlisted, got ${#to_retry[@]} / ${#unlisted[@]}"
    fail=$((fail + 1))
  fi

  # ── Case (c): a mix of listed + unlisted is split into the two kinds ───────
  cat > "$tmp/log-mix.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces ... FAILED
test some_other::real_bug ... FAILED

failures:

---- windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces stdout ----
---- some_other::real_bug stdout ----

failures:
    windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces
    some_other::real_bug

test result: FAILED. 1808 passed; 2 failed; 5 ignored; 0 measured; 0 filtered out; finished in 200.00s
LOGEOF

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-mix.txt")"
  classify_failures "$failures"

  if [[ ${#unlisted[@]} -eq 1 && ${#to_retry[@]} -eq 1 ]]; then
    echo "PASS case (c): a mix of listed + unlisted is split into the two kinds"
    pass=$((pass + 1))
  else
    echo "FAIL case (c): expected 1 retryable / 1 unlisted, got ${#to_retry[@]} / ${#unlisted[@]}"
    fail=$((fail + 1))
  fi

  # The cases below run the retry loop. Its output goes to a file: a line about a retry in a run's log always means a
  # real one.

  # ── Case (d): fails once then passes on retry → green + summary line ───────
  # Stub: first call fails, second call passes.
  local stub_call_count=0
  retry_one_test() {
    stub_call_count=$((stub_call_count + 1))
    if [[ $stub_call_count -le 1 ]]; then return 1; fi  # first retry fails
    return 0  # second retry passes
  }

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-listed.txt")"
  classify_failures "$failures"
  stub_call_count=0
  if run_retry_loop "$tmp" > "$tmp/out-d.txt" && [[ "$summary_line" == *"1 passed on retry"* ]]; then
    echo "PASS case (d): fails once then passes → green with summary line"
    pass=$((pass + 1))
  else
    echo "FAIL case (d): expected green + summary, got: $summary_line"
    fail=$((fail + 1))
  fi

  # ── Case (e): fails 3 times → red ─────────────────────────────────────────
  retry_one_test() { return 1; }  # always fails

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-listed.txt")"
  classify_failures "$failures"
  local loop_exit=0
  run_retry_loop "$tmp" > "$tmp/out-e.txt" || loop_exit=$?
  if [[ $loop_exit -ne 0 && ${#still_failing[@]} -eq 1 ]]; then
    echo "PASS case (e): fails 3 times → red (still_failing=${#still_failing[@]})"
    pass=$((pass + 1))
  else
    echo "FAIL case (e): expected red, got exit $loop_exit still_failing=${#still_failing[@]}"
    fail=$((fail + 1))
  fi

  # ── Case (f): two listed, one passes on retry, other still fails → red ─────
  cat > "$tmp/log-two.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces ... FAILED
test windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept ... FAILED

failures:

---- windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces stdout ----
---- windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept stdout ----

failures:
    windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces
    windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept

test result: FAILED. 1808 passed; 2 failed; 5 ignored; 0 measured; 0 filtered out; finished in 240.11s
LOGEOF

  # Stub: the f2b test passes on first retry, p1 always fails.
  retry_one_test() {
    local name="$2"
    if [[ "$name" == *f2b* ]]; then return 0; fi
    return 1  # p1 always fails
  }

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-two.txt")"
  classify_failures "$failures"
  loop_exit=0
  run_retry_loop "$tmp" > "$tmp/out-f.txt" || loop_exit=$?
  if [[ $loop_exit -ne 0 && ${#passed_on_retry[@]} -eq 1 && ${#still_failing[@]} -eq 1 ]]; then
    echo "PASS case (f): one passes, another still fails → red"
    pass=$((pass + 1))
  else
    echo "FAIL case (f): expected 1 passed + 1 still failing + red, got p=${#passed_on_retry[@]} f=${#still_failing[@]} exit=$loop_exit"
    fail=$((fail + 1))
  fi

  # ── Case (g): a passing log needs no retry ─────────────────────────────────
  cat > "$tmp/log-pass.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test something::passes ... ok

test result: ok. 1810 passed; 0 failed; 5 ignored; 0 measured; 0 filtered out; finished in 200.00s
LOGEOF

  failures="$(extract_failures "$tmp/log-pass.txt")"
  if [[ -z "$failures" ]]; then
    echo "PASS case (g): a passing log has no failures to retry"
    pass=$((pass + 1))
  else
    echo "FAIL case (g): expected no failures, got: [$failures]"
    fail=$((fail + 1))
  fi

  # ── Case (h): two binaries — binary 1 on listed, binary 2 on unlisted → both visible ──
  cat > "$tmp/log-two-bin-real.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces ... FAILED

failures:

---- windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces stdout ----
thread 'windows_cf::...' panicked at src/windows_cf/ld0105_f2b_native_tests.rs:385:9

failures:
    windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces

test result: FAILED. 1809 passed; 1 failed; 5 ignored; 0 measured; 0 filtered out; finished in 240.11s

Running tests/native_drive.rs (target/debug/deps/beebeeb_drive-def.exe)
running 500 tests
test drive::some_real_bug ... FAILED

failures:

---- drive::some_real_bug stdout ----
thread 'drive::some_real_bug' panicked at tests/native_drive.rs:42:5

failures:
    drive::some_real_bug

test result: FAILED. 499 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 100.00s
LOGEOF

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-two-bin-real.txt")"
  classify_failures "$failures"
  if [[ ${#unlisted[@]} -eq 1 && ${#to_retry[@]} -eq 1 ]]; then
    echo "PASS case (h): two binaries: each failure is found and lands with its own kind"
    pass=$((pass + 1))
  else
    echo "FAIL case (h): expected 1 retryable / 1 unlisted, got ${#to_retry[@]} / ${#unlisted[@]}"
    fail=$((fail + 1))
  fi

  # ── Case (i): two binaries both on listed tests → retried, both pass ──────────────
  cat > "$tmp/log-two-bin-listed.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests
test windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces ... FAILED

failures:

---- windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces stdout ----

failures:
    windows_cf::ld0105_native_tests::f2b::ld0105_f2b_native_a_buffered_robocopy_copies_a_file_served_in_session_pieces

test result: FAILED. 1809 passed; 1 failed; 5 ignored; 0 measured; 0 filtered out; finished in 240.11s

Running tests/native_drive.rs (target/debug/deps/beebeeb_drive-def.exe)
running 500 tests
test windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept ... FAILED

failures:

---- windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept stdout ----

failures:
    windows_cf::ld0105_native_tests::ld0105_p1_native_a_write_into_a_partly_downloaded_file_is_kept

test result: FAILED. 499 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 100.00s
LOGEOF

  retry_one_test() { return 0; }  # always passes on first retry

  load_allowlist "$tmp/allow.txt"
  failures="$(extract_failures "$tmp/log-two-bin-listed.txt")"
  classify_failures "$failures"
  local iloop_exit=0
  run_retry_loop "$tmp" > "$tmp/out-i.txt" || iloop_exit=$?
  if [[ $iloop_exit -eq 0 && "$summary_line" == *"2 test(s) retried"* ]]; then
    echo "PASS case (i): two binaries both on listed tests → retried, both pass"
    pass=$((pass + 1))
  else
    echo "FAIL case (i): expected 2 retried / 2 passed, got: $summary_line unlisted=${#unlisted[@]}"
    fail=$((fail + 1))
  fi

  # The cases below go through `decide`. Its output goes to a file: the runner would read its warnings as real ones.
  local code

  # ── Case (j): one unlisted, green alone → green, and named ─────────────────
  stub_call_count=0
  retry_one_test() { stub_call_count=$((stub_call_count + 1)); return 0; }
  : > "$tmp/summary-j.txt"
  code=0
  decide "$tmp/log-unlisted.txt" "$tmp/allow.txt" "$tmp" "$tmp/summary-j.txt" > "$tmp/out-j.txt" 2>&1 || code=$?
  if [[ $code -eq 0 && $stub_call_count -eq 1 ]] \
    && grep -qF -- '- `some_other::test`: red in the full run, green alone' "$tmp/summary-j.txt" \
    && grep -q '^::warning .*::some_other::test$' "$tmp/out-j.txt" \
    && grep -qxF '== first red: some_other::test' "$tmp/out-j.txt" \
    && grep -qF "thread 'some_other::test' panicked" "$tmp/out-j.txt"; then
    echo "PASS case (j): one unlisted, green alone: exit 0, its first red printed and its name in the summary"
    pass=$((pass + 1))
  else
    echo "FAIL case (j): expected exit 0, 1 try and the name in the summary, got exit $code, $stub_call_count tries"
    fail=$((fail + 1))
  fi

  # ── Case (k): one unlisted, red alone → red after exactly one try ──────────
  stub_call_count=0
  retry_one_test() { stub_call_count=$((stub_call_count + 1)); return 1; }
  : > "$tmp/summary-k.txt"
  code=0
  decide "$tmp/log-unlisted.txt" "$tmp/allow.txt" "$tmp" "$tmp/summary-k.txt" > "$tmp/out-k.txt" 2>&1 || code=$?
  if [[ $code -eq 1 && $stub_call_count -eq 1 ]] && grep -qF 'red again alone' "$tmp/summary-k.txt"; then
    echo "PASS case (k): one unlisted, red alone: exit 1 after exactly one try"
    pass=$((pass + 1))
  else
    echo "FAIL case (k): expected exit 1 after 1 try, got exit $code after $stub_call_count tries"
    fail=$((fail + 1))
  fi

  # ── Case (l): four unlisted → red, no try ──────────────────────────────────
  cat > "$tmp/log-four.txt" <<'LOGEOF'
Running unittests src/lib.rs (target/debug/deps/beebeeb_engine-abc.exe)
running 1810 tests

failures:

---- some_other::one stdout ----
---- some_other::two stdout ----
---- some_other::three stdout ----
---- some_other::four stdout ----

failures:
    some_other::one
    some_other::two
    some_other::three
    some_other::four

test result: FAILED. 1806 passed; 4 failed; 0 ignored; 0 measured; 0 filtered out; finished in 100.00s
LOGEOF

  stub_call_count=0
  retry_one_test() { stub_call_count=$((stub_call_count + 1)); return 0; }
  code=0
  decide "$tmp/log-four.txt" "$tmp/allow.txt" "$tmp" "" > "$tmp/out-l.txt" 2>&1 || code=$?
  if [[ $code -eq 1 && $stub_call_count -eq 0 ]] && grep -qF 'some_other::four' "$tmp/out-l.txt"; then
    echo "PASS case (l): four unlisted: exit 1, no try, each named"
    pass=$((pass + 1))
  else
    echo "FAIL case (l): expected exit 1 without a try, got exit $code after $stub_call_count tries"
    fail=$((fail + 1))
  fi

  # ── Case (m): a second look that ran no test is not green ──────────────────
  local none='test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1810 filtered out; finished in 0.01s'
  local one='test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1809 filtered out; finished in 0.01s'
  if ! ran_and_passed 0 "$none" && ran_and_passed 0 "$none"$'\n'"$one" && ! ran_and_passed 101 "$one"; then
    echo "PASS case (m): 0 passed is not good, 1 passed is, a red cargo never is"
    pass=$((pass + 1))
  else
    echo "FAIL case (m): ran_and_passed judged one of its three texts wrongly"
    fail=$((fail + 1))
  fi

  # ── Case (n): a red log that names no test → red ───────────────────────────
  printf '%s\n' 'error: could not compile `beebeeb-engine` (lib test) due to 1 previous error' > "$tmp/log-nameless.txt"
  stub_call_count=0
  code=0
  decide "$tmp/log-nameless.txt" "$tmp/allow.txt" "$tmp" "" > "$tmp/out-n.txt" 2>&1 || code=$?
  if [[ $code -eq 1 && $stub_call_count -eq 0 ]] && grep -qF 'its log names no test' "$tmp/out-n.txt"; then
    echo "PASS case (n): a red log without a name: exit 1"
    pass=$((pass + 1))
  else
    echo "FAIL case (n): expected exit 1 without a try, got exit $code after $stub_call_count tries"
    fail=$((fail + 1))
  fi

  echo "ci-retry-flaky-tests self-test: $pass passed; $fail failed"
  rm -rf "$tmp"
  [[ $fail -eq 0 ]] || exit 1
}

if $self_test; then
  run_self_tests
  exit 0
fi

# ── Main ───────────────────────────────────────────────────────────────

if [[ -z "$log" || -z "$allowlist" ]]; then
  echo "Usage: ci-retry-flaky-tests.sh <cargo-test-log> <allow-list> [--crate-dir <dir>] [--cargo-args \"<words>\"] [--summary <file>]" >&2
  exit 2
fi

if [[ ! -f "$log" ]]; then
  echo "ci-retry-flaky-tests: log file not found: $log" >&2
  exit 2
fi
if [[ ! -f "$allowlist" ]]; then
  echo "ci-retry-flaky-tests: allow-list not found: $allowlist" >&2
  exit 2
fi

answer=0
decide "$log" "$allowlist" "$crate_dir" "$summary" || answer=$?
exit "$answer"
