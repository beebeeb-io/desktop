#!/usr/bin/env python3
"""Validate saved, unfiltered `cargo test` output, reporting each test binary.

Only src/main.rs (the entry-point shim) and doctests may be empty. The library
and every integration test binary must execute tests. Cargo's exit code is
required: successful earlier binaries must not conceal a later build failure.

A shrinking suite fails too. `scripts/cargo-test-floors.txt` (or `--floors`) gives a floor per test binary and
OS: a binary named there that executes fewer tests than its floor fails the run. `--expect <header part>` names a
binary that must be in the log at all (a crate with no library, such as the native app, has no other anchor).
`--allow-empty <header part>` names a binary that may execute zero tests on this run's OS because its whole file is
OS-gated (e.g. `#![cfg(unix)]` on Windows). It must still be in the log, and it only excuses that one binary.
"""

import argparse
import platform
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def this_os():
    return {"Linux": "linux", "Windows": "windows", "Darwin": "macos"}.get(platform.system(), "other")


def read_floors(path, os_name):
    """`<os> <floor> <part of the binary's header>` per line; `#` starts a comment. Only this OS's lines count."""
    floors = []
    for number, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split(None, 2)
        if len(parts) != 3 or parts[0] not in ("linux", "windows", "macos") or not parts[1].isdigit():
            raise ValueError(f"{path.name}:{number}: expected '<linux|windows|macos> <floor> <header part>'")
        if parts[0] == os_name:
            floors.append((parts[2], int(parts[1])))
    return floors


def normalize_binary_header(header):
    """Normalize the binary path in a cargo test header for matching.

    Rust 1.100.0 changed the test binary layout from
    ``target/debug/deps/<name>-<hash>`` to
    ``target/debug/build/<pkg>/<hash>/out/<name>-<hash>``.
    This rewrites the latter to the former so that floor keys and ``--expect``
    values written as ``deps/<name>-`` keep working under both layouts.
    """
    return re.sub(r"build/[^/]+/[0-9a-f]+/out/", "deps/", header)


