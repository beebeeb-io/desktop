//! Folders a backup leaves out by default (LD-127): build output, caches and VCS internals. A folder named
//! `target` with a `CACHEDIR.TAG` or a `Cargo.toml` beside it, `node_modules`, `.git`, `.build`, `DerivedData`,
//! `__pycache__`, `.venv`, `.gradle`, `Pods`, any folder holding a `CACHEDIR.TAG`, and `~/Library/Caches`.
//!
//! The pre-scan walks the source without following links and never lists a skipped folder. Its result is added to
//! the pass's `exclude`, so core's walk reports each as a skip and uploads nothing from it. Copies already
//! uploaded stay: nothing here deletes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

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

/// What kind of thing a rule leaves out, for the card ("skips 3 folders: build output, caches, .git").
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SkipKind {
    BuildOutput,
    Cache,
    Vcs,
}

impl SkipKind {
    /// The words the card uses.
    pub fn label(self) -> &'static str {
        match self {
            SkipKind::BuildOutput => "build output",
            SkipKind::Cache => "caches",
            SkipKind::Vcs => ".git",
        }
    }
}

/// One folder a rule left out: where, and which rule (LD-141: shown in Settings > Backups).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedFolder {
    pub path: PathBuf,
    pub kind: SkipKind,
    /// The rule in words: "node_modules", "target beside Cargo.toml", "holds CACHEDIR.TAG", "~/Library/Caches".
    pub rule: String,
}

static ALLOWED: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// "Back this up anyway": the folder is no longer skipped (the next pass uploads it). Held for this run.
pub fn allow_folder(path: &Path) {
    if let Ok(mut all) = ALLOWED.lock() {
        all.insert(path.to_path_buf());
    }
}

/// Backup sources seen by `sync_overrides` this run: a click only knows the folder's path, and this says which source
/// it sits under (the key the override is stored by).
static SOURCES: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

/// LD-144: "Back this up anyway", saved at the click: held in memory and written to `db` at once, so quitting before
/// the next pass keeps it. A path under no known source is held for this run only (the next `sync_overrides` stores it).
pub fn allow_and_store(db: &crate::state_db::StateDb, path: &Path) {
    allow_folder(path);
    let sources: Vec<PathBuf> = SOURCES.lock().map(|s| s.iter().cloned().collect()).unwrap_or_default();
    for source in sources {
        if let Ok(rel) = path.strip_prefix(&source)
            && let Err(error) = db.put_backup_skip_override(&source.to_string_lossy(), &rel.to_string_lossy())
        {
            tracing::warn!(%error, "backup: skip override not stored");
        }
    }
}

/// The folders the person chose to back up anyway.
pub fn allowed_folders() -> Vec<PathBuf> {
    ALLOWED.lock().map(|a| a.iter().cloned().collect()).unwrap_or_default()
}

