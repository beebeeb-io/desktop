//! What this PC keeps (Available offline), read in one query each: the kept rows for This PC's list, and the count and
//! size for a line that only needs the numbers (the native Sync pane). Never one query per row over the whole file
//! list (review of desktop#377, P2-2). Pure reads.

use super::fp_shared::IN_FINDER_SQL;
use super::*;

/// A row is kept when its own pin says so, or it inherits one (`FileContractState::effective_pin_state`).
const KEPT_SQL: &str = "(pin_state = 'pinned' OR (pin_state = 'inherit' AND inherited_pin_state = 'pinned'))
     AND status != 'trashing'";

/// How much this PC keeps: the top-most kept items (a kept folder counts once, not its contents) and the bytes of
/// every kept file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KeptSummary {
    pub items: u64,
    pub bytes: i64,
}

/// A kept file this PC does not hold, as [`StateDb::kept_files_to_fetch`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptRow {
    pub file_id: String,
    pub path: String,
    pub size_bytes: i64,
}

/// Which kept files [`StateDb::kept_finder_rows`] reads, and in which order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kept {
    /// Every kept file, by row number.
    Any,
    /// The files the person marked themself, smallest first.
    Marked,
    /// The files kept through a folder, by row number.
    ThroughAFolder,
}

impl Kept {
    fn condition(self) -> &'static str {
        match self {
            Kept::Any => "1",
            Kept::Marked => "pin_state = 'pinned'",
            Kept::ThroughAFolder => "pin_state = 'inherit' AND inherited_pin_state = 'pinned'",
        }
    }

    fn order(self) -> &'static str {
        match self {
            Kept::Any | Kept::ThroughAFolder => "rowid",
            Kept::Marked => "size_bytes, rowid",
        }
    }
}

/// [`StateDb::kept_files_to_fetch`]; `failed_too` with the ones whose last fetch failed.
pub(super) fn kept_to_fetch_sql(failed_too: bool) -> String {
    let statuses = if failed_too {
        "'cloud_only', 'error'"
    } else {
        "'cloud_only'"
    };
    // The plus keeps SQLite from `idx_status` (every online-only row): it reads the two indexes of the kept rows.
    format!(
        "SELECT file_id, path, size_bytes FROM files WHERE {KEPT_SQL}
           AND item_kind = 'file' AND size_bytes > 0 AND +status IN ({statuses})
           AND COALESCE(name_unreadable, 0) = 0
           AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id)
           AND NOT EXISTS (SELECT 1 FROM held_edits h WHERE h.file_id = files.file_id)
         ORDER BY rowid"
    )
}

