#!/usr/bin/env bash
# The native Rune app's test run for CI (Linux and macOS): `cargo test --locked`, with the suite run ONCE.
#
# Why not plain `cargo test --locked`: tests/large_account_budget.rs and tests/photos_first_screen_budget.rs include every
# module of src/main.rs by #[path], so each of those two test binaries also carries the whole unit suite (~4,000 tests,
# ~29 min on the Linux runner) next to the real bin: three runs of it, ~90 min, over the 100-minute job limit (PR #518,
# run 50510747929; every test passed). Here the bin and every other test target run unfiltered, then the two budget
# binaries run only their own test (`--exact`); the count guard's `--only-test` checks that each ran exactly that one.
#
# Usage (from native/beebeeb-drive-rune): bash ../../scripts/native-rune-test.sh <log-file>
# Writes the whole cargo output of both runs to <log-file>; exits non-zero if either run did. A test target added later
# is run in the first part (the list is read from `cargo metadata`); only the names below are held back for the second.
set -uo pipefail
log="${1:?usage: native-rune-test.sh <log-file>}"

# <test target>=<its one test>: keep in step with the --only-test flags in .github/workflows/ci.yml.
budgets=(
  "large_account_budget=large_account_stays_inside_its_budgets"
  "photos_first_screen_budget=the_first_screen_of_photos_draws_while_the_sync_engine_writes"
)

held=""; for b in "${budgets[@]}"; do held="$held ${b%%=*}"; done
others=$(cargo metadata --no-deps --format-version 1 --locked | python3 -c '
import json, sys
held = sys.argv[1].split()
for package in json.load(sys.stdin)["packages"]:
    for target in package["targets"]:
        if "test" in target["kind"] and target["name"] not in held:
            print(target["name"])
' "$held") || exit 1

# No --examples: with an explicit target list cargo would also RUN each example in test mode (bench_large includes the
# whole app too: another ~4,000-test run). Plain `cargo test` only builds them; the clippy and check steps cover them.
args=(--bins)
for t in $others; do args+=(--test "$t"); done
# A sign-in in a test has 30 seconds and stretches a password in a build that is not optimised. A Mac with many cores runs
# too many of them side by side.
if [ "$(uname)" = Darwin ]; then
  cores=$(sysctl -n hw.ncpu)
  export RUST_TEST_THREADS="${RUST_TEST_THREADS:-$(( cores < 3 ? cores : 3 ))}"
fi

: > "$log"
status=0
cargo test --locked --no-fail-fast "${args[@]}" >> "$log" 2>&1 || status=$?

budget_args=(); names=()
for b in "${budgets[@]}"; do budget_args+=(--test "${b%%=*}"); names+=("${b#*=}"); done
cargo test --locked --no-fail-fast "${budget_args[@]}" -- --exact "${names[@]}" >> "$log" 2>&1 || status=$?
exit "$status"
