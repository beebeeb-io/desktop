//! Folders a backup leaves out by default (LD-127): build output, caches and VCS internals. A folder named
//! `target` with a `CACHEDIR.TAG` or a `Cargo.toml` beside it, `node_modules`, `.git`, `.build`, `DerivedData`,
//! `__pycache__`, `.venv`, `.gradle`, `Pods`, any folder holding a `CACHEDIR.TAG`, and `~/Library/Caches`.
//!
//! The pre-scan walks the source without following links and never lists a skipped folder. Its result is added to
//! the pass's `exclude`, so core's walk reports each as a skip and uploads nothing from it. Copies already
//! uploaded stay: nothing here deletes.

use std::path::{Path, PathBuf};

const SKIPPED_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    ".build",
    "DerivedData",
    "__pycache__",
    ".venv",
    ".gradle",
    "Pods",
];
const MAX_DEPTH: usize = 64;

/// The folders under `source` a backup skips by default, as absolute paths (`source` itself is never one).
/// `home` locates `~/Library/Caches`.
pub fn default_skips(source: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    scan_source(source, home, &[]).skips
}

/// What one pre-scan found (LD-130): the folders skipped by rule, and what is left to back up: its files and their
/// bytes (links and other specials are not files here).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceScan {
    pub skips: Vec<PathBuf>,
    pub files: u64,
    pub bytes: u64,
}

/// [`default_skips`] and the counts of the same walk. `also_left_out`: folders the pass excludes anyway (the sync
/// root): not entered, not counted, not a skip by rule. Nothing is followed; an unreadable folder counts what could
/// be listed.
pub fn scan_source(source: &Path, home: Option<&Path>, also_left_out: &[PathBuf]) -> SourceScan {
    let mut out = SourceScan::default();
    let Ok(source) = std::path::absolute(source) else {
        return out;
    };
    let caches = home.map(|h| h.join("Library").join("Caches"));
    scan(&source, caches.as_deref(), also_left_out, 0, &mut out);
    out
}

fn scan(dir: &Path, caches: Option<&Path>, left_out: &[PathBuf], depth: usize, out: &mut SourceScan) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_file() {
            out.files += 1;
            out.bytes += entry.metadata().map(|m| m.len()).unwrap_or(0);
            continue;
        }
        if !ft.is_dir() {
            continue; // links are never followed
        }
        let path = entry.path();
        if left_out.contains(&path) {
            continue;
        }
        if is_skipped(&path, &entry.file_name().to_string_lossy(), caches) {
            out.skips.push(path);
        } else {
            scan(&path, caches, left_out, depth + 1, out);
        }
    }
}

fn is_skipped(path: &Path, name: &str, caches: Option<&Path>) -> bool {
    if SKIPPED_NAMES.contains(&name) || caches.is_some_and(|c| c == path) {
        return true;
    }
    if path.join("CACHEDIR.TAG").is_file() {
        return true;
    }
    name == "target"
        && path
            .parent()
            .is_some_and(|p| p.join("CACHEDIR.TAG").is_file() || p.join("Cargo.toml").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn touch(root: &Path, rel: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"x").unwrap();
    }

    fn fixture() -> tempfile::TempDir {
        let t = tempfile::tempdir().unwrap();
        let r = t.path();
        touch(r, "proj/Cargo.toml");
        touch(r, "proj/src/main.rs");
        touch(r, "proj/target/debug/big.bin");
        touch(r, "proj/target/debug/other.bin");
        touch(r, "web/package.json");
        touch(r, "web/node_modules/a/index.js");
        touch(r, "web/node_modules/b/index.js");
        touch(r, "web/src/app.ts");
        touch(r, "web/.git/HEAD");
        touch(r, "notes/target/keep.txt"); // a `target` with no marker beside it is a normal folder
        touch(r, "notes/a.txt");
        touch(r, "cache/CACHEDIR.TAG");
        touch(r, "cache/blob");
        touch(r, "py/__pycache__/m.pyc");
        touch(r, "py/m.py");
        touch(r, "home/Library/Caches/x/y");
        touch(r, "home/Library/Preferences/z");
        t
    }

    fn files(dir: &Path, skips: &[PathBuf]) -> usize {
        let walk = beebeeb_backup::walk_source(dir, skips).unwrap();
        walk.entries.len()
    }

    #[test]
    fn scan_counts_files_bytes_and_skipped_folders_on_the_fixture() {
        let t = fixture();
        let root = t.path();
        let home = root.join("home");
        let scan = scan_source(root, Some(&home), &[]);
        // kept: proj/Cargo.toml, proj/src/main.rs, web/package.json, web/src/app.ts, notes/target/keep.txt,
        // notes/a.txt, py/m.py, home/Library/Preferences/z (one byte each)
        assert_eq!((scan.files, scan.bytes), (8, 8));
        assert_eq!(scan.skips.len(), 6);
        assert_eq!(scan.skips, default_skips(root, Some(&home)));
        // a folder the pass excludes anyway is neither counted nor a skip
        let left = scan_source(root, Some(&home), &[root.join("notes")]);
        assert_eq!((left.files, left.skips.len()), (6, 6));
    }

    #[test]
    fn default_skips_drop_build_output_caches_and_vcs() {
        let t = fixture();
        let root = t.path();
        let home = root.join("home");
        let skips = default_skips(root, Some(&home));
        let rel: std::collections::BTreeSet<String> = skips
            .iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        let want: std::collections::BTreeSet<String> = [
            "proj/target",
            "web/node_modules",
            "web/.git",
            "cache",
            "py/__pycache__",
            "home/Library/Caches",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(rel, want);
        let before = files(root, &[]);
        let after = files(root, &skips);
        eprintln!("fixture files before: {before}, after: {after}");
        assert!(after < before);
        // the skipped folders are counted by core's walk as skips, not listed
        let walk = beebeeb_backup::walk_source(root, &skips).unwrap();
        assert_eq!(walk.skipped.len(), want.len());
        assert!(walk
            .entries
            .iter()
            .all(|e| !e.key.contains("node_modules") && !e.key.contains("proj/target")));
        assert!(walk.entries.iter().any(|e| e.key == "notes/target/keep.txt"));
    }
}
