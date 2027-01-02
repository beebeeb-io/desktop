//! The deletion safety gate every purge asks (`is_disposable_cache_path`) and its roots: a path is disposable only
//! under one of the app's throw-away roots, never the lifecycle log, and the person's real settings file is under no
//! root. Ported from the old shell's `tests.rs`.

use super::*;
use crate::identity::REAL;
use std::path::{Path, PathBuf};

/// Port of `disposable_cache_path_check_accepts_temp_files_only`. A cache file in the temp dir is disposable for the
/// real app (its cache paths have always been recorded anywhere under it). Inside that same root the gate still
/// refuses the lifecycle log, a path that reaches the log through a link, and a path whose folder does not exist.
/// A unique file name: the temp dir is shared with every other test and process. The test build's narrower root is
/// pinned by `tests/test_identity.rs` (`the_purge_deletes_only_inside_the_identitys_folders`).
/// Mutants: drop the log check on the canonical path (the link case goes red, on unix); drop the first log check
/// (the plain log case goes red).
#[test]
fn disposable_cache_path_check_accepts_temp_files_only() {
    let temp = std::env::temp_dir();
    let cache_file = tempfile::Builder::new().prefix("bb_").tempfile_in(&temp).unwrap();
    assert!(
        is_disposable_cache_path(&REAL, cache_file.path()),
        "a cache file in the temp dir"
    );

    let dir = tempfile::tempdir_in(&temp).unwrap();
    let sibling = dir.path().join("bb_cached");
    std::fs::write(&sibling, b"cache").unwrap();
    assert!(
        is_disposable_cache_path(&REAL, &sibling),
        "control: a file in the same folder"
    );

    let logs = dir.path().join("Logs").join(REAL.logs_dir_name());
    std::fs::create_dir_all(&logs).unwrap();
    let log = logs.join("lifecycle.log");
    std::fs::write(&log, b"log").unwrap();
    assert!(
        !is_disposable_cache_path(&REAL, &log),
        "the lifecycle log, even under the temp dir"
    );

    #[cfg(unix)]
    {
        let link = dir.path().join("to-logs");
        std::os::unix::fs::symlink(&logs, &link).unwrap();
        assert!(
            !is_disposable_cache_path(&REAL, &link.join("lifecycle.log")),
            "the lifecycle log through a link"
        );
    }

    assert!(
        !is_disposable_cache_path(&REAL, &dir.path().join("missing").join("bb_cached")),
        "a path whose folder does not exist"
    );
}

/// A lifecycle log that is itself a link to a file inside a disposable root is still the lifecycle log: the plain path
/// names `Logs/<dir>/lifecycle.log`, but its canonical path lands in the root with no `Logs` part, so only the first
/// (plain-path) log check refuses it. Mutant: drop that first check (this goes red, on unix).
#[cfg(unix)]
#[test]
fn a_lifecycle_log_linked_into_a_disposable_root_is_never_disposable() {
    let temp = std::env::temp_dir();
    let root_dir = tempfile::tempdir_in(&temp).unwrap();
    let target = root_dir.path().join("bb_cached_log");
    std::fs::write(&target, b"log").unwrap();
    assert!(
        is_disposable_cache_path(&REAL, &target),
        "control: the link target is disposable on its own"
    );

    // The link lives outside the temp root, so the plain path is the only place the log folder shows.
    let home = tempfile::tempdir().unwrap();
    let logs = home.path().join("Logs").join(REAL.logs_dir_name());
    std::fs::create_dir_all(&logs).unwrap();
    let link = logs.join("lifecycle.log");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(
        !is_lifecycle_log_path(&REAL, &target.canonicalize().unwrap()),
        "control: the canonical path has no log folder in it"
    );
    assert!(
        !is_disposable_cache_path(&REAL, &link),
        "the lifecycle log linked into a disposable root"
    );
}

/// The disposable roots that would hold `config`, ignoring any root that is an ancestor of (or equal to) `home`: such
/// a root contains the whole home directory, so every home-relative path is "under" it by construction and it says
/// nothing about the config. That never happens for a real user, but it does for a test run whose `HOME` is a scratch
/// directory under the OS temp dir. Plain `Path::starts_with`, no filesystem access.
fn disposable_roots_holding(config: &Path, home: &Path, roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|root| !home.starts_with(root) && config.starts_with(root))
        .cloned()
        .collect()
}