def check(log, cargo_exit_code, floors=(), expected=(), retried_ok=False, allow_skip=(), allow_empty=(), only_test=()):
    seen_expected = set()
    seen_only = set()
    current_tests = []
    seen_allow_empty = set()
    all_headers = []
    current = None
    current_normalized = None
    announced = None
    binaries = 0
    total = 0
    library_seen = False
    filtered_total = 0
    for raw in log.splitlines():
        line = re.sub(r"\x1b\[[0-9;]*m", "", raw).strip()
        ran = re.match(r"test (\S+) \.\.\. ", line)
        if ran and ran.group(1) in allow_skip:
            raise ValueError(f"{ran.group(1)} ran although it was named in --allow-skip")
        if ran and current is not None:
            current_tests.append((ran.group(1), line.endswith(" ok")))
        if line.startswith(("Running ", "Doc-tests ")):
            if current is not None:
                raise ValueError(f"missing result for {current}")
            current = line.replace("\\", "/")
            current_normalized = normalize_binary_header(current)
            announced = None
            current_tests = []
        elif re.fullmatch(r"running \d+ tests?", line):
            if current is None or announced is not None:
                raise ValueError("test count without a unique binary header")
            announced = int(line.split()[1])
        elif line.startswith("test result:"):
            match = re.fullmatch(
                r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; "
                r"(\d+) ignored; (\d+) measured; (\d+) filtered out; finished in .+",
                line,
            )
            if match is None or current is None or announced is None:
                raise ValueError("malformed or orphaned test result")
            result, passed, failed, ignored, measured, filtered = match.groups()
            passed, failed, ignored, measured, filtered = map(
                int, (passed, failed, ignored, measured, filtered)
            )
            executed = passed + failed
            print(f"{current}: {passed} passed; {failed} failed; {ignored} ignored; "
                  f"{filtered} filtered; {executed} executed")
            all_headers.append(current)
            if result != "ok" or failed:
                if not retried_ok:
                    raise ValueError(f"failed tests in {current}")
                print(f"  (retried-ok: {failed} failure(s) accepted — retried and passed)")
            # --only-test: this binary was run for one named test (`-- --exact <name>`), the rest of what it carries
            # is filtered out on purpose. It must have executed exactly that test, and it must have passed.
            only = [(part, name) for part, name in only_test if part in current_normalized]
            for part, name in only:
                seen_only.add(part)
                if (executed, passed) != (1, 1) or current_tests != [(name, True)]:
                    raise ValueError(f"{current} must run exactly the one test {name} (ran {len(current_tests)}: "
                                     f"{', '.join(n for n, _ in current_tests) or 'none'})")
            if filtered and not allow_skip and not only:
                raise ValueError(f"inconsistent or filtered count in {current}")
            if not only:
                filtered_total += filtered
            if announced != executed + ignored + measured:
                raise ValueError(f"inconsistent or filtered count in {current}")
            named = [part for part in expected if part in current_normalized]
            seen_expected.update(named)
            excused = [part for part in allow_empty if part in current_normalized]
            seen_allow_empty.update(excused)
            empty_allowed = (
                current.startswith(("Running unittests src/main.rs (", "Doc-tests ")) and not named
            ) or bool(excused)
            if executed == 0 and not empty_allowed:
                raise ValueError(f"zero executed tests in {current}")
            for part, floor in floors:
                if part in current_normalized and executed < floor:
                    raise ValueError(f"{executed} executed tests in {current}: below the floor of {floor} for '{part}'")
            library_seen |= current.startswith("Running unittests src/lib.rs (")
            binaries += 1
            total += executed
            current = None
            current_normalized = None
    if current is not None:
        raise ValueError(f"missing result for {current}")
    unseen_only = [part for part, _ in only_test if part not in seen_only]
    if unseen_only:
        raise ValueError(f"--only-test binary not in the log: {', '.join(unseen_only)}")
    unseen = [part for part in allow_empty if part not in seen_allow_empty]
    if unseen:
        raise ValueError(f"--allow-empty binary not in the log: {', '.join(unseen)}")
    missing = [part for part in expected if part not in seen_expected]
    if missing:
        found = "; ".join(all_headers) if all_headers else "(none)"
        raise ValueError(f"expected test binary not in the log: {', '.join(missing)}\n"
                         f"  headers found: {found}")
    # A crate with no library names its binaries with --expect instead.
    if (not library_seen and not expected) or total == 0:
        raise ValueError("missing library results or zero total executed tests")
    # A floor that matched no binary in this log is silently useless when the crate's binaries
    # are a subset of the floors file.  But if the binary NAME appeared in a header and only the
    # PATH prefix kept the floor from matching, the normalization missed a new layout: fail loud.
    for part, floor in floors:
        stem = part.rsplit("/", 1)[-1] if "/" in part else part
        matched = any(part in normalize_binary_header(h) for h in all_headers)
        stem_seen = any(stem in h for h in all_headers)
        if not matched and stem_seen:
            raise ValueError(
                f"floor '{part}' did not match any binary, but '{stem}' appeared in a header "
                f"(a cargo test-binary layout change?); headers: "
                + "; ".join(h for h in all_headers if stem in h))
    if allow_skip:
        # Each named skip filters exactly one test (it lives in one binary), so the filtered total must equal
        # the number of names: more = an unnamed skip, fewer = a named skip filtered nothing.
        if filtered_total > len(allow_skip):
            raise ValueError(f"{filtered_total} tests filtered out but only {len(allow_skip)} named in --allow-skip: unnamed skip")
        if filtered_total < len(allow_skip):
            raise ValueError(f"only {filtered_total} tests filtered out for {len(allow_skip)} --allow-skip names: a named skip filtered nothing")
    if cargo_exit_code != 0:
        if not retried_ok:
            raise ValueError(f"cargo exited {cargo_exit_code}")
        print(f"  (retried-ok: cargo exit {cargo_exit_code} accepted — retried tests passed)")
    print(f"Total: {binaries} harnesses; {total} executed tests; cargo exit {cargo_exit_code}"
          + (" (retried-ok)" if retried_ok else ""))


