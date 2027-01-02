//! The folder "Shared with me" in Finder: whether the system was told of it, and the lines in the change log when it
//! comes, is read again or goes.
//!
//! It has no row. Directly in it are the shared rows without a parent. Finder has it while the mark ([`KEY`]) names a
//! version; only then do the listing, the change feed and a question about one item know it
//! (`ipc_socket/shared_items.rs`). Without a live shared item there is no mark, and nothing is written.
//!
//! Must not: change a row of `files`, or call the File Provider.
//! Tests: this file.

use super::*;

/// The folder's id in Finder and in the app's own lists. Never the id of a row.
pub const FP_SHARED_WITH_ME: &str = "namespace:shared_with_me";

/// No value: Finder never had the folder. [`GONE`]: it had it. Else the version of Beebeeb that told Finder last.
const KEY: &str = "fp_shared";
const GONE: &str = "gone";

/// Whether Finder has a row: every own one, and somebody else's while the mark ([`KEY`], not [`GONE`]) names a version.
pub(super) const IN_FINDER_SQL: &str = "(namespace != 'shared_with_me'
     OR EXISTS(SELECT 1 FROM sync_state WHERE key = 'fp_shared' AND value != 'gone'))";

const LIVE: &str = "namespace = 'shared_with_me' AND status != 'trashing' AND TRIM(path, '/') != ''";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpShared {
    Never,
    Shown,
    Gone,
}

/// The mark, and whether something shared is directly in the folder.
fn now_conn(conn: &Connection) -> Result<(Option<String>, bool)> {
    let mark = conn
        .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
        .query_row(params![KEY], |row| row.get(0))
        .optional()?;
    let live = conn
        .prepare_cached(&format!("SELECT EXISTS(SELECT 1 FROM files WHERE {LIVE} AND parent_id IS NULL)"))?
        .query_row([], |row| row.get(0))?;
    Ok((mark, live))
}

fn ids_conn(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    conn.prepare(sql)?.query_map([], |row| row.get(0))?.collect()
}

fn state_of(mark: Option<&str>) -> FpShared {
    match mark {
        None => FpShared::Never,
        Some(GONE) => FpShared::Gone,
        Some(_) => FpShared::Shown,
    }
}