/// Port of `a_disposable_root_above_home_is_ignored_but_one_inside_home_is_not`: the helper of the test below.
#[test]
fn a_disposable_root_above_home_is_ignored_but_one_inside_home_is_not() {
    let config = Path::new("/t/h/Library/Application Support/beebeeb/desktop.toml");
    let home = Path::new("/t/h");
    // HOME is a scratch dir under the temp dir: the temp dir itself says nothing.
    assert!(disposable_roots_holding(config, home, &[PathBuf::from("/t")]).is_empty());
    // ... and neither does a root that IS the home dir.
    assert!(disposable_roots_holding(config, home, &[PathBuf::from("/t/h")]).is_empty());
    // A root inside the home that holds the config is the real finding.
    let config_dir = PathBuf::from("/t/h/Library/Application Support");
    assert_eq!(
        disposable_roots_holding(config, home, std::slice::from_ref(&config_dir)),
        vec![config_dir]
    );
    // A root elsewhere that holds the config (a config dir outside HOME, for example by `XDG_CONFIG_HOME`) is still a
    // finding.
    let config = Path::new("/c/beebeeb/desktop.toml");
    assert_eq!(
        disposable_roots_holding(config, home, &[PathBuf::from("/c")]),
        vec![PathBuf::from("/c")]
    );
    // A root that does not hold the config is not.
    assert!(disposable_roots_holding(config, home, &[PathBuf::from("/other")]).is_empty());
}

/// Port of `the_real_config_path_is_never_under_a_disposable_cache_root` (the consumer of the helper above; the row
/// named only the helper's test). A sign-out purge deletes anything under a disposable root, so the person's REAL
/// `desktop.toml` must never sit under one. Built by hand, as `DesktopConfig::path_for` builds it in a release build,
/// because a test build resolves the config into a sandbox; compared with plain `Path::starts_with`, because
/// `is_disposable_cache_path` answers `false` whenever the parent folder is missing, which would pass this vacuously.
/// Mutant: add the config dir to `disposable_cache_roots_in`'s roots; this goes red.
#[test]
fn the_real_config_path_is_never_under_a_disposable_cache_root() {
    let real_config = dirs::config_dir()
        .expect("a user config dir exists on a dev machine or CI runner")
        .join(REAL.config_dir_name())
        .join("desktop.toml");
    let home = dirs::home_dir().expect("a home dir exists on a dev machine or CI runner");
    let roots = disposable_cache_roots(&REAL);
    assert!(!roots.is_empty(), "the roots under test must exist");
    let holding = disposable_roots_holding(&real_config, &home, &roots);
    assert!(
        holding.is_empty(),
        "the real config {real_config:?} is under the disposable root(s) {holding:?}: a sign-out purge would delete it"
    );
}

#[test]
fn a_corrupt_state_db_is_moved_aside_and_the_next_open_is_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    std::fs::write(&db, vec![0xABu8; 8192]).unwrap();
    let StateDbCheck::MovedAside(aside) = move_corrupt_state_db_aside(dir.path()).unwrap() else {
        panic!("a corrupt state.db is moved aside");
    };
    assert!(!db.exists() && aside.exists());
    assert_eq!(move_corrupt_state_db_aside(dir.path()).unwrap(), StateDbCheck::Sound);
    assert!(crate::state_db::StateDb::open(&db).is_ok(), "a fresh database opens");
}

#[test]
fn a_sound_or_missing_state_db_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(move_corrupt_state_db_aside(dir.path()).unwrap(), StateDbCheck::Sound);
    crate::state_db::StateDb::open(dir.path().join("state.db")).unwrap();
    assert_eq!(move_corrupt_state_db_aside(dir.path()).unwrap(), StateDbCheck::Sound);
    assert!(dir.path().join("state.db").exists());
}

#[test]
fn a_state_db_that_is_a_directory_fails_closed() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("state.db")).unwrap();
    assert!(move_corrupt_state_db_aside(dir.path()).is_err());
    assert!(dir.path().join("state.db").is_dir());
}

/// Damages the pages that hold the rows of `files`, and no index: the count at a start does not meet them.
pub(super) fn damage_the_pages_of_rows(db_path: &Path) {
    {
        let db = crate::state_db::StateDb::open(db_path).unwrap();
        for n in 0..400 {
            db.upsert_file(&crate::state_db::FileEntry {
                file_id: format!("file-{n}"),
                path: format!("docs/{n}.txt"),
                status: crate::state_db::FileStatus::CloudOnly,
                size_bytes: 1,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 0,
                parent_id: None,
                item_kind: crate::state_db::ItemKind::File,
            })
            .unwrap();
        }
        let conn = db.hold_lock_for_test();
        // No index has this column, so the marker is in the pages of the rows alone.
        conn.execute("UPDATE files SET content_type = 'marker-' || rowid", [])
            .unwrap();
        let busy: i64 = conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .unwrap();
        assert_eq!(busy, 0, "the whole log is in the database");
    }
    let mut bytes = std::fs::read(db_path).unwrap();
    let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
    let mut damaged = 0;
    for page in bytes.chunks_mut(page_size).skip(1) {
        if page.windows(7).any(|part| part == b"marker-") {
            page[..100].fill(0xFF);
            damaged += 1;
        }
    }
    assert!(damaged > 0, "the rows are in pages of their own");
    std::fs::write(db_path, bytes).unwrap();
}