/// One line for the card: "skips 3 folders: build output, caches, .git" (kinds in a fixed order, each once).
pub fn kinds_of(skipped: &[SkippedFolder]) -> Vec<SkipKind> {
    skipped
        .iter()
        .map(|s| s.kind)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Whose overrides `ALLOWED` holds (`None`: not loaded yet this run).
static LOADED_OWNER: Mutex<Option<String>> = Mutex::new(None);

/// LD-142: make the overrides in memory and in `db` the same, for the backup source `source`. The first call for an
/// account loads what it stored; an account switch drops the previous account's overrides first. Overrides made
/// since (`allow_folder`) under `source` are stored. Call before a pass reads `allowed_folders`.
pub fn sync_overrides(db: &crate::state_db::StateDb, source: &Path) {
    if let Ok(mut s) = SOURCES.lock() {
        s.insert(source.to_path_buf());
    }
    let Ok(Some(owner)) = db.backup_owner_key() else { return };
    let Ok(mut loaded) = LOADED_OWNER.lock() else { return };
    if loaded.as_deref() != Some(owner.as_str()) {
        if loaded.is_some()
            && let Ok(mut all) = ALLOWED.lock()
        {
            all.clear(); // another account's choices are not this one's
        }
        *loaded = Some(owner);
        match db.backup_skip_overrides() {
            Ok(rows) => rows
                .into_iter()
                .for_each(|(s, rel)| allow_folder(&Path::new(&s).join(rel))),
            Err(error) => tracing::warn!(%error, "backup: skip overrides not loaded"),
        }
    }
    let src = source.to_string_lossy();
    for path in allowed_folders() {
        if let Ok(rel) = path.strip_prefix(source)
            && let Err(error) = db.put_backup_skip_override(&src, &rel.to_string_lossy())
        {
            tracing::warn!(%error, "backup: skip override not stored");
        }
    }
}

/// Forget the overrides held in memory and the loaded account (tests; the next `sync_overrides` loads again).
#[cfg(test)]
fn reset_overrides_for_test() {
    ALLOWED.lock().unwrap().clear();
    *LOADED_OWNER.lock().unwrap() = None;
}

/// Tests that touch the process-wide overrides take this, so they do not see each other's.
#[cfg(test)]
static OVERRIDES_TEST: Mutex<()> = Mutex::new(());

/// The skip set for one pass: a scan made within [`REUSE`] (same overrides) is reused, one of a folder where nothing
/// changed since within [`REUSE_QUIET`]; else the source is walked once and kept. A scan of another place under the same
/// key is never reused. `has_copy`: [`scan_source_with`]. The bool says the walk was made now (the caller records the
/// card's numbers). With one walk here and core's own, a pass walks the tree twice when the window has lapsed and once
/// when it holds.
pub fn scan_for_pass(
    key: &str,
    source: &Path,
    home: Option<&Path>,
    left_out: &[PathBuf],
    has_copy: &dyn Fn(&Path) -> bool,
) -> (Option<(SourceScan, Vec<SkippedFolder>)>, bool) {
    if let Some(known) = recent_scan(key).filter(|(scan, _)| scan.is_of(source)) {
        return (Some(known), false);
    }
    let began = Instant::now();
    let scan = scan_source_with(source, home, left_out, has_copy);
    // Nothing was looked at: what is known of the folder stays as it is.
    if scan.not_here {
        return (Some((scan, Vec::new())), false);
    }
    let skipped = scan.skipped.clone();
    let kept = skips_for_pass(key, Some((scan, skipped)));
    if let Ok(mut last) = LAST.lock()
        && let Some(cached) = last.get_mut(key)
    {
        cached.began = Some(began);
        cached.known.extend(left_out.iter().cloned());
    }
    (kept, true)
}

/// Walks made, keyed by source folder, so a test counts only its own source (tests run in parallel).
static WALKS: Mutex<BTreeMap<PathBuf, u64>> = Mutex::new(BTreeMap::new());

/// How many walks the pre-scan has made of `source` (a test counts them: one per pass at most).
pub fn walks_made(source: &Path) -> u64 {
    let source = std::path::absolute(source).unwrap_or_else(|_| source.to_path_buf());
    WALKS.lock().map(|w| w.get(&source).copied().unwrap_or(0)).unwrap_or(0)
}

struct Cached {
    /// When it was made; `None`: it is not reused (`forget_scan`).
    at: Option<Instant>,
    /// When its walk began: a change after that may not be in it.
    began: Option<Instant>,
    scan: SourceScan,
    skipped: Vec<SkippedFolder>,
    allowed: Vec<PathBuf>,
    /// The folders its walk decided about: left out by a rule or for the pass, or backed up anyway (`note_paths`).
    known: HashSet<PathBuf>,
}

static LAST: Mutex<BTreeMap<String, Cached>> = Mutex::new(BTreeMap::new());
/// A scan younger than this is reused by the next pass: a pass then walks the source once (core's walk), not twice.
const REUSE: Duration = Duration::from_secs(300);
/// The same while the scheduler watches every backed-up folder and nothing in them changed since: a check of a folder
/// of 300,000 files where nothing happens walks it once.
const REUSE_QUIET: Duration = Duration::from_secs(60 * 60);

/// When something in the backed-up folders last changed, or when all of them began to be watched. `None`: not all of
/// them are watched.
static QUIET_SINCE: Mutex<Option<Instant>> = Mutex::new(None);

/// Every backed-up folder is watched from now on, or (`false`) not all of them are.
pub fn set_watched(all: bool) {
    if let Ok(mut since) = QUIET_SINCE.lock() {
        *since = all.then(Instant::now);
    }
}

/// The watcher reported a change in a backed-up folder, or lost sight of one.
pub fn note_change() {
    if let Ok(mut since) = QUIET_SINCE.lock()
        && since.is_some()
    {
        *since = Some(Instant::now());
    }
}

/// The watcher named `paths`. When one is in a build or cache folder the kept scan does not know (a `node_modules` of a
/// moment ago), the next pass walks before it plans: it sends nothing from that folder and makes no folder for it in the
/// backup. Asked for every event, so by name first, and the disk only for a folder no scan knows, with no lock held.
pub fn note_paths(paths: &[PathBuf]) {
    let named = |name: &OsStr| name == "target" || SKIPPED_NAMES.iter().any(|skipped| name == *skipped);
    let unknown = |kept: &Cached, path: &Path| -> Option<PathBuf> {
        let inside = path.strip_prefix(&kept.scan.source).ok()?;
        if !inside.iter().any(named) {
            return None;
        }
        let dirs = || path.ancestors().take(inside.iter().count());
        if dirs().any(|dir| kept.known.contains(dir)) {
            return None;
        }
        // The outermost one: what is inside a folder that is left out is not looked at.
        dirs().filter(|dir| dir.file_name().is_some_and(named)).last().map(Path::to_path_buf)
    };
    let found: Vec<(String, PathBuf)> = match LAST.lock() {
        Ok(last) => last
            .iter()
            .filter(|(_, kept)| kept.at.is_some())
            .filter_map(|(key, kept)| Some((key.clone(), paths.iter().find_map(|path| unknown(kept, path))?)))
            .collect(),
        Err(_) => return,
    };
    for (key, dir) in found {
        let name = dir.file_name().unwrap_or_default().to_string_lossy();
        if dir.is_dir()
            && skip_rule(&dir, &name, None).is_some()
            && let Ok(mut last) = LAST.lock()
            && let Some(kept) = last.get_mut(&key)
        {
            kept.at = None;
        }
    }
}

/// The skip set of a pass for the category `key`. `scan` is what the pre-scan returned now (`None`: it failed, e.g.
/// its blocking task did not join). A failed scan keeps the last known set and never falls back to empty: with none
/// known, `None` comes back and the pass must not run (it would upload `node_modules`).
pub fn skips_for_pass(
    key: &str,
    scan: Option<(SourceScan, Vec<SkippedFolder>)>,
) -> Option<(SourceScan, Vec<SkippedFolder>)> {
    let mut last = LAST.lock().ok()?;
    match scan {
        Some((scan, skipped)) => {
            let allowed = allowed_folders();
            let known = scan.skips.iter().chain(&allowed).cloned().collect();
            last.insert(
                key.to_string(),
                Cached {
                    at: Some(Instant::now()),
                    began: None,
                    scan: scan.clone(),
                    skipped: skipped.clone(),
                    allowed,
                    known,
                },
            );
            Some((scan, skipped))
        }
        None => last.get(key).map(|c| (c.scan.clone(), c.skipped.clone())),
    }
}

/// A scan of this category made within [`REUSE`] with the same overrides, if any: the pass reuses it and does not walk.
/// Within [`REUSE_QUIET`] when nothing changed since it began, unless it names something that is not backed up (a folder
/// that could not be read, what is not on this device): that can change without a word from the watcher.
pub fn recent_scan(key: &str) -> Option<(SourceScan, Vec<SkippedFolder>)> {
    let quiet_since = QUIET_SINCE.lock().ok().and_then(|since| *since);
    let last = LAST.lock().ok()?;
    let c = last.get(key)?;
    let all_there = c.scan.unread.is_empty() && c.scan.online_files == 0 && c.scan.online_folders == 0;
    let quiet = all_there && c.began.zip(quiet_since).is_some_and(|(began, since)| since < began);
    let reuse = if quiet { REUSE_QUIET } else { REUSE };
    (c.at.is_some_and(|at| at.elapsed() < reuse) && c.allowed == allowed_folders()).then(|| (c.scan.clone(), c.skipped.clone()))
}

/// The next pass walks `key`'s folder again, whatever is kept ("Try again": what could not be read may be readable now).
/// A scan is kept as `<account>/<key>`: every account's goes.
pub fn forget_scan(key: &str) {
    if let Ok(mut last) = LAST.lock() {
        // Never dropped: a scan that fails falls back to the last known skips.
        last.iter_mut().filter(|(kept_as, _)| kept_as.ends_with(key)).for_each(|(_, kept)| kept.at = None);
    }
}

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
    /// The same folders with the rule that left each out.
    pub skipped: Vec<SkippedFolder>,
    pub files: u64,
    pub bytes: u64,
    /// Folders the backup cannot go into, with why ([`UNREAD_FOLDER`], [`TOO_DEEP`]): nothing in them is backed up.
    pub unread: Vec<(PathBuf, &'static str)>,
    /// What is not on this device (online-only) and has no copy in the backup: files, and folders, each with all that is
    /// in it.
    pub online_files: u64,
    pub online_folders: u64,
    /// The folder itself is not on this device: it was not listed (that could fetch it).
    pub not_here: bool,
    /// The folder scanned, absolute.
    source: PathBuf,
}

impl SourceScan {
    /// Whether this is a scan of `source`.
    pub fn is_of(&self, source: &Path) -> bool {
        std::path::absolute(source).is_ok_and(|source| source == self.source)
    }
}

/// The folder cannot be listed (no permission).
pub const UNREAD_FOLDER: &str = "unread_folder";
/// The folder is deeper than a backup goes.
pub const TOO_DEEP: &str = "too_deep";

/// [`default_skips`] and the counts of the same walk. `also_left_out`: folders the pass excludes anyway (the sync
/// root): not entered, not counted, not a skip by rule. Nothing is followed; a folder that cannot be listed is named in
/// `unread`. A folder or file whose bytes are not on this device (OneDrive's online-only ones) is neither entered nor
/// counted, as in core's walk: listing such a folder would fetch it.
pub fn scan_source(source: &Path, home: Option<&Path>, also_left_out: &[PathBuf]) -> SourceScan {
    scan_source_with(source, home, also_left_out, &|_| false)
}

/// The attributes of `path` from its parent's listing, as core's walk reads a backed-up folder's own: nothing is opened.
fn is_not_here(path: &Path) -> bool {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    let name = beebeeb_core::backup::fold_name(&name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(parent) else {
        return false;
    };
    entries
        .flatten()
        .find(|entry| beebeeb_core::backup::fold_name(&entry.file_name().to_string_lossy()) == name)
        .and_then(|entry| entry.metadata().ok())
        .is_some_and(|meta| beebeeb_backup::attrs_of(&meta).not_local)
}

/// [`scan_source`]. `has_copy`: whether something not on this device (its path inside `source`) is in the backup
/// already; it is then not counted as missing.
fn scan_source_with(
    source: &Path,
    home: Option<&Path>,
    also_left_out: &[PathBuf],
    has_copy: &dyn Fn(&Path) -> bool,
) -> SourceScan {
    if let (Ok(abs), Ok(mut w)) = (std::path::absolute(source), WALKS.lock()) {
        *w.entry(abs).or_insert(0) += 1;
    }
    let allowed = allowed_folders();
    let mut out = SourceScan::default();
    let Ok(source) = std::path::absolute(source) else {
        return out;
    };
    out.source = source.clone();
    if is_not_here(&source) {
        out.not_here = true;
        return out;
    }
    let caches = home.map(|h| h.join("Library").join("Caches"));
    let rules = Rules {
        caches: caches.as_deref(),
        left_out: also_left_out,
        allowed: &allowed,
        has_copy,
    };
    scan(&source, &rules, 0, &mut out);
    out
}

/// What one scan goes by.
struct Rules<'a> {
    caches: Option<&'a Path>,
    left_out: &'a [PathBuf],
    allowed: &'a [PathBuf],
    has_copy: &'a dyn Fn(&Path) -> bool,
}

fn scan(dir: &Path, rules: &Rules<'_>, depth: usize, out: &mut SourceScan) {
    let Ok(mut entries) = std::fs::read_dir(dir) else {
        out.unread.push((dir.to_path_buf(), UNREAD_FOLDER));
        return;
    };
    // Core's walk lists nothing below this depth.
    if depth >= MAX_DEPTH {
        if entries.next().is_some() {
            out.unread.push((dir.to_path_buf(), TOO_DEEP));
        }
        return;
    }
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        // The listing's own attributes on Windows: nothing is opened.
        let meta = entry.metadata().ok();
        let attrs = meta.as_ref().map(beebeeb_backup::attrs_of).unwrap_or_default();
        let name = entry.file_name();
        let skipped_by_core = beebeeb_core::backup::skip_reason(&name.to_string_lossy(), &attrs);
        let not_here = skipped_by_core == Some(beebeeb_core::backup::SkipReason::NotLocal);
        if attrs.not_local || not_here {
            let path = entry.path();
            // A folder a rule leaves out by its name is not missing. Its content is never asked: that could fetch it.
            let by_rule = attrs.is_dir
                && SKIPPED_NAMES.contains(&name.to_string_lossy().as_ref())
                && !rules.allowed.contains(&path);
            if not_here
                && !by_rule
                && !rules.left_out.contains(&path)
                && !path.strip_prefix(&out.source).is_ok_and(|inside| (rules.has_copy)(inside))
            {
                match attrs.is_dir {
                    true => out.online_folders += 1,
                    false => out.online_files += 1,
                }
            }
            continue;
        }
        if ft.is_file() {
            out.files += 1;
            out.bytes += meta.map(|m| m.len()).unwrap_or(0);
            continue;
        }
        if !ft.is_dir() {
            continue; // links are never followed
        }
        if skipped_by_core.is_some() {
            continue; // the system's own ($RECYCLE.BIN, ...): never in a backup
        }
        let path = entry.path();
        if rules.left_out.contains(&path) {
            continue;
        }
        match skip_rule(&path, &name.to_string_lossy(), rules.caches) {
            Some((kind, rule)) if !rules.allowed.contains(&path) => {
                out.skips.push(path.clone());
                out.skipped.push(SkippedFolder { path, kind, rule });
            }
            _ => scan(&path, rules, depth + 1, out),
        }
    }
}

