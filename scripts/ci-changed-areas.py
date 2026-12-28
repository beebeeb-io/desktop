#!/usr/bin/env python3
"""Decide which CI areas a change touches, from a list of changed paths.

Prints `macos=true|false` and `builds=true|false`. It fails OPEN: a path this script does not positively know to be
irrelevant turns an area on. An empty list, an unreadable list or any error also turns both on, so
a broken filter can only cost time, never skip a suite.

`macos` is the macOS-specific suite: `File Provider Swift (macOS)` and `Engine crate test (macOS)`.
Only the paths below are known NOT to reach it:

  docs/**, design/**   prose and design sources (no test opens them)
  *.md, LICENSE*       at any depth
  native/**            the native Rune app: its own Linux and Windows jobs; no macOS job builds or
                       tests it. One exception: native/beebeeb-drive-rune/Cargo.toml counts, because
                       the File Provider build reads the extension's version from it
  .github/ISSUE_TEMPLATE/**, .github/*.md

There is no Tauri suite any more (the Tauri app went in 0.9.0, decision 2537), so there is no
`rust` area.

`builds` is every job that builds Rust, except "Mac install service", which always runs. It is
`false` only when each changed path is one of these, which no such job reads:

  RELEASE_NOTES.md     checked by the job "Changed areas" itself
  scripts/tests/**     the release script tests run in the job "Changed areas"

Usage:
  ci-changed-areas.py <file-with-one-path-per-line>     # prints macos=... and builds=...
  ci-changed-areas.py --self-test
"""

import sys
from pathlib import Path, PurePosixPath

# Directories whose every file is irrelevant to the macOS suite. No macOS CI job builds or tests
# native/beebeeb-drive-rune (that crate has its own Linux and Windows jobs), so `native/` is
# irrelevant to it.
IRRELEVANT_DIRS = ("docs/", "design/", "native/", ".github/ISSUE_TEMPLATE/")
IRRELEVANT_SUFFIXES = (".md",)
IRRELEVANT_NAMES = ("LICENSE", "LICENSE.md", "LICENSE.txt", "NOTICE", ".gitattributes")
# Files under an irrelevant directory that a macOS job reads: scripts/build-fileprovider-extension.sh
# takes the extension's version from the native app's manifest.
RELEVANT_FILES = ("native/beebeeb-drive-rune/Cargo.toml",)
# The only paths that leave every Rust build out.
NO_BUILD_FILES = ("RELEASE_NOTES.md",)
NO_BUILD_DIRS = ("scripts/tests/",)


def macos_relevant(path):
    path = path.strip().replace("\\", "/")
    if not path:
        return False
    if path in RELEVANT_FILES:
        return True
    if path.startswith(IRRELEVANT_DIRS):
        return False
    if PurePosixPath(path).name in IRRELEVANT_NAMES:
        return False
    if path.endswith(IRRELEVANT_SUFFIXES):
        return False
    return True


def needs_build(path):
    path = path.strip().replace("\\", "/")
    return not (path in NO_BUILD_FILES or path.startswith(NO_BUILD_DIRS))


def areas(paths):
    paths = [p for p in (line.strip() for line in paths) if p]
    if not paths:
        # No list is not "nothing changed": run everything.
        return {"macos": True, "builds": True, "paths": 0, "relevant_paths": 0}
    hits = [p for p in paths if macos_relevant(p)]
    builds = any(needs_build(p) for p in paths)
    return {"macos": bool(hits), "builds": builds, "paths": len(paths), "relevant_paths": len(hits)}


def self_test():
    # Each case is (name, paths, expected_macos, expected_builds).
    cases = [
        ("docs only", ["docs/ci/a.md", "docs/specs/x.png"], False, True),
        ("root markdown only", ["README.md", "RELEASE_NOTES.md"], False, True),
        ("design only", ["design/hifi/macos-two-surface.html"], False, True),
        ("native crate only", ["native/beebeeb-drive-rune/src/main.rs", "native/Cargo.lock"], False, True),
        ("native goldens and scripts", ["native/beebeeb-drive-rune/goldens/DW-0001.png", "native/beebeeb-drive-rune/scripts/capture.sh"], False, True),
        ("native docs", ["native/beebeeb-drive-rune/docs/frame-lanes.md"], False, True),
        ("native app manifest (the File Provider build reads its version)", ["native/beebeeb-drive-rune/Cargo.toml"], True, True),
        ("native app manifest, Windows separators", ["native\\beebeeb-drive-rune\\Cargo.toml"], True, True),
        ("markdown inside a crate", ["crates/beebeeb-engine/README.md"], False, True),
        ("docs plus one engine file", ["docs/a.md", "crates/beebeeb-engine/Cargo.toml"], True, True),
        ("removed frontend source (fails open)", ["src/main.tsx"], True, True),
        ("removed Tauri path (fails open)", ["windows/src/main.rs"], True, True),
        ("workflow", [".github/workflows/ci.yml"], True, True),
        ("toolchain", ["rust-toolchain.toml"], True, True),
        ("scripts", ["scripts/assert-cargo-test-counts.py"], True, True),
        ("file provider swift", ["BeebeebFileProvider/XPCBridge.swift"], True, True),
        ("file provider bridge", ["packaging/macos/FileProviderBridge.m"], True, True),
        ("engine crate", ["crates/beebeeb-engine/src/lib.rs"], True, True),
        ("updater crate", ["crates/beebeeb-updater/src/signature.rs"], True, True),
        ("mixed native plus crates", ["native/beebeeb-drive-rune/src/main.rs", "crates/beebeeb-engine/Cargo.toml"], True, True),
        ("unknown top-level file", ["something-new.toml"], True, True),
        ("empty list fails open", [], True, True),
        ("blank lines only fail open", ["", "  "], True, True),
        ("windows separators", ["docs\\a.md"], False, True),
        ("a directory merely named like docs", ["docs-tools/build.rs"], True, True),
        ("only the release notes", ["RELEASE_NOTES.md"], False, False),
        ("release notes and a script test", ["RELEASE_NOTES.md", "scripts/tests/updaterSignatureKey.test.ts"], True, False),
        ("release notes and one engine file", ["RELEASE_NOTES.md", "crates/beebeeb-engine/src/lib.rs"], True, True),
        ("another markdown file", ["CHANGELOG.md"], False, True),
    ]
    failed = 0
    for name, paths, expect_macos, expect_builds in cases:
        got = areas(paths)
        got_macos, got_builds = got["macos"], got["builds"]
        ok = got_macos == expect_macos and got_builds == expect_builds
        failed += not ok
        tag = "PASS" if ok else "FAIL"
        print(f"{tag} {name}: macos={str(got_macos).lower()} builds={str(got_builds).lower()}")
    print(f"Self-test: {len(cases) - failed} passed; {failed} failed")
    return 1 if failed else 0


def main():
    if len(sys.argv) == 2 and sys.argv[1] == "--self-test":
        return self_test()
    try:
        result = areas(Path(sys.argv[1]).read_text(encoding="utf-8").splitlines())
    except (IndexError, OSError, UnicodeError) as error:
        print(f"ci-changed-areas: {error}; running every area", file=sys.stderr)
        result = {"macos": True, "builds": True, "paths": 0, "relevant_paths": 0}
    print(f"changed paths: {result['paths']}; relevant: {result['relevant_paths']}", file=sys.stderr)
    print(f"macos={'true' if result['macos'] else 'false'}")
    print(f"builds={'true' if result['builds'] else 'false'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