impl StateDb {
    /// The kept files this PC does not hold, oldest row first, at most `limit`: kept by [`KEPT_SQL`] (its own pin or
    /// an inherited one), a file with bytes, `cloud_only` (and `error` when `failed_too`: a failed Windows fetch ends
    /// there), with nothing queued and no edit held (the stale rule's two clauses). Task 2523 S6: what a tick fetches.
    /// Windows: a name it allows no file with is passed over before the limit: such a file is only in the cloud, and
    /// enough of them held back every file behind them for good.
    /// Nor one marked unreadable (`set_name_unreadable`): it is named again once the mark is cleared.
    pub fn kept_files_to_fetch(&self, limit: usize, failed_too: bool) -> Result<Vec<KeptRow>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&kept_to_fetch_sql(failed_too))?;
        // Read one by one and stopped at the limit, so no more rows are looked at than it takes.
        let rows = stmt.query_map([], |row| {
            Ok(KeptRow {
                file_id: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get(2)?,
            })
        })?;
        // One renamed elsewhere to such a name still has its entry under the old one.
        let has_place = |row: &KeptRow| {
            crate::stored_path::has_place_on_windows(&row.path)
                || super::moved_places::disk_path_conn(&conn, &row.file_id, &row.path)
                    .is_ok_and(|on_disk| crate::stored_path::has_place_on_windows(&on_disk))
        };
        rows.filter(|row| !cfg!(target_os = "windows") || row.as_ref().map_or(true, has_place))
        .take(limit)
        .collect()
    }

    /// On a Mac: the kept files the engine holds no copy of, at most `limit`, for Finder to download: first the files
    /// the person marked themself, smallest first, then the files kept through a folder, oldest row first. So one file
    /// marked after a big folder does not wait for the whole folder. Also an empty file (Finder shows it as online only
    /// too) and one whose last download failed. Not one with something queued or an edit held, and one another
    /// person shares only while Finder has the folder "Shared with me", and not one marked unreadable.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub(crate) fn kept_files_for_finder(&self, limit: usize) -> Result<Vec<KeptRow>> {
        // Not in `kept_finder_rows`: a marked file whose copy is here is still looked at (`kept_files_held_after`).
        let missing = "status IN ('cloud_only', 'error') AND COALESCE(name_unreadable, 0) = 0";
        let mut rows = self.kept_finder_rows(Kept::Marked, missing, 0, limit)?;
        if rows.len() < limit {
            rows.extend(self.kept_finder_rows(Kept::ThroughAFolder, missing, 0, limit - rows.len())?);
        }
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    /// On a Mac: the kept files the engine records a copy of, after the row `after`, at most `limit`, each with its row
    /// number. Finder may have let such a copy go.
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-support")), allow(dead_code))]
    pub(crate) fn kept_files_held_after(&self, after: i64, limit: usize) -> Result<Vec<(i64, KeptRow)>> {
        self.kept_finder_rows(Kept::Any, "status = 'local'", after, limit)
    }

    fn kept_finder_rows(&self, which: Kept, status: &str, after: i64, limit: usize) -> Result<Vec<(i64, KeptRow)>> {
        let (condition, order) = (which.condition(), which.order());
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT rowid, file_id, path, size_bytes FROM files
             WHERE rowid > ?1 AND {KEPT_SQL} AND ({condition}) AND item_kind = 'file' AND {status} AND {IN_FINDER_SQL}
               AND NOT EXISTS (SELECT 1 FROM operation_queue q WHERE q.file_id = files.file_id)
               AND NOT EXISTS (SELECT 1 FROM held_edits h WHERE h.file_id = files.file_id)
             ORDER BY {order} LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![after, i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((
                row.get(0)?,
                KeptRow {
                    file_id: row.get(1)?,
                    path: row.get(2)?,
                    size_bytes: row.get(3)?,
                },
            ))
        })?;
        rows.collect()
    }

    /// On a Mac: the kept files below the folder at `path`: the id, the path, and whether the engine records a copy. Below
    /// one of the person's own (`of_a_share` is false) nothing that others share, whatever its path.
    pub(crate) fn kept_files_below(&self, path: &str, of_a_share: bool) -> Result<Vec<(String, String, bool)>> {
        let theirs = if of_a_share { IN_FINDER_SQL } else { "namespace != 'shared_with_me'" };
        let conn = self.0.lock().expect("state_db mutex poisoned");
        // '0' is the character after '/': the range is everything below the folder, read through the path index.
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT file_id, path, status NOT IN ('cloud_only', 'downloading', 'error') FROM files
             WHERE path > ?1 || '/' AND path < ?1 || '0' AND {KEPT_SQL} AND item_kind = 'file'
               AND {theirs}"
        ))?;
        let rows = stmt.query_map(params![path], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        rows.collect()
    }

    /// The ids of everything below the folder at `path`, read through the path index as [`Self::kept_files_below`].
    pub(crate) fn ids_below(&self, path: &str) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare_cached(
            "SELECT file_id FROM files WHERE path >= ?1 || '/' AND path < ?1 || '0' ORDER BY path ASC",
        )?;
        let rows = stmt.query_map(params![path], |row| row.get(0))?;
        rows.collect()
    }

    /// Every kept row (files and folders, a kept folder's contents included), by path, with nothing else of the file
    /// list: one query.
    pub fn kept_rows(&self) -> Result<Vec<FileEntry>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {FILE_OVERVIEW_COLUMNS} FROM files WHERE {KEPT_SQL} ORDER BY path ASC"
        ))?;
        let rows = stmt.query_map([], file_overview_row)?;
        rows.map(|row| row.map(|(entry, _)| entry)).collect()
    }

    /// For each of these files this account holds: its size in bytes and whether it is kept (the same rule as
    /// [`Self::kept_rows`]), in ONE query. A file with no row is left out.
    pub fn sizes_and_kept(&self, file_ids: &[String]) -> Result<std::collections::HashMap<String, (i64, bool)>> {
        if file_ids.is_empty() {
            return Ok(Default::default());
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let marks = vec!["?"; file_ids.len()].join(",");
        let mut stmt = conn.prepare(&format!(
            "SELECT file_id, size_bytes, {KEPT_SQL} FROM files WHERE file_id IN ({marks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(file_ids.iter()), |row| {
            Ok((row.get(0)?, (row.get(1)?, row.get::<_, bool>(2)?)))
        })?;
        rows.collect()
    }

    /// The count and size of what is kept, from one read. A kept row counts as an item only when no kept row is a folder
    /// it is in (by path: live rows carry the hierarchy in `path`): each folder on its way is looked up, never every
    /// kept row for every other one.
    pub fn kept_summary(&self) -> Result<KeptSummary> {
        let kept: Vec<(String, bool, i64)> = {
            let conn = self.0.lock().expect("state_db mutex poisoned");
            let mut stmt = conn.prepare(&format!("SELECT path, item_kind = 'folder', size_bytes FROM files WHERE {KEPT_SQL}"))?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<Result<_>>()?
        };
        let places: std::collections::HashSet<&str> = kept.iter().map(|(path, ..)| path.as_str()).collect();
        let alone = |path: &str| !path.match_indices('/').any(|(at, _)| places.contains(&path[..at]));
        Ok(KeptSummary {
            items: kept.iter().filter(|(path, ..)| alone(path)).count() as u64,
            bytes: kept.iter().filter(|(_, folder, _)| !folder).map(|(.., size)| size.max(&0)).sum(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        (dir, db)
    }

    fn put(db: &StateDb, id: &str, path: &str, size: i64, folder: bool, status: FileStatus) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status,
            size_bytes: size,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: if folder { ItemKind::Folder } else { ItemKind::File },
        };
        // As production writes a row: with its contract (the kind lives there too).
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = entry.item_kind.clone())
            .unwrap();
    }

    /// A kept folder with two files, a kept file elsewhere, a file not kept, a kept file being trashed: the rows and
    /// the numbers count exactly the kept ones, the folder once.
    #[test]
    fn kept_rows_and_summary_count_only_what_is_kept() {
        let (_dir, db) = db();
        // A folder row with a size of its own (as a server can report one): never counted as bytes kept.
        put(&db, "d-a", "A", 4_096, true, FileStatus::Local);
        put(&db, "f-1", "A/one.txt", 100, false, FileStatus::Local);
        put(&db, "f-2", "A/two.txt", 50, false, FileStatus::CloudOnly);
        put(&db, "f-3", "loose.txt", 7, false, FileStatus::Local);
        put(&db, "f-4", "free.txt", 1_000, false, FileStatus::Local);
        put(&db, "f-5", "going.txt", 9, false, FileStatus::Trashing);
        db.set_recursive_pin("d-a", true, 1).unwrap();
        db.set_recursive_pin("f-3", true, 1).unwrap();
        db.set_recursive_pin("f-5", true, 1).unwrap();
        let paths: Vec<String> = db.kept_rows().unwrap().into_iter().map(|e| e.path).collect();
        assert_eq!(paths, ["A", "A/one.txt", "A/two.txt", "loose.txt"]);
        assert_eq!(db.kept_summary().unwrap(), KeptSummary { items: 2, bytes: 157 });
        // A folder released: its contents go with it.
        db.set_recursive_pin("d-a", false, 2).unwrap();
        assert_eq!(db.kept_summary().unwrap(), KeptSummary { items: 1, bytes: 7 });
        assert_eq!(db.kept_rows().unwrap().len(), 1);
    }

    /// S6 R1: the tick names a kept file this PC does not hold, kept by its own pin or by its folder's, with bytes,
    /// nothing queued and no edit held; `error` only when the platform's failed fetch ends there (Windows).
    #[test]
    fn s6_kept_the_tick_names_kept_files_this_pc_does_not_hold() {
        let (_dir, db) = db();
        put(&db, "own", "own.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "d", "D", 0, true, FileStatus::CloudOnly);
        put(&db, "inh", "D/in.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "err", "err.txt", 10, false, FileStatus::Error);
        put(&db, "free", "free.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "here", "here.txt", 10, false, FileStatus::Local);
        put(&db, "down", "down.txt", 10, false, FileStatus::Downloading);
        put(&db, "conf", "conf.txt", 10, false, FileStatus::Conflict);
        put(&db, "trash", "trash.txt", 10, false, FileStatus::Trashing);
        put(&db, "empty", "empty.txt", 0, false, FileStatus::CloudOnly);
        put(&db, "op", "op.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "held", "held.txt", 10, false, FileStatus::CloudOnly);
        for id in [
            "own", "d", "err", "here", "down", "conf", "trash", "empty", "op", "held",
        ] {
            db.set_recursive_pin(id, true, 1).unwrap();
        }
        for sql in [
            "INSERT INTO operation_queue (op_id, kind, file_id) VALUES ('q', 'hydrate_file', 'op')",
            "INSERT INTO held_edits (file_id, reason, fingerprint, detected_at) VALUES ('held', 'base_unknown', 'f', 1)",
        ] {
            db.test_execute(sql).unwrap();
        }
        let named = |failed_too: bool| -> Vec<String> {
            let rows = db.kept_files_to_fetch(100, failed_too).unwrap();
            rows.into_iter().map(|row| row.file_id).collect()
        };
        println!("s6 kept rule: {:?} / {:?}", named(false), named(true));
        assert_eq!(named(false), ["own", "inh"], "own pin and inherited, cloud-only");
        assert_eq!(named(true), ["own", "inh", "err"], "a failed fetch's row too");
        let row = &db.kept_files_to_fetch(1, false).unwrap()[0];
        assert_eq!(
            row,
            &KeptRow {
                file_id: "own".into(),
                path: "own.txt".into(),
                size_bytes: 10
            }
        );
    }

    /// A file whose own pin says nothing is found through the folder that is kept.
    #[test]
    fn a_file_kept_through_its_folder_is_fetched() {
        let (_dir, db) = db();
        put(&db, "d", "D", 0, true, FileStatus::CloudOnly);
        put(&db, "in", "D/in.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "out", "out.txt", 10, false, FileStatus::CloudOnly);
        assert!(db.kept_files_to_fetch(100, true).unwrap().is_empty());
        db.set_recursive_pin("d", true, 1).unwrap();
        let ids: Vec<String> = db
            .kept_files_to_fetch(100, false)
            .unwrap()
            .into_iter()
            .map(|row| row.file_id)
            .collect();
        assert_eq!(ids, ["in"]);
    }

    /// A Mac: the files a person marked themself go first, the smallest of them in front, then the files of a kept
    /// folder in row order; the limit counts both together.
    #[test]
    fn a_marked_file_goes_before_the_files_of_a_kept_folder() {
        let (_dir, db) = db();
        put(&db, "d", "D", 0, true, FileStatus::CloudOnly);
        for n in 1..=5 {
            // The later the row the smaller the file: the order of a folder's files is that of the rows.
            put(&db, &format!("in-{n}"), &format!("D/{n}.txt"), 10 - n, false, FileStatus::CloudOnly);
        }
        put(&db, "big", "big.txt", 5_000, false, FileStatus::CloudOnly);
        put(&db, "small", "small.txt", 100, false, FileStatus::CloudOnly);
        for id in ["d", "big", "small"] {
            db.set_recursive_pin(id, true, 1).unwrap();
        }
        let named = |limit: usize| -> Vec<String> {
            let rows = db.kept_files_for_finder(limit).unwrap();
            rows.into_iter().map(|row| row.file_id).collect()
        };
        assert_eq!(named(100), ["small", "big", "in-1", "in-2", "in-3", "in-4", "in-5"]);
        assert_eq!(named(3), ["small", "big", "in-1"]);
        assert_eq!(named(1), ["small"]);
    }

    /// A kept file marked unreadable is not asked for, on a PC or by Finder, until the mark is cleared. One whose copy
    /// is here is still looked at.
    #[test]
    fn a_marked_unreadable_file_is_not_asked_for() {
        let (_dir, db) = db();
        put(&db, "d", "D", 0, true, FileStatus::CloudOnly);
        put(&db, "open", "D/open.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "shut", "D/shut.txt", 10, false, FileStatus::CloudOnly);
        put(&db, "here", "D/here.txt", 10, false, FileStatus::Local);
        db.set_recursive_pin("d", true, 1).unwrap();
        for id in ["shut", "here"] {
            assert!(db.set_name_unreadable(id, true).unwrap());
        }
        let named = || -> (Vec<String>, Vec<String>) {
            let pc = db.kept_files_to_fetch(100, true).unwrap();
            let finder = db.kept_files_for_finder(100).unwrap();
            let ids = |rows: Vec<KeptRow>| rows.into_iter().map(|row| row.file_id).collect();
            (ids(pc), ids(finder))
        };
        assert_eq!(named(), (vec!["open".to_string()], vec!["open".to_string()]));
        let held = db.kept_files_held_after(0, 100).unwrap();
        assert_eq!(held.into_iter().map(|(_, row)| row.file_id).collect::<Vec<_>>(), ["here"]);
        assert!(db.set_name_unreadable("shut", false).unwrap());
        let both = vec!["open".to_string(), "shut".to_string()];
        assert_eq!(named(), (both.clone(), both));
    }

    /// A Mac: a kept file another person shares is Finder's to download only while Finder has the folder "Shared with
    /// me". An own file always is.
    #[test]
    fn a_kept_shared_file_is_finders_only_with_the_folder() {
        let (_dir, db) = db();
        put(&db, "own", "own.txt", 5, false, FileStatus::CloudOnly);
        for (id, path, parent, folder) in [
            ("share", "Shared with me/Notes", None, true),
            ("in", "Shared with me/Notes/in.txt", Some("share"), false),
        ] {
            put_in(&db, id, path, parent, folder);
            let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
            contract.namespace = Namespace::SharedWithMe;
            db.set_file_contract_state(&contract).unwrap();
        }
        for id in ["own", "in"] {
            db.set_recursive_pin(id, true, 1).unwrap();
        }
        let asked = || -> Vec<String> {
            let rows = db.kept_files_for_finder(100).unwrap();
            rows.into_iter().map(|row| row.file_id).collect()
        };
        let below = || db.kept_files_below("Shared with me/Notes", true).unwrap().len();
        assert_eq!((asked(), below()), (vec!["own".to_string()], 0), "never shown");
        assert!(db.settle_fp_shared(true).unwrap());
        assert_eq!((asked(), below()), (vec!["own".to_string(), "in".to_string()], 1), "shown");
        assert!(db.settle_fp_shared(false).unwrap());
        assert_eq!((asked(), below()), (vec!["own".to_string()], 0), "gone again");
    }

    /// A Mac: an own folder called "Shared with me" is kept without what others share, whose paths are below its own. A
    /// share is kept only by its own mark; one an earlier version set through such a folder goes.
    #[test]
    fn an_own_folder_of_that_name_keeps_nothing_that_others_share() {
        let (_dir, db) = db();
        put_in(&db, "own", "Shared with me", None, true);
        put_in(&db, "mine", "Shared with me/mine.txt", Some("own"), false);
        for (id, path, parent, folder) in [
            ("share", "Shared with me/Notes", None, true),
            ("in", "Shared with me/Notes/in.txt", Some("share"), false),
        ] {
            put_in(&db, id, path, parent, folder);
            let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
            contract.namespace = Namespace::SharedWithMe;
            contract.shared_root_id = Some("share".into());
            db.set_file_contract_state(&contract).unwrap();
        }
        assert!(db.settle_fp_shared(true).unwrap());
        let kept = || -> Vec<String> { db.kept_rows().unwrap().into_iter().map(|row| row.file_id).collect() };
        on_a_mac(|| {
            db.set_recursive_pin("own", true, 1).unwrap();
            assert_eq!(kept(), ["own", "mine"]);
            assert_eq!(db.kept_files_below("Shared with me", false).unwrap().len(), 1);
            db.test_execute("UPDATE files SET inherited_pin_state = 'pinned' WHERE file_id IN ('share', 'in')").unwrap();
            db.settle_inherited_pins().unwrap();
            assert_eq!(kept(), ["own", "mine"], "marks from before go");
            db.set_recursive_pin("share", true, 2).unwrap();
            db.set_recursive_pin("own", false, 3).unwrap();
            assert_eq!(kept(), ["share", "in"], "a share keeps its own mark");
        });
    }

    fn on_a_mac<T>(f: impl FnOnce() -> T) -> T {
        crate::file_provider_port::with_finder_copies(Default::default(), f)
    }

    fn put_in(db: &StateDb, id: &str, path: &str, parent: Option<&str>, folder: bool) {
        put(db, id, path, 10, folder, FileStatus::CloudOnly);
        let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
        contract.parent_id = parent.map(str::to_string);
        db.set_file_contract_state(&contract).unwrap();
    }

    /// The ids in the change log after `since`, in order. Each is a change of what is kept.
    fn logged(db: &StateDb, since: i64) -> Vec<String> {
        let page = db
            .list_file_changes_paged(Some(since.to_string().as_bytes()), 100_000)
            .unwrap()
            .unwrap();
        let ids = page.0.into_iter().filter(|change| change.kind == FpChangeKind::Kept);
        ids.map(|change| change.file_id).collect()
    }

    /// On a Mac a keep writes one change row for each item whose keep really changed, and none for the others; another
    /// system's log does not move.
    #[test]
    fn a_keep_on_a_mac_logs_exactly_the_items_it_changed() {
        let (_dir, db) = db();
        put_in(&db, "d", "D", None, true);
        put_in(&db, "one", "D/one.txt", Some("d"), false);
        put_in(&db, "two", "D/two.txt", Some("d"), false);
        put_in(&db, "else", "else.txt", None, false);
        let tip = || db.fp_change_tip().unwrap();
        let since = tip();
        db.set_recursive_pin("one", true, 1).unwrap();
        db.set_recursive_pin("one", false, 1).unwrap();
        assert_eq!(tip(), since, "nothing is logged off a Mac");
        on_a_mac(|| {
            db.set_recursive_pin("one", true, 2).unwrap();
            assert_eq!(logged(&db, since), ["one"]);
            let since = tip();
            db.set_recursive_pin("d", true, 3).unwrap();
            assert_eq!(logged(&db, since), ["d", "two"], "the file kept already is not said again");
            let since = tip();
            db.set_recursive_pin("d", true, 4).unwrap();
            assert!(logged(&db, since).is_empty(), "kept again changes nothing");
            db.set_recursive_pin("d", false, 5).unwrap();
            assert_eq!(logged(&db, since), ["d", "two"], "the file with a keep of its own stays kept");
        });
    }

    /// A version before 0.9.4 fails on a word it does not know: the log holds none, and still says which changes are of
    /// what is kept. Rows such a version wrote (no `kept`), and a word of a later one, are read too.
    #[test]
    fn the_log_holds_only_words_an_older_version_reads() {
        let (_dir, db) = db();
        put_in(&db, "one", "one.txt", None, false);
        let since = db.fp_change_tip().unwrap();
        on_a_mac(|| db.set_recursive_pin("one", true, 1).unwrap());
        db.record_file_change("one", FpChangeKind::Deleted, None).unwrap();
        for word in ["modified", "of_a_later_version"] {
            db.test_execute(&format!(
                "INSERT INTO fp_changes (seq, file_id, kind, recorded_at)
                 SELECT MAX(seq) + 1, 'one', '{word}', 1 FROM fp_changes"
            ))
            .unwrap();
        }
        let conn = db.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT kind FROM fp_changes WHERE seq > ?1 ORDER BY seq").unwrap();
        let words: Vec<String> = stmt.query_map([since], |row| row.get(0)).unwrap().collect::<Result<_>>().unwrap();
        drop(stmt);
        drop(conn);
        assert_eq!(words, ["modified", "deleted", "modified", "of_a_later_version"]);
        let page = db.list_file_changes_paged(Some(since.to_string().as_bytes()), 100).unwrap().unwrap().0;
        let kinds: Vec<FpChangeKind> = page.into_iter().map(|change| change.kind).collect();
        use FpChangeKind::{Deleted, Kept, Modified};
        assert_eq!(kinds, [Kept, Deleted, Modified, Modified]);
    }

    /// A folder of many files is logged once each.
    #[test]
    fn a_kept_folder_of_many_files_is_logged_in_one_change() {
        let (_dir, db) = db();
        put_in(&db, "d", "D", None, true);
        for n in 0..2_000 {
            put_in(&db, &format!("f{n:05}"), &format!("D/{n}.txt"), Some("d"), false);
        }
        let since = db.fp_change_tip().unwrap();
        on_a_mac(|| db.set_recursive_pin("d", true, 1).unwrap());
        assert_eq!(logged(&db, since).len(), 2_001);
    }

    /// A Mac: what comes into a kept folder later is kept, what leaves it is not, an item taken out of the keep by its
    /// own switch stays out, and a row whose folder is not known yet is left as it is.
    #[test]
    fn items_follow_the_kept_folder_they_are_in() {
        let (_dir, db) = db();
        put_in(&db, "d", "D", None, true);
        put_in(&db, "out", "D/out.txt", Some("d"), false);
        put_in(&db, "off", "D/off.txt", Some("d"), false);
        on_a_mac(|| {
            db.set_recursive_pin("d", true, 1).unwrap();
            db.set_recursive_pin("off", false, 1).unwrap();
        });
        assert!(db.settle_inherited_pins().unwrap().is_empty(), "each switch said its own");
        // A new folder with a file in it, a file moved out, and one whose folder has no row.
        put_in(&db, "sub", "D/sub", Some("d"), true);
        put_in(&db, "new", "D/sub/new.txt", Some("sub"), false);
        put_in(&db, "out", "out.txt", None, false);
        put_in(&db, "lost", "X/lost.txt", Some("no-such-folder"), false);
        let since = db.fp_change_tip().unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["new", "out", "sub"]);
        assert_eq!(logged(&db, since), ["new", "out", "sub"]);
        let kept: Vec<String> = db.kept_rows().unwrap().into_iter().map(|e| e.file_id).collect();
        assert_eq!(kept, ["d", "sub", "new"]);
    }

    /// What an older version switched is in the pins alone: Finder hears of it once, on or off, also when nothing is kept
    /// any more.
    #[test]
    fn what_an_older_version_switched_is_said_once() {
        let (_dir, db) = db();
        put_in(&db, "d", "D", None, true);
        put_in(&db, "in", "D/in.txt", Some("d"), false);
        put_in(&db, "else", "else.txt", None, false);
        // Off a Mac the switch writes what an older version writes.
        db.set_recursive_pin("d", true, 1).unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["d", "in"], "kept before this version ran");
        assert!(db.settle_inherited_pins().unwrap().is_empty());
        db.set_recursive_pin("d", false, 2).unwrap();
        db.set_recursive_pin("else", true, 2).unwrap();
        let since = db.fp_change_tip().unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["d", "else", "in"]);
        assert_eq!(logged(&db, since), ["d", "else", "in"]);
        assert!(db.settle_inherited_pins().unwrap().is_empty());
        db.set_recursive_pin("else", false, 3).unwrap();
        assert_eq!(db.settle_inherited_pins().unwrap(), ["else"], "the last one, with nothing kept");
        assert!(db.settle_inherited_pins().unwrap().is_empty());
    }

    /// A keep reads the folder before it writes: while another connection writes, it waits for that one, and it is not
    /// refused because of what that one changed.
    #[test]
    fn a_keep_waits_for_another_writer() {
        let (dir, db) = db();
        put_in(&db, "d", "D", None, true);
        put_in(&db, "in", "D/in.txt", Some("d"), false);
        let other = Connection::open(dir.path().join("state.db")).unwrap();
        other
            .execute_batch("BEGIN IMMEDIATE; UPDATE files SET modified_at = 2 WHERE file_id = 'in';")
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            other.execute_batch("COMMIT").unwrap();
        });
        assert_eq!(db.set_recursive_pin("d", true, 1).unwrap(), ["d", "in"]);
        release.join().unwrap();
        assert_eq!(db.kept_rows().unwrap().len(), 2);
    }

    /// Nothing kept: no rows, zero and zero.
    #[test]
    fn nothing_kept_reads_as_zero() {
        let (_dir, db) = db();
        put(&db, "f-1", "one.txt", 100, false, FileStatus::Local);
        assert!(db.kept_rows().unwrap().is_empty());
        assert_eq!(db.kept_summary().unwrap(), KeptSummary::default());
    }
}
