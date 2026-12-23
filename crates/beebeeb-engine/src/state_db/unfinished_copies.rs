//! The staged copies whose accept never committed, or whose change left the queue without releasing them: a journal
//! row with `completed = 0` that no queued change, upload session or finalization names. `staged_payload::unfinished`
//! decides which of them can go; one that stays is a change that was never sent, listed with the queue's.

use super::*;
use std::path::PathBuf;

/// A row of `staged_payloads` that is nobody's. A session whose change is gone uploads nothing any more: the next engine
/// start forgets it.
const NOBODYS_SQL: &str = "completed = 0
    AND path NOT IN (SELECT payload_path FROM operation_queue WHERE payload_path IS NOT NULL)
    AND path NOT IN (SELECT payload_path FROM upload_resume WHERE op_id IN (SELECT op_id FROM operation_queue))
    AND path NOT IN (SELECT payload_path FROM upload_finalizations)";

/// What the id of such a copy starts with where it is listed with the queue's changes. The copy's file name follows, so
/// the id can be a file name itself; no queued change has such an id.
const ID_START: &str = "staged-copy-";

/// The key in a moved-aside database that says its unsent changes were kept and told (`crate::moved_aside`).
const KEPT_ASIDE_KEY: &str = "moved_aside_changes_kept";

/// A staged copy that nothing names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnfinishedCopy {
    pub path: String,
    /// The file it was copied from, as the journal has it: a path, or only a label.
    pub source: Option<String>,
}

impl UnfinishedCopy {
    /// Its id beside the queue's changes; `None` for a path without a file name.
    pub fn id(&self) -> Option<String> {
        let name = Path::new(&self.path).file_name()?.to_string_lossy();
        Some(format!("{ID_START}{name}"))
    }

    /// The name a person knows it by: its source's, unless that is a hand-over's own (a fresh id) or only a label.
    pub fn person_name(&self) -> String {
        let source = self.source.as_deref().map(Path::new).filter(|source| source.is_absolute());
        let is_id = |path: &Path| {
            path.file_stem()
                .and_then(|stem| uuid::Uuid::try_parse(&stem.to_string_lossy()).ok())
                .is_some()
        };
        if let Some(name) = source.filter(|source| !is_id(source)).and_then(Path::file_name) {
            return name.to_string_lossy().into_owned();
        }
        let copy = Path::new(&self.path).file_name().unwrap_or_default().to_string_lossy();
        let short: String = copy.chars().take(8).collect();
        match source.and_then(Path::extension) {
            Some(extension) => format!("Unnamed {short}.{}", extension.to_string_lossy()),
            None => format!("Unnamed {short}"),
        }
    }
}

fn unfinished_copies_conn(conn: &Connection) -> Result<Vec<UnfinishedCopy>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT path, source_path FROM staged_payloads WHERE {NOBODYS_SQL} ORDER BY path"
    ))?;
    let rows = stmt.query_map([], |row| {
        Ok(UnfinishedCopy {
            path: row.get(0)?,
            source: row.get(1)?,
        })
    })?;
    rows.collect()
}

impl StateDb {
    /// The staged copies nothing names, by path.
    pub fn unfinished_copies(&self) -> Result<Vec<UnfinishedCopy>> {
        unfinished_copies_conn(&self.0.lock().expect("state_db mutex poisoned"))
    }

