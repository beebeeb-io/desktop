//! Win-27: the rows the one-time zero-tail repair looks at, whether it is owed, and the row of a copy it emptied
//! (`windows_cf::repair_zero_tail`).

use super::*;

/// The `sync_state` key that records the repair done for this database.
const ZERO_TAIL_REPAIR_DONE_KEY: &str = "zero_tail_repair_done";

/// A downloaded file the repair looks at: its row is `local` with agreed content, and its size is not a multiple of
/// 4096 (only a partial last page can hold a zero tail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZeroTailCandidate {
    pub file_id: String,
    pub path: String,
    pub size_bytes: i64,
    pub local_hash: String,
}

impl StateDb {
    /// Every row the repair looks at (see [`ZeroTailCandidate`]), in path order.
    pub fn zero_tail_candidates(&self) -> Result<Vec<ZeroTailCandidate>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let mut stmt = conn.prepare(
            "SELECT file_id, path, size_bytes, local_hash FROM files
             WHERE status = 'local' AND item_kind = 'file' AND local_hash IS NOT NULL
               AND size_bytes > 0 AND size_bytes % 4096 != 0
             ORDER BY path",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ZeroTailCandidate {
                file_id: row.get(0)?,
                path: row.get(1)?,
                size_bytes: row.get(2)?,
                local_hash: row.get(3)?,
            })
        })?;
        rows.collect()
    }

    /// Whether the repair still has to run for this database (no pass has finished with nothing left for later).
    pub fn zero_tail_repair_owed(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let done: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
            params![ZERO_TAIL_REPAIR_DONE_KEY],
            |row| row.get(0),
        )?;
        Ok(!done)
    }

    /// Record the repair done: no later start runs it again.
    pub fn set_zero_tail_repair_done(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![ZERO_TAIL_REPAIR_DONE_KEY],
        )?;
        Ok(())
    }

    /// The repair emptied `file_id`'s copy: nothing of it is on disk, so the row is online only, counts no bytes, and
    /// its record of what was fetched goes (the next fetch names one version). Only while the row is still `local`
    /// and no fetch was recorded since `seq_before`; returns whether it was written.
    pub fn record_zero_tail_emptied(&self, file_id: &str, seq_before: i64) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let changed = conn.execute(
            "UPDATE files SET status = 'cloud_only', cache_path = NULL, cache_bytes = 0,
                 local_hash = NULL, fetched_min_version = 0, fetched_hash = NULL
             WHERE file_id = ?1 AND content_seq = ?2 AND status = 'local' AND item_kind = 'file'",
            params![file_id, seq_before],
        )? == 1;
        if changed {
            record_file_change_conn(&conn, file_id, FpChangeKind::Modified, None)?;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(db: &StateDb, id: &str, size: i64, status: FileStatus, hash: Option<&str>) {
        db.upsert_file(&FileEntry {
            file_id: id.into(),
            path: format!("{id}.bin"),
            status,
            size_bytes: size,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        let mut contract = db.get_file_contract_state(id).unwrap().unwrap();
        contract.local_hash = hash.map(str::to_string);
        contract.cache_path = Some(String::new());
        contract.cache_bytes = size;
        db.set_file_contract_state(&contract).unwrap();
    }

    #[test]
    fn win27_the_candidates_are_local_agreed_files_with_a_partial_last_page() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        file(&db, "partial", 5000, FileStatus::Local, Some("h1"));
        file(&db, "aligned", 8192, FileStatus::Local, Some("h2"));
        file(&db, "unknown", 5000, FileStatus::Local, None);
        file(&db, "online", 5000, FileStatus::CloudOnly, Some("h3"));
        file(&db, "uploading", 5000, FileStatus::Uploading, Some("h4"));
        file(&db, "empty", 0, FileStatus::Local, Some("h5"));
        let ids: Vec<String> = db
            .zero_tail_candidates()
            .unwrap()
            .into_iter()
            .map(|c| c.file_id)
            .collect();
        assert_eq!(ids, vec!["partial".to_string()]);
    }

    #[test]
    fn win27_the_repair_is_owed_until_recorded_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        assert!(db.zero_tail_repair_owed().unwrap());
        db.set_zero_tail_repair_done().unwrap();
        assert!(!db.zero_tail_repair_owed().unwrap());
        drop(db);
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        assert!(!db.zero_tail_repair_owed().unwrap(), "it stays done across starts");
    }

    #[test]
    fn win27_an_emptied_copy_is_online_only_unless_its_row_moved() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        file(&db, "a", 5000, FileStatus::Local, Some("h"));
        file(&db, "b", 5000, FileStatus::Local, Some("h"));
        let seq = |id: &str| db.content_seq(id).unwrap().unwrap();
        let (seq_a, seq_b) = (seq("a"), seq("b"));
        db.mark_content_unknown("b").unwrap();
        assert!(db.record_zero_tail_emptied("a", seq_a).unwrap());
        assert!(
            !db.record_zero_tail_emptied("b", seq_b).unwrap(),
            "a fetch recorded since: left alone"
        );
        let a = db.get_file_contract_state("a").unwrap().unwrap();
        assert_eq!(db.get_file("a").unwrap().unwrap().status, FileStatus::CloudOnly);
        assert_eq!((a.local_hash, a.cache_bytes, a.cache_path), (None, 0, None));
        assert_eq!(db.get_file("b").unwrap().unwrap().status, FileStatus::Local);
    }
}