#[test]
fn a_damaged_page_of_rows_is_found_once_a_run_met_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    damage_the_pages_of_rows(&db);
    assert_eq!(
        move_corrupt_state_db_aside(dir.path()).unwrap(),
        StateDbCheck::Sound,
        "without the note a start only counts"
    );
    std::fs::write(&note, b"").unwrap();
    let StateDbCheck::MovedAside(aside) = move_corrupt_state_db_aside(dir.path()).unwrap() else {
        panic!("with the note the damaged page is found");
    };
    assert!(!db.exists() && aside.exists());
    assert!(!note.exists(), "the note is settled");
    assert!(crate::state_db::StateDb::open(&db).is_ok(), "a fresh database opens");
}

/// The read behind the window takes a list whole, also after a move that stopped halfway, and makes none.
#[test]
fn a_read_whole_puts_a_half_moved_list_back_and_makes_no_list() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let note = state.join(DAMAGE_NOTE_FILENAME);
    std::fs::write(&note, b"").unwrap();
    assert_eq!(read_state_db_whole(state), StateDbWholeRead::Sound);
    assert!(!state.join("state.db").exists() && !note.exists());

    // The newest changes are in the `-wal` alone, and that had moved already.
    let made = tempfile::tempdir().unwrap();
    let db = crate::state_db::StateDb::open(made.path().join("state.db")).unwrap();
    db.set_owner(&crate::account_binding::Identity::new(Some("user-a"), None)).unwrap();
    std::fs::copy(made.path().join("state.db"), state.join("state.db")).unwrap();
    std::fs::copy(made.path().join("state.db-wal"), state.join("state.db.corrupt-wal")).unwrap();
    std::fs::write(&note, b"").unwrap();
    assert!(!state_db_has_an_older_form(state));
    assert_eq!(read_state_db_whole(state), StateDbWholeRead::Sound);
    assert!(!state.join("state.db.corrupt-wal").exists());
    let owner = crate::state_db::StateDb::open(state.join("state.db")).unwrap().owner().unwrap();
    assert_eq!(owner.and_then(|owner| owner.user_id).as_deref(), Some("user-a"));
}

#[test]
fn a_sound_database_is_read_whole_once_and_stays() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    crate::state_db::StateDb::open(&db).unwrap();
    std::fs::write(&note, b"").unwrap();
    assert_eq!(move_corrupt_state_db_aside(dir.path()).unwrap(), StateDbCheck::Sound);
    assert!(!note.exists(), "the next start only counts again");
    assert!(db.exists());
}

#[test]
fn only_damage_is_noted() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::state_db::StateDb::open(dir.path().join("state.db")).unwrap();
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    let failure = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
    note_damage(&db, &failure(rusqlite::ffi::SQLITE_BUSY));
    assert!(!note.exists(), "a busy database is not a damaged one");
    note_damage(&db, &failure(rusqlite::ffi::SQLITE_CORRUPT));
    assert!(note.exists());
}

#[test]
fn a_read_whole_of_a_sound_list_loses_the_note() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    crate::state_db::StateDb::open(&db).unwrap();
    std::fs::write(&note, b"").unwrap();
    assert!(state_db_is_to_be_read_whole(dir.path()));
    assert_eq!(read_state_db_whole(dir.path()), StateDbWholeRead::Sound);
    assert!(!note.exists(), "the note is settled");
    assert!(db.exists());
    assert!(!state_db_is_to_be_read_whole(dir.path()));
    std::fs::write(&note, DAMAGE_NOTE_DAMAGED).unwrap();
    assert!(!state_db_is_to_be_read_whole(dir.path()), "a note that says damaged asks for no read");
}

#[test]
fn a_read_whole_that_finds_a_damaged_page_writes_the_word() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    damage_the_pages_of_rows(&db);
    std::fs::write(&note, b"").unwrap();
    assert_eq!(read_state_db_whole(dir.path()), StateDbWholeRead::Damaged);
    assert!(std::fs::read_to_string(&note).unwrap().starts_with("damaged "), "and which file it is about");
    assert!(db.exists(), "nothing is moved yet");
}

#[test]
fn a_read_whole_that_cannot_open_the_list_leaves_the_note_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("state.db")).unwrap();
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    std::fs::write(&note, b"").unwrap();
    assert_eq!(read_state_db_whole(dir.path()), StateDbWholeRead::Failed);
    assert_eq!(std::fs::read(&note).unwrap(), b"");
}

#[test]
fn a_note_that_says_damaged_puts_the_list_aside_without_a_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    let note = dir.path().join(DAMAGE_NOTE_FILENAME);
    crate::state_db::StateDb::open(&db).unwrap();
    std::fs::write(&note, DAMAGE_NOTE_DAMAGED).unwrap();
    let StateDbCheck::MovedAside(aside) = move_corrupt_state_db_aside(dir.path()).unwrap() else {
        panic!("the word is the answer: a second read would have found it sound and kept it");
    };
    assert!(!db.exists() && aside.exists());
    assert!(!note.exists(), "the note is settled");
    assert!(crate::state_db::StateDb::open(&db).is_ok(), "a fresh database opens");
}