def self_test():
    # Exercise the actual CLI in a throwaway directory, including its exit code.
    def fixture(header, passed, ignored=0, failed=0):
        result = "FAILED" if failed else "ok"
        return (f"{header}\nrunning {passed + ignored + failed} tests\n"
                f"test result: {result}. {passed} passed; {failed} failed; "
                f"{ignored} ignored; 0 measured; 0 filtered out; finished in 0.01s\n")

    lib = "Running unittests src/lib.rs (target/debug/deps/beebeeb_desktop_lib-123.exe)"
    main = "Running unittests src/main.rs (target/debug/deps/beebeeb_desktop-123.exe)"
    integration = "Running tests/keychain.rs (target/debug/deps/keychain-123.exe)"
    good = fixture(lib, 3) + fixture(main, 0) + fixture(integration, 2) + fixture("Doc-tests beebeeb_desktop_lib", 0)

    # Rust 1.100.0 build-dir layout (target/debug/build/<pkg>/<hash>/out/<name>-<hash>).
    lib_new = "Running unittests src/lib.rs (target/debug/build/beebeeb-desktop/3022ce26a550e19b/out/beebeeb_desktop_lib-3022ce26a550e19b.exe)"
    main_new = "Running unittests src/main.rs (target/debug/build/beebeeb-desktop/637571ebd75c1d7e/out/beebeeb_desktop-637571ebd75c1d7e.exe)"
    integration_new = "Running tests/keychain.rs (target/debug/build/beebeeb-desktop/e67133c14ef54448/out/keychain-e67133c14ef54448.exe)"
    good_new = fixture(lib_new, 3) + fixture(main_new, 0) + fixture(integration_new, 2) + fixture("Doc-tests beebeeb_desktop_lib", 0)

    # Engine crate headers in the new layout (the actual failure).
    engine_lib_new = "Running unittests src/lib.rs (target/debug/build/beebeeb-engine/7a5ce8432d6e66ba/out/beebeeb_engine-7a5ce8432d6e66ba)"
    engine_integration_new = "Running tests/fake_api_account.rs (target/debug/build/beebeeb-engine/30f73210a9ab05d8/out/fake_api_account-30f73210a9ab05d8)"
    engine_good_new = fixture(engine_lib_new, 1939) + fixture(engine_integration_new, 8) + fixture("Doc-tests beebeeb_engine", 0)

    floor_cases = [
        # (name, log, floors file text, --expect values, expected error)
        ("library at its floor", good, "linux 3 deps/beebeeb_desktop_lib-\n", [], None),
        ("library one below its floor", good, "linux 4 deps/beebeeb_desktop_lib-\n", [], "below the floor of 4"),
        ("a 300-test drop", fixture(lib, 2040), "linux 2300 deps/beebeeb_desktop_lib-\n", [], "below the floor of 2300"),
        ("another OS's floor is not this one's", good, "windows 400 deps/beebeeb_desktop_lib-\n", [], None),
        ("malformed floors file", good, "linux many deps/x\n", [], "expected '<linux|windows|macos> <floor> <header part>'"),
        ("expected binary present", good, "", ["src/lib.rs"], None),
        ("expected binary missing", good, "", ["deps/beebeeb_engine-"], "expected test binary not in the log"),
        ("binary-only crate, expected and run", fixture(main, 9), "", ["src/main.rs"], None),
        ("binary-only crate that ran nothing", fixture(main, 0), "", ["src/main.rs"], "zero executed tests"),
        ("binary-only crate without --expect", fixture(main, 9), "", [], "missing library results"),
        # ── Rust 1.100.0 build-dir layout ────────────────────────────────────────────────
        ("new layout: library at its floor", good_new, "linux 3 deps/beebeeb_desktop_lib-\n", [], None),
        ("new layout: library one below its floor", good_new, "linux 4 deps/beebeeb_desktop_lib-\n", [], "below the floor of 4"),
        ("new layout: --expect matches via normalization", engine_good_new,
         "linux 1760 deps/beebeeb_engine-\n", ["deps/beebeeb_engine-"], None),
        ("new layout: --expect still fails for absent binary", good_new,
         "", ["deps/beebeeb_engine-"], "expected test binary not in the log"),
        ("new layout: missing binary message lists headers", good_new,
         "", ["deps/beebeeb_engine-"], "headers found"),
        ("new layout: engine floor applies", engine_good_new,
         "linux 1760 deps/beebeeb_engine-\n", ["deps/beebeeb_engine-"], None),
        ("new layout: engine floor catches a drop", engine_good_new,
         "linux 2000 deps/beebeeb_engine-\n", ["deps/beebeeb_engine-"], "below the floor of 2000"),
    ]
    # task 2536: --allow-skip accepts exactly the named, documented testrig skips, nothing else.
    skip_a, skip_b = "link_health::tests::an_unresolvable_host_is_offline", "staged_and_kept_copies_go_under_the_identitys_folder"
    allow2 = ["--allow-skip", skip_a, "--allow-skip", skip_b]
    skipped = (fixture(lib, 3).replace("0 filtered", "1 filtered") + fixture(main, 0)
               + fixture(integration, 2).replace("0 filtered", "1 filtered") + fixture("Doc-tests beebeeb_desktop_lib", 0))
    skip_cases = [
        # (name, log, extra args, expected error)
        ("allow-skip: the two named skips, one filtered each", skipped, allow2, None),
        ("allow-skip: filtered without the flag still fails", skipped, [], "inconsistent or filtered count"),
        ("allow-skip: a third, unnamed filter fails", skipped.replace("0 filtered", "1 filtered", 1), allow2, "unnamed skip"),
        ("allow-skip: two filtered, only one named", skipped, allow2[:2], "unnamed skip"),
        ("allow-skip: a named skip that filtered nothing", good, allow2, "filtered nothing"),
        ("allow-skip: a named test that ran anyway", skipped + f"test {skip_a} ... ok\n", allow2, "ran although"),
    ]
    # fin-07d: an OS-gated test file (tests/finder_calls_under_listing_load.rs is #![cfg(unix)]) runs 0 tests on Windows.
    gated_header = "Running tests/finder_calls_under_listing_load.rs (target/debug/deps/finder_calls_under_listing_load-123.exe)"
    gated_zero = good + fixture(gated_header, 0)
    gated_part = "tests/finder_calls_under_listing_load.rs ("
    empty_cases = [
        # (name, log, extra args, expected error)
        ("allow-empty: the named OS-gated binary runs zero tests", gated_zero, ["--allow-empty", gated_part], None),
        ("allow-empty: the same log without the flag still fails", gated_zero, [], "zero executed tests in " + gated_header),
        ("allow-empty: the named binary may also run tests", good + fixture(gated_header, 1), ["--allow-empty", gated_part], None),
        ("allow-empty: another empty binary is not excused", gated_zero + fixture("Running tests/other.rs (target/debug/deps/other-1.exe)", 0),
         ["--allow-empty", gated_part], "zero executed tests in Running tests/other.rs"),
        ("allow-empty: the named binary missing from the log", good, ["--allow-empty", gated_part], "--allow-empty binary not in the log"),
        ("allow-empty: the empty library is not excused", fixture(lib, 0) + fixture(gated_header, 0), ["--allow-empty", gated_part], "zero executed tests in " + lib),
    ]
    # fin-07e: the two budget binaries include the app's modules, so they carry the whole unit suite; CI runs them with
    # `-- --exact <name>` and `--only-test` holds each to exactly that one passing test.
    budget_header = "Running tests/large_account_budget.rs (target/debug/deps/large_account_budget-123)"
    budget_part = "deps/large_account_budget-"
    budget_name = "large_account_stays_inside_its_budgets"

    def budget_log(tests=(budget_name,), filtered=4032, result="ok"):
        body = "".join(f"test {name} ... {result}\n" for name in tests)
        return (f"{budget_header}\nrunning {len(tests)} test\n{body}"
                f"test result: {result}. {len(tests)} passed; 0 failed; 0 ignored; 0 measured; {filtered} filtered out; finished in 1s\n")

    only_args = ["--only-test", f"{budget_part}={budget_name}"]
    only_cases = [
        # (name, log, extra args, expected error)
        ("only-test: the one named test ran, the rest filtered", good + budget_log(), only_args, None),
        ("only-test: the same log without the flag still fails", good + budget_log(), [], "inconsistent or filtered count"),
        ("only-test: a different test ran", good + budget_log(("another_test",)), only_args, "must run exactly the one test"),
        ("only-test: two tests ran", good + budget_log((budget_name, "another_test")), only_args, "must run exactly the one test"),
        ("only-test: the unit suite ran next to it (no --exact)", good + budget_log((budget_name, "ui::tests::x")), only_args, "must run exactly the one test"),
        ("only-test: the binary is not in the log", good, only_args, "--only-test binary not in the log"),
        ("only-test: another binary's filter is not excused", good.replace("0 filtered", "5 filtered", 1) + budget_log(), only_args, "inconsistent or filtered count"),
        ("only-test: its filtered tests do not hide an --allow-skip mismatch", good + budget_log(), only_args + allow2, "filtered nothing"),
    ]
    cases = [
        ("positive per-binary counts", good, 0, None),
        ("Windows CRLF, paths and ANSI", good.replace("/", "\\").replace("\n", "\r\n").replace("Running", "\x1b[32mRunning\x1b[0m"), 0, None),
        ("new layout: positive per-binary counts", good_new, 0, None),
        ("new layout: Windows CRLF and ANSI", good_new.replace("/", "\\").replace("\n", "\r\n").replace("Running", "\x1b[32mRunning\x1b[0m"), 0, None),
        ("zero-test log", fixture(lib, 0), 0, "zero executed tests"),
        ("ignored-only library", fixture(lib, 0, ignored=3), 0, "zero executed tests"),
        ("empty integration after passing library", fixture(lib, 3) + fixture(integration, 0), 0, "zero executed tests"),
        ("empty log", "", 0, "missing library results"),
        ("summary without header", good.split("\n", 1)[1], 0, "test count without"),
        ("truncated next binary", fixture(lib, 3) + integration, 0, "missing result"),
        ("missing library", fixture(integration, 2), 0, "missing library results"),
        ("failed test", fixture(lib, 2, failed=1), 0, "failed tests"),
        ("nonzero cargo exit after passing tests", good, 101, "cargo exited 101"),
        ("inconsistent count", fixture(lib, 3).replace("running 3", "running 4"), 0, "inconsistent or filtered count"),
        ("filtered run", fixture(lib, 3).replace("0 filtered", "2 filtered"), 0, "inconsistent or filtered count"),
    ]
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "cargo-test.log"
        # The repo's own floors are for real binaries; these fixtures run 3 tests under the same names.
        no_floors = Path(directory) / "no-floors.txt"
        no_floors.write_text("", encoding="utf-8")
        for name, log, cargo_exit, error in cases:
            path.write_text(log, encoding="utf-8")
            run = subprocess.run(
                [sys.executable, str(Path(__file__).resolve()), str(path),
                 "--cargo-exit-code", str(cargo_exit), "--floors", str(no_floors)], capture_output=True, text=True,
            )
            expected = 1 if error else 0
            if run.returncode != expected or (error and error not in run.stderr):
                raise AssertionError(f"{name}: expected exit {expected} / {error!r}, "
                                     f"got {run.returncode}\n{run.stdout}\n{run.stderr}")
            if error is None and "4 harnesses; 5 executed tests" not in run.stdout:
                raise AssertionError(f"{name}: per-binary aggregation failed: {run.stdout}")
            print(f"PASS {name}: guard exit {run.returncode}" + (f"; {run.stderr.strip()}" if error else ""))
        for name, log, extra, error in skip_cases + empty_cases + only_cases:
            path.write_text(log, encoding="utf-8")
            run = subprocess.run(
                [sys.executable, str(Path(__file__).resolve()), str(path), "--cargo-exit-code", "0",
                 "--floors", str(no_floors)] + extra, capture_output=True, text=True,
            )
            expected = 1 if error else 0
            if run.returncode != expected or (error and error not in run.stderr):
                raise AssertionError(f"{name}: expected exit {expected} / {error!r}, "
                                     f"got {run.returncode}\n{run.stdout}\n{run.stderr}")
            print(f"PASS {name}: guard exit {run.returncode}" + (f"; {run.stderr.strip()}" if error else ""))
        floors_path = Path(directory) / "floors.txt"
        for name, log, floors, expects, error in floor_cases:
            path.write_text(log, encoding="utf-8")
            floors_path.write_text(floors, encoding="utf-8")
            command = [sys.executable, str(Path(__file__).resolve()), str(path), "--cargo-exit-code", "0",
                       "--floors", str(floors_path), "--os", "linux"]
            for part in expects:
                command += ["--expect", part]
            run = subprocess.run(command, capture_output=True, text=True)
            expected = 1 if error else 0
            if run.returncode != expected or (error and error not in run.stderr):
                raise AssertionError(f"{name}: expected exit {expected} / {error!r}, "
                                     f"got {run.returncode}\n{run.stdout}\n{run.stderr}")
            print(f"PASS {name}: guard exit {run.returncode}" + (f"; {run.stderr.strip()}" if error else ""))
    print(f"Self-test: {len(cases) + len(floor_cases) + len(skip_cases) + len(empty_cases) + len(only_cases)} passed; 0 failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", nargs="?", type=Path)
    parser.add_argument("--cargo-exit-code", type=int)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--floors", type=Path, default=Path(__file__).resolve().parent / "cargo-test-floors.txt",
                        help="floors per test binary and OS (default: cargo-test-floors.txt beside this script)")
    parser.add_argument("--os", default=this_os(), help="whose floors apply (default: this machine's)")
    parser.add_argument("--expect", action="append", default=[], metavar="HEADER_PART",
                        help="a test binary that must be in the log, by a part of its 'Running ...' header")
    parser.add_argument("--allow-empty", action="append", default=[], metavar="HEADER_PART",
                        help="a test binary whose whole file is OS-gated and so runs zero tests on this OS (repeatable); "
                             "it must still be in the log, and only it may be empty")
    parser.add_argument("--only-test", action="append", default=[], metavar="HEADER_PART=TEST",
                        help="fin-07e: a test binary that carries the whole unit suite (it includes the app's modules) and is run "
                             "for one test (`-- --exact TEST`). It must be in the log, execute exactly that one test, and pass it; "
                             "only its own filtered count is excused (repeatable)")
    parser.add_argument("--retried-ok", action="store_true",
                        help="accept failures and a non-zero cargo exit (task 2448: the CI retry script already "
                             "confirmed they pass); the binary, floor and count checks still apply")
    parser.add_argument("--allow-skip", action="append", default=[], metavar="TEST",
                        help="task 2536: a documented testrig skip (repeatable). With it, a filtered log passes only if "
                             "the filtered total equals the number of names and none of the named tests ran")
    args = parser.parse_args()
    if args.self_test:
        self_test()
    else:
        if args.log is None or args.cargo_exit_code is None:
            parser.error("log and --cargo-exit-code are required")
        try:
            floors = read_floors(args.floors, args.os) if args.floors.exists() else []
            check(args.log.read_text(encoding="utf-8"), args.cargo_exit_code, floors, args.expect,
                  retried_ok=args.retried_ok, allow_skip=tuple(args.allow_skip),
                  allow_empty=tuple(args.allow_empty),
                  only_test=tuple(tuple(item.split("=", 1)) for item in args.only_test))
        except (ValueError, OSError) as error:
            print(f"FAIL: {error}", file=sys.stderr)
            return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