impl StateDb {
    pub fn fp_shared(&self) -> Result<FpShared> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mark: Option<String> = conn
            .prepare_cached("SELECT value FROM sync_state WHERE key = ?1")?
            .query_row(params![KEY], |row| row.get(0))
            .optional()?;
        Ok(state_of(mark.as_deref()))
    }

    /// How many items are directly in the folder.
    pub fn fp_shared_top_count(&self) -> Result<i64> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!("SELECT COUNT(*) FROM files WHERE {LIVE} AND parent_id IS NULL"))?
            .query_row([], |row| row.get(0))
    }

    /// Whether `file_id` has no row and was somebody else's until a moment ago (the log keeps a week): the log names
    /// this folder as one it left.
    pub fn fp_was_shared(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT NOT EXISTS(SELECT 1 FROM files WHERE file_id = ?1)
                AND EXISTS(SELECT 1 FROM fp_changes WHERE file_id = ?1 AND kind = 'deleted' AND old_parent_id = ?2)",
        )?
        .query_row(params![file_id, FP_SHARED_WITH_ME], |row| row.get(0))
    }

    /// The items the log names after `tip` ([`Self::fp_change_tip`]), each once. One more than a signal looks up one by
    /// one is enough: that many signals without looking.
    pub fn fp_changed_after(&self, tip: i64) -> Result<Vec<String>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(
            "SELECT file_id FROM fp_changes WHERE seq > ?1 GROUP BY file_id ORDER BY MIN(seq) LIMIT 2001",
        )?
        .query_map(params![tip], |row| row.get(0))?
        .collect()
    }

    /// The path for the shared item `file_id`, which belongs at `path`: that, or the one beside it when another shared
    /// item is there. Finder has one item of a name in a folder, whatever its capitals.
    pub(crate) fn free_shared_place(&self, path: String, file_id: &str, is_folder: bool) -> Result<String> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let taken: bool = conn
            .prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM files WHERE path = ?1 COLLATE NOCASE AND namespace = 'shared_with_me'
                                 AND status != 'trashing' AND file_id != ?2)",
            )?
            .query_row(params![path, file_id], |row| row.get(0))?;
        if !taken {
            return Ok(path);
        }
        Ok(match path.rsplit_once('/') {
            Some((folder, leaf)) => {
                format!("{folder}/{}", crate::shared_container::beside_as(leaf, file_id, is_folder))
            }
            None => crate::shared_container::beside_as(&path, file_id, is_folder),
        })
    }

    /// Brings the folder into Finder when `wanted` and something is shared, takes it out when not, and has its items read
    /// again once for each version that runs. Returns whether the log got a line.
    pub fn settle_fp_shared(&self, wanted: bool) -> Result<bool> {
        self.settle_fp_shared_of(wanted, crate::api_client::CLIENT_VERSION_HEADER_VALUE)
    }

    fn settle_fp_shared_of(&self, wanted: bool, version: &str) -> Result<bool> {
        let settled = |mark: Option<&str>, show: bool| match state_of(mark) {
            FpShared::Shown => show && mark == Some(version),
            FpShared::Never | FpShared::Gone => !show,
        };
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        // Nearly every tick ends here, without a write.
        let (mark, live) = now_conn(&conn)?;
        if settled(mark.as_deref(), wanted && live) {
            return Ok(false);
        }
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let (mark, live) = now_conn(&tx)?;
        let show = wanted && live;
        if settled(mark.as_deref(), show) {
            return Ok(false);
        }
        let top = || Some(FP_LOG_TOP.to_string());
        // What Finder holds of them: directly in the folder, or in one of theirs it has listed.
        let held = ids_conn(
            &tx,
            &format!(
                "SELECT file_id FROM files WHERE {LIVE}
                    AND (parent_id IS NULL OR parent_id IN (SELECT container_id FROM fp_materialized)) ORDER BY rowid"
            ),
        )?;
        // The person's own items at the top that are called like the folder: shown under another name while it is there.
        let namesakes = ids_conn(
            &tx,
            &format!(
                "SELECT file_id FROM files WHERE namespace = 'my_files' AND parent_id IS NULL AND status != 'trashing'
                    AND TRIM(path, '/') = '{}' COLLATE NOCASE ORDER BY rowid",
                crate::shared_container::NAME
            ),
        )?;
        let modified = |ids: &[String]| -> Result<()> {
            for id in ids {
                record_file_change_conn(&tx, id, FpChangeKind::Modified, None)?;
            }
            Ok(())
        };
        match (state_of(mark.as_deref()), show) {
            (FpShared::Shown, true) => {
                record_file_change_conn(&tx, FP_SHARED_WITH_ME, FpChangeKind::Modified, top())?;
                modified(&held)?;
            }
            (_, true) => {
                // The place is free before the folder comes.
                modified(&namesakes)?;
                record_file_change_conn(&tx, FP_SHARED_WITH_ME, FpChangeKind::Created, top())?;
            }
            (_, false) => {
                for id in &held {
                    record_file_change_conn(&tx, id, FpChangeKind::Deleted, Some(FP_SHARED_WITH_ME.to_string()))?;
                }
                record_file_change_conn(&tx, FP_SHARED_WITH_ME, FpChangeKind::Deleted, top())?;
                modified(&namesakes)?;
            }
        }
        tx.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY, if show { version } else { GONE }],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHARED: Namespace = Namespace::SharedWithMe;
    const OWN: Namespace = Namespace::MyFiles;

    fn open() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        (dir, db)
    }

    fn seed(db: &StateDb, id: &str, path: &str, parent: Option<&str>, namespace: Namespace, kind: ItemKind) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::CloudOnly,
            size_bytes: 0,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(str::to_string),
            item_kind: kind.clone(),
        };
        db.upsert_file_with_contract(&entry, |contract| {
            contract.item_kind = kind;
            contract.parent_id = parent.map(str::to_string);
            contract.namespace = namespace;
        })
        .unwrap();
    }

    fn shared_folder(db: &StateDb, id: &str, name: &str) {
        seed(db, id, &format!("Shared with me/{name}"), None, SHARED, ItemKind::Folder);
    }

    fn trash(db: &StateDb, id: &str) {
        let conn = db.0.lock().unwrap();
        conn.execute("UPDATE files SET status = 'trashing' WHERE file_id = ?1", params![id]).unwrap();
    }

    fn mark(db: &StateDb) -> Option<String> {
        now_conn(&db.0.lock().unwrap()).unwrap().0
    }

    /// The lines `act` adds to the log: the item, what happened, and the folder it left.
    fn lines(db: &StateDb, act: impl FnOnce()) -> Vec<(String, &'static str, Option<String>)> {
        let tip = db.fp_change_tip().unwrap();
        act();
        let (changes, _) = db.list_file_changes(None).unwrap().unwrap();
        changes
            .into_iter()
            .filter(|change| change.seq > tip)
            .map(|change| (change.file_id, change.kind.as_str(), change.old_parent_id))
            .collect()
    }

    fn line(id: &str, kind: &'static str, left: Option<&str>) -> (String, &'static str, Option<String>) {
        (id.to_string(), kind, left.map(str::to_string))
    }

    fn settle(db: &StateDb, wanted: bool, changes: bool) -> Vec<(String, &'static str, Option<String>)> {
        lines(db, || assert_eq!(db.settle_fp_shared_of(wanted, "1.0.0").unwrap(), changes))
    }

    #[test]
    fn nothing_shared_writes_nothing() {
        let (_dir, db) = open();
        seed(&db, "own", "/Shared with me", None, OWN, ItemKind::Folder);
        let logged = lines(&db, || assert!(!db.settle_fp_shared(true).unwrap()));
        assert!(logged.is_empty());
        assert_eq!(mark(&db), None);
        assert_eq!(db.fp_shared().unwrap(), FpShared::Never);
        assert_eq!(db.fp_shared_top_count().unwrap(), 0);
    }

    /// The folder comes once; an own folder of that name, whatever its capitals, is read again before it.
    #[test]
    fn the_folder_comes_once_after_its_namesake() {
        let (_dir, db) = open();
        seed(&db, "own", "/shared with me", None, OWN, ItemKind::Folder);
        seed(&db, "other", "/Other", None, OWN, ItemKind::Folder);
        shared_folder(&db, "share", "Notes");
        assert_eq!(
            settle(&db, true, true),
            [line("own", "modified", None), line(FP_SHARED_WITH_ME, "created", Some(FP_LOG_TOP))]
        );
        assert_eq!(mark(&db).as_deref(), Some("1.0.0"));
        assert_eq!(db.fp_shared().unwrap(), FpShared::Shown);
        assert_eq!(db.fp_shared_top_count().unwrap(), 1);
        assert!(settle(&db, true, false).is_empty(), "once");
    }

    #[test]
    fn the_last_share_takes_the_folder_along() {
        let (_dir, db) = open();
        seed(&db, "own", "/Shared with me", None, OWN, ItemKind::Folder);
        shared_folder(&db, "share", "Notes");
        settle(&db, true, true);
        db.delete_file("share").unwrap();
        assert_eq!(
            settle(&db, true, true),
            [line(FP_SHARED_WITH_ME, "deleted", Some(FP_LOG_TOP)), line("own", "modified", None)]
        );
        assert_eq!(mark(&db).as_deref(), Some(GONE));
        assert_eq!(db.fp_shared().unwrap(), FpShared::Gone);
        assert!(settle(&db, true, false).is_empty(), "once");
    }

    /// Switched off with something still shared: what is directly in the folder goes first. On again brings it back.
    #[test]
    fn switched_off_it_goes_and_on_again_it_comes_back() {
        let (_dir, db) = open();
        seed(&db, "own", "/Shared with me", None, OWN, ItemKind::Folder);
        shared_folder(&db, "share", "Notes");
        settle(&db, true, true);
        assert_eq!(
            settle(&db, false, true),
            [
                line("share", "deleted", Some(FP_SHARED_WITH_ME)),
                line(FP_SHARED_WITH_ME, "deleted", Some(FP_LOG_TOP)),
                line("own", "modified", None),
            ]
        );
        assert_eq!(db.fp_shared().unwrap(), FpShared::Gone);
        assert!(settle(&db, false, false).is_empty(), "once");
        assert_eq!(
            settle(&db, true, true),
            [line("own", "modified", None), line(FP_SHARED_WITH_ME, "created", Some(FP_LOG_TOP))]
        );
    }

    /// Another version has the folder, what is in it and what is in a listed folder of it read again, once.
    #[test]
    fn another_version_has_it_read_again_once() {
        let (_dir, db) = open();
        shared_folder(&db, "share", "Notes");
        shared_folder(&db, "closed", "Closed");
        seed(&db, "in", "Shared with me/Notes/a.txt", Some("share"), SHARED, ItemKind::File);
        seed(&db, "never", "Shared with me/Closed/b.txt", Some("closed"), SHARED, ItemKind::File);
        db.set_materialized_containers(&["share".into()]).unwrap();
        settle(&db, true, true);
        let logged = lines(&db, || assert!(db.settle_fp_shared_of(true, "1.0.1").unwrap()));
        assert_eq!(
            logged,
            [
                line(FP_SHARED_WITH_ME, "modified", Some(FP_LOG_TOP)),
                line("share", "modified", None),
                line("closed", "modified", None),
                line("in", "modified", None),
            ]
        );
        assert_eq!(mark(&db).as_deref(), Some("1.0.1"));
        assert!(!db.settle_fp_shared_of(true, "1.0.1").unwrap(), "once");
    }

    #[test]
    fn a_shared_item_on_its_way_out_does_not_keep_the_folder() {
        let (_dir, db) = open();
        shared_folder(&db, "share", "Notes");
        settle(&db, true, true);
        trash(&db, "share");
        assert_eq!(db.fp_shared_top_count().unwrap(), 0);
        assert_eq!(settle(&db, true, true), [line(FP_SHARED_WITH_ME, "deleted", Some(FP_LOG_TOP))]);
        assert_eq!(db.fp_shared().unwrap(), FpShared::Gone);
    }

    #[test]
    fn a_second_shared_item_of_a_name_gets_the_place_beside_it() {
        let (_dir, db) = open();
        shared_folder(&db, "id-1111", "Notes");
        seed(&db, "id-2222", "Shared with me/Report.pdf", None, SHARED, ItemKind::File);
        seed(&db, "own", "Shared with me/Mine", None, OWN, ItemKind::Folder);
        let place = |path: &str, id: &str, is_folder: bool| {
            db.free_shared_place(path.to_string(), id, is_folder).unwrap()
        };
        assert_eq!(place("Shared with me/Notes", "id-3f2a", true), "Shared with me/Notes (3f2a)");
        assert_eq!(place("Shared with me/NOTES", "id-3F2A", true), "Shared with me/NOTES (3f2a)");
        assert_eq!(place("Shared with me/report.PDF", "id-3f2a", false), "Shared with me/report (3f2a).PDF");
        assert_eq!(place("Shared with me/Notes", "id-1111", true), "Shared with me/Notes", "its own place");
        assert_eq!(place("Shared with me/Mine", "id-3f2a", true), "Shared with me/Mine", "no shared item");
        trash(&db, "id-1111");
        assert_eq!(place("Shared with me/Notes", "id-3f2a", true), "Shared with me/Notes", "free again");
    }

    #[test]
    fn an_item_was_shared_only_without_a_row() {
        let (_dir, db) = open();
        shared_folder(&db, "share", "Notes");
        settle(&db, true, true);
        settle(&db, false, true);
        assert!(!db.fp_was_shared("share").unwrap(), "its row is here");
        db.delete_file("share").unwrap();
        assert!(db.fp_was_shared("share").unwrap());
        assert!(!db.fp_was_shared("unknown").unwrap());
    }

    #[test]
    fn the_changed_items_are_named_once_each() {
        let (_dir, db) = open();
        let tip = db.fp_change_tip().unwrap();
        for id in ["b", "a", "b"] {
            db.record_file_change(id, FpChangeKind::Modified, None).unwrap();
        }
        assert_eq!(db.fp_changed_after(tip).unwrap(), ["b", "a"]);
        assert!(db.fp_changed_after(db.fp_change_tip().unwrap()).unwrap().is_empty());
    }
}