/// Whether a rule leaves out one of the folders `file` is in, inside its backed-up folder (`key`: its path there), and
/// the person did not choose to back it up anyway. `seen`: the folders asked about before, so each is read once a pass.
pub fn in_skipped_folder(file: &Path, key: &str, seen: &mut HashMap<PathBuf, bool>) -> bool {
    let depth = key.split('/').count().saturating_sub(1);
    let Some(root) = file.ancestors().nth(depth + 1) else {
        return false;
    };
    file.ancestors().skip(1).take(depth).any(|dir| {
        if let Some(known) = seen.get(dir) {
            return *known;
        }
        let caches = std::env::var_os("HOME").map(|home| Path::new(&home).join("Library").join("Caches"));
        let left_out = dir.file_name().is_some_and(|name| skip_rule(dir, &name.to_string_lossy(), caches.as_deref()).is_some())
            && !dir
                .strip_prefix(root)
                .is_ok_and(|inside| allowed_folders().iter().any(|allowed| allowed.ends_with(inside)));
        seen.insert(dir.to_path_buf(), left_out);
        left_out
    })
}

fn skip_rule(path: &Path, name: &str, caches: Option<&Path>) -> Option<(SkipKind, String)> {
    let by_name = |k| Some((k, name.to_string()));
    match name {
        ".git" => return by_name(SkipKind::Vcs),
        "__pycache__" => return by_name(SkipKind::Cache),
        _ if SKIPPED_NAMES.contains(&name) => return by_name(SkipKind::BuildOutput),
        _ => {}
    }
    if caches.is_some_and(|c| c == path) {
        return Some((SkipKind::Cache, "~/Library/Caches".into()));
    }
    if path.join("CACHEDIR.TAG").is_file() {
        return Some((SkipKind::Cache, "holds CACHEDIR.TAG".into()));
    }
    let cargo = name == "target"
        && path
            .parent()
            .is_some_and(|p| p.join("CACHEDIR.TAG").is_file() || p.join("Cargo.toml").is_file());
    cargo.then(|| (SkipKind::BuildOutput, "target beside Cargo.toml".into()))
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
        assert!(
            walk.entries
                .iter()
                .all(|e| !e.key.contains("node_modules") && !e.key.contains("proj/target"))
        );
        assert!(walk.entries.iter().any(|e| e.key == "notes/target/keep.txt"));
    }

    #[test]
    fn every_skip_names_its_rule_and_the_card_kinds_are_in_order() {
        let t = fixture();
        let home = t.path().join("home");
        let scan = scan_source(t.path(), Some(&home), &[]);
        let rule = |rel: &str| {
            scan.skipped
                .iter()
                .find(|s| s.path == t.path().join(rel))
                .map(|s| (s.kind, s.rule.clone()))
                .unwrap()
        };
        assert_eq!(
            rule("proj/target"),
            (SkipKind::BuildOutput, "target beside Cargo.toml".into())
        );
        assert_eq!(rule("web/.git"), (SkipKind::Vcs, ".git".into()));
        assert_eq!(rule("cache").0, SkipKind::Cache);
        let words: Vec<_> = kinds_of(&scan.skipped).iter().map(|k| k.label()).collect();
        assert_eq!(words, ["build output", "caches", ".git"]);
    }

    #[test]
    fn a_failed_scan_keeps_the_last_known_skips_and_never_goes_empty() {
        let t = fixture();
        let scan = scan_source(t.path(), Some(&t.path().join("home")), &[]);
        let known = (scan.clone(), scan.skipped.clone());
        assert!(
            skips_for_pass("custom:fail-test", None).is_none(),
            "none known: the pass must not run"
        );
        assert_eq!(
            skips_for_pass("custom:fail-test", Some(known.clone())),
            Some(known.clone())
        );
        let kept = skips_for_pass("custom:fail-test", None).unwrap();
        assert_eq!(kept.1.len(), 6);
        assert!(!kept.0.skips.is_empty());
    }

    #[test]
    fn a_recent_scan_is_reused_so_a_pass_walks_once() {
        let t = fixture();
        let scan = scan_source(t.path(), None, &[]);
        assert!(recent_scan("custom:reuse-test").is_none());
        skips_for_pass("custom:reuse-test", Some((scan.clone(), scan.skipped.clone())));
        let before = walks_made(t.path());
        for _ in 0..3 {
            assert!(recent_scan("custom:reuse-test").is_some());
        }
        assert_eq!(walks_made(t.path()), before, "reuse makes no walk");
    }

    #[test]
    fn one_pass_is_one_stats_walk_while_the_reuse_window_holds() {
        let t = fixture();
        let (key, home) = ("custom:walk-count", t.path().join("home"));
        let before = walks_made(t.path());
        let (first, fresh) = scan_for_pass(key, t.path(), Some(&home), &[], &|_| false);
        assert!(first.is_some() && fresh);
        assert_eq!(walks_made(t.path()), before + 1, "the pass's own stats walk");
        let (second, fresh) = scan_for_pass(key, t.path(), Some(&home), &[], &|_| false);
        assert_eq!(second, first);
        assert!(!fresh);
        assert_eq!(
            walks_made(t.path()),
            before + 1,
            "the next pass inside the window walks nothing more here"
        );
    }

    #[test]
    fn an_override_survives_the_engine_reopening() {
        use crate::account_binding::Identity;
        let t = fixture();
        let root = t.path().join("src");
        touch(&root, "web/package.json");
        touch(&root, "web/node_modules/a/index.js");
        let dbfile = t.path().join("state.db");
        let _g = OVERRIDES_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let ident = Identity::new(Some("u-142"), Some("a@beebeeb.io"));
        let skipped = |db: &crate::state_db::StateDb| {
            sync_overrides(db, &root);
            scan_source(&root, None, &[])
                .skips
                .contains(&root.join("web/node_modules"))
        };
        reset_overrides_for_test();
        {
            let db = crate::state_db::StateDb::open(&dbfile).unwrap();
            db.set_owner(&ident).unwrap();
            assert!(skipped(&db), "skipped by default");
            allow_folder(&root.join("web/node_modules"));
            assert!(!skipped(&db), "backed up anyway");
        }
        reset_overrides_for_test(); // a new run: nothing in memory
        let db = crate::state_db::StateDb::open(&dbfile).unwrap();
        assert!(!skipped(&db), "still backed up after reopening");
        // another account does not inherit it
        let other = Identity::new(Some("u-other"), None);
        db.set_owner(&other).unwrap();
        assert!(skipped(&db), "the other account's pass skips it again");
        reset_overrides_for_test();
    }

    #[test]
    fn an_override_clicked_is_stored_before_any_pass() {
        use crate::account_binding::Identity;
        let t = fixture();
        let root = t.path().join("src");
        touch(&root, "web/package.json");
        touch(&root, "web/node_modules/a/index.js");
        let dbfile = t.path().join("state.db");
        let _g = OVERRIDES_TEST.lock().unwrap_or_else(|e| e.into_inner());
        reset_overrides_for_test();
        let ident = Identity::new(Some("u-144"), Some("a@beebeeb.io"));
        {
            let db = crate::state_db::StateDb::open(&dbfile).unwrap();
            db.set_owner(&ident).unwrap();
            sync_overrides(&db, &root); // a pass has run: the source is known
            allow_and_store(&db, &root.join("web/node_modules")); // the click; no pass follows, the app quits
        }
        reset_overrides_for_test(); // a new run
        let db = crate::state_db::StateDb::open(&dbfile).unwrap();
        assert_eq!(
            db.backup_skip_overrides().unwrap(),
            vec![(root.to_string_lossy().into_owned(), "web/node_modules".to_string())],
            "stored by the click, with no pass between"
        );
        reset_overrides_for_test();
    }

    #[test]
    fn back_this_up_anyway_un_skips_exactly_one_folder() {
        let _g = OVERRIDES_TEST.lock().unwrap_or_else(|e| e.into_inner());
        let t = fixture();
        let root = t.path();
        let home = root.join("home");
        let before = scan_source(root, Some(&home), &[]);
        allow_folder(&root.join("web/node_modules"));
        let after = scan_source(root, Some(&home), &[]);
        assert_eq!(after.skipped.len(), before.skipped.len() - 1);
        assert!(!after.skips.contains(&root.join("web/node_modules")));
        assert!(after.skips.contains(&root.join("web/.git")));
        assert_eq!(after.files, before.files + 2, "its two files are counted now");
    }
}