    /// Whether the copy at `path` still is one nothing names, nor the sync folder's own place is served from
    /// (`place_writes`): the check right before it is deleted.
    pub fn is_unfinished_unreferenced(&self, path: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM staged_payloads WHERE path = ?1 AND {NOBODYS_SQL}
                                  AND path NOT IN (SELECT payload_path FROM place_writes))"
            ),
            params![path],
            |row| row.get(0),
        )
    }

    /// Delete the journal row of a copy that is gone or was deleted, only while nothing names it
    /// ([`Self::is_unfinished_unreferenced`]). An accept's transaction requires this row, so an accept that committed
    /// first keeps it, and one that comes after finds it gone and writes nothing (`AcceptOutcome::CopyGone`).
    pub fn forget_unfinished_unreferenced(&self, path: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        let deleted = conn.execute(
            &format!(
                "DELETE FROM staged_payloads WHERE path = ?1 AND {NOBODYS_SQL}
                    AND path NOT IN (SELECT payload_path FROM place_writes)"
            ),
            params![path],
        )?;
        Ok(deleted == 1)
    }

    /// [`Self::waiting_rows`] and the staged copies nothing names, in one read.
    pub fn waiting_rows_and_copies(&self) -> Result<(Vec<WaitingRow>, Vec<UnfinishedCopy>)> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;
        let read = (super::signout::waiting_rows_conn(&tx)?, unfinished_copies_conn(&tx)?);
        tx.commit()?;
        Ok(read)
    }

    /// The copy listed as `id` ([`UnfinishedCopy::id`]) as the change it holds; `None` when `id` is no such copy.
    pub(super) fn unfinished_copy_as_operation(&self, id: &str) -> Result<Option<PendingOperation>> {
        if !id.starts_with(ID_START) {
            return Ok(None);
        }
        let copy = self.unfinished_copies()?.into_iter().find(|copy| copy.id().as_deref() == Some(id));
        Ok(copy.map(|copy| PendingOperation {
            op_id: id.to_string(),
            kind: OperationKind::UploadVersion,
            file_id: None,
            parent_id: None,
            target_path: Some(copy.person_name()),
            // The journal does not say that a copy is a sealed document; the copy itself does.
            metadata_json: crate::staged_payload::is_sealed_copy(Path::new(&copy.path))
                .then(|| crate::engine_bridge::sealed_office_metadata().to_string()),
            payload_path: Some(copy.path),
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 0,
            next_retry_at: 0,
            last_error: None,
            backup_source_key: None,
            created_at: 0,
            updated_at: 0,
        }))
    }

    /// The database's own file; `None` for one in memory.
    pub fn file_path(&self) -> Option<PathBuf> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.path().filter(|path| !path.is_empty()).map(PathBuf::from)
    }

    /// In a database moved aside: its unsent changes were kept, and that is recorded for the person.
    pub fn note_changes_kept_aside(&self) -> Result<()> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEPT_ASIDE_KEY],
        )?;
        Ok(())
    }

    /// Whether [`Self::note_changes_kept_aside`] was written here.
    pub fn changes_kept_aside(&self) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
            params![KEPT_ASIDE_KEY],
            |row| row.get(0),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(path: &str, source: Option<&str>) -> UnfinishedCopy {
        UnfinishedCopy {
            path: path.into(),
            source: source.map(str::to_string),
        }
    }

    #[test]
    fn a_copy_is_named_as_its_source_or_by_its_own_id() {
        let root = if cfg!(windows) { r"C:\folder\" } else { "/folder/" };
        let staged = format!("{root}0a1b2c3d-1111-4222-8333-444455556666");
        let named = |source: Option<&str>| copy(&staged, source).person_name();
        assert_eq!(named(Some(&format!("{root}Letter.docx"))), "Letter.docx");
        let handed_over = format!("{root}9f8e7d6c-1111-4222-8333-444455556666");
        assert_eq!(named(Some(&handed_over)), "Unnamed 0a1b2c3d");
        assert_eq!(named(Some(&format!("{handed_over}.txt"))), "Unnamed 0a1b2c3d.txt");
        assert_eq!(named(Some("viewer-edit")), "Unnamed 0a1b2c3d", "a label is no name");
        assert_eq!(named(None), "Unnamed 0a1b2c3d");
    }

    /// The id leads back to the copy, and only while nothing names it.
    #[test]
    fn a_copy_nothing_names_reads_as_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        let path = dir.path().join("a-copy");
        std::fs::write(&path, b"bytes").unwrap();
        let path = path.to_string_lossy().into_owned();
        db.track_staged_payload(&path, None, false).unwrap();
        let id = db.unfinished_copies().unwrap()[0].id().unwrap();
        let change = db.get_operation(&id).unwrap().expect("it is listed");
        assert_eq!(change.payload_path.as_deref(), Some(path.as_str()));
        assert_eq!(change.metadata_json, None);
        assert!(db.is_unfinished_unreferenced(&path).unwrap());
        db.hold_lock_for_test()
            .execute(
                "INSERT INTO operation_queue (op_id, kind, file_id, payload_path)
                 VALUES ('op', 'upload_version', 'f', ?1)",
                params![path],
            )
            .unwrap();
        assert!(db.get_operation(&id).unwrap().is_none());
        assert!(!db.is_unfinished_unreferenced(&path).unwrap());
        assert!(!db.forget_unfinished_unreferenced(&path).unwrap());
    }
}
