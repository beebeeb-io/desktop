//! Why a file that has something to send is not sent, for the mark it has in Finder.
//! Owns: reading that from the queue. Must not: decide when a change is tried again (`engine_bridge/retry_rule.rs`).

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendTrouble {
    /// There is no room for it in the account.
    NoRoom,
    /// The account takes no changes now.
    Account,
    /// It was given up, or this account may not send it.
    Stopped,
    /// The account does not have it as it is here: the copy on this computer may be the only one.
    OnlyHere,
}

impl SendTrouble {
    /// The word Finder's side reads. Never changed: the extension may be older than the app for a moment.
    pub fn word(self) -> &'static str {
        match self {
            SendTrouble::NoRoom => "no_room",
            SendTrouble::Account => "account",
            SendTrouble::Stopped => "stopped",
            SendTrouble::OnlyHere => "only_here",
        }
    }

    pub(super) fn from_level(level: i64) -> Option<Self> {
        match level {
            3 => Some(SendTrouble::NoRoom),
            2 => Some(SendTrouble::Account),
            1 => Some(SendTrouble::Stopped),
            _ => None,
        }
    }
}

/// Over the uploads of one file: the highest level. A wait for the line, for another upload or for a key is no trouble: it
/// passes by itself.
pub(super) const TROUBLE_LEVEL_SQL: &str = "MAX(CASE WHEN last_error = 'quota_exceeded' OR paused_reason = 'quota' THEN 3
              WHEN last_error = 'account_refused' THEN 2
              WHEN attempts >= max_attempts OR paused_reason = 'permission' THEN 1
              ELSE 0 END)";

/// What the queue says goes first; then whether the account has the file as it is here.
pub(super) fn send_trouble_conn(conn: &Connection, file_id: &str) -> Result<Option<SendTrouble>> {
    let level: Option<i64> = conn
        .prepare_cached(&format!(
            "SELECT {TROUBLE_LEVEL_SQL} FROM operation_queue
             WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file')"
        ))?
        .query_row(params![file_id], |row| row.get(0))?;
    if let Some(trouble) = level.and_then(SendTrouble::from_level) {
        return Ok(Some(trouble));
    }
    Ok(super::only_here::noted_here_conn(conn, file_id)?.then_some(SendTrouble::OnlyHere))
}

/// The file the upload `op_id` is of, with its trouble now: read before the queue row changes, for
/// [`record_changed_trouble_conn`]. `None`: not an upload of a file, or a system without Finder.
pub(super) fn trouble_before_conn(conn: &Connection, op_id: &str) -> Result<Option<(String, Option<SendTrouble>)>> {
    if !cfg!(any(target_os = "macos", test)) {
        return Ok(None);
    }
    let file_id: Option<String> = conn
        .query_row(
            "SELECT file_id FROM operation_queue WHERE op_id = ?1 AND kind IN ('upload_version', 'upload_file')",
            params![op_id],
            |row| row.get(0),
        )
        .optional()?
        .flatten();
    let Some(file_id) = file_id else {
        return Ok(None);
    };
    let trouble = send_trouble_conn(conn, &file_id)?;
    Ok(Some((file_id, trouble)))
}

/// A line in the change log when the file's trouble is another than `before`, in the transaction that changed the queue row.
pub(super) fn record_changed_trouble_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    before: Option<(String, Option<SendTrouble>)>,
) -> Result<()> {
    if let Some((file_id, trouble)) = before
        && send_trouble_conn(conn, &file_id)? != trouble
    {
        record_file_change_conn(conn, &file_id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

impl StateDb {
    /// Why the file `file_id` is not sent; `None` while nothing is wrong.
    pub fn send_trouble(&self, file_id: &str) -> Result<Option<SendTrouble>> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        send_trouble_conn(&conn, file_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "file-1";

    /// A database with one file that is on its way.
    fn with_file(dir: &tempfile::TempDir) -> StateDb {
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&FileEntry {
            file_id: FILE.into(),
            path: "/report.txt".into(),
            status: FileStatus::Uploading,
            size_bytes: 1,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        db
    }

    fn queue(db: &StateDb, op_id: &str, kind: OperationKind, attempts: i64, last_error: Option<&str>) {
        db.enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(FILE.into()),
            parent_id: None,
            target_path: None,
            metadata_json: None,
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts,
            max_attempts: 25,
            next_retry_at: 0,
            last_error: last_error.map(str::to_string),
            backup_source_key: None,
            created_at: 0,
            updated_at: 0,
        })
        .unwrap();
    }

    fn claim(db: &StateDb, op_id: &str) -> String {
        match db.claim_operation(op_id, 1).unwrap() {
            ClaimOutcome::Claimed(claimed) => claimed.claim_id,
            _ => panic!("{op_id} is claimable"),
        }
    }

    #[test]
    fn a_wait_for_the_line_is_no_trouble() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        assert_eq!(db.send_trouble(FILE).unwrap(), None, "nothing queued");
        queue(&db, "u1", OperationKind::UploadVersion, 1, Some(WAITS_FOR_LINE));
        assert_eq!(db.send_trouble(FILE).unwrap(), None);
    }

    #[test]
    fn the_highest_trouble_of_the_uploads_of_a_file_counts() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        queue(&db, "u1", OperationKind::UploadVersion, 25, Some("HTTP 500"));
        assert_eq!(db.send_trouble(FILE).unwrap(), Some(SendTrouble::Stopped), "given up");
        queue(&db, "u2", OperationKind::UploadVersion, 1, Some(WAITS_FOR_SPACE));
        assert_eq!(db.send_trouble(FILE).unwrap(), Some(SendTrouble::NoRoom), "both");
        let listed = db.fp_container_rows(fp_listing::FpContainer::Root).unwrap();
        assert_eq!(listed[0].send_trouble, Some(SendTrouble::NoRoom), "a listing says the same");
    }

    #[test]
    fn no_room_and_a_refusing_account_have_their_own_trouble() {
        for (why, trouble) in [
            (WAITS_FOR_SPACE, SendTrouble::NoRoom),
            (WAITS_FOR_ACCOUNT, SendTrouble::Account),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = with_file(&dir);
            queue(&db, "u1", OperationKind::UploadVersion, 1, Some(why));
            assert_eq!(db.send_trouble(FILE).unwrap(), Some(trouble));
        }
    }

    #[test]
    fn a_file_the_account_does_not_have_has_its_own_trouble_after_that_of_its_upload() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        db.stay_without_the_list(&std::collections::HashSet::new(), &[], true).unwrap();
        assert_eq!(db.send_trouble(FILE).unwrap(), Some(SendTrouble::OnlyHere));
        let listed = db.fp_container_rows(fp_listing::FpContainer::Root).unwrap();
        assert_eq!(listed[0].send_trouble, Some(SendTrouble::OnlyHere), "a listing says the same");
        queue(&db, "u1", OperationKind::UploadVersion, 1, Some(WAITS_FOR_SPACE));
        assert_eq!(db.send_trouble(FILE).unwrap(), Some(SendTrouble::NoRoom));
    }

    #[test]
    fn a_trash_of_the_file_is_not_an_upload() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        queue(&db, "t1", OperationKind::TrashFile, 25, Some(WAITS_FOR_SPACE));
        assert_eq!(db.send_trouble(FILE).unwrap(), None);
    }

    #[test]
    fn the_change_log_gets_a_line_only_when_the_trouble_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        queue(&db, "u1", OperationKind::UploadVersion, 0, None);
        let before = db.fp_change_tip().unwrap();
        for attempts in 1..=2 {
            let claim_id = claim(&db, "u1");
            assert!(
                db.record_attempt_claimed("u1", &claim_id, attempts, 0, Some(WAITS_FOR_SPACE))
                    .unwrap()
            );
            assert_eq!(db.fp_change_tip().unwrap() - before, 1, "after try {attempts}");
        }
        let claim_id = claim(&db, "u1");
        assert!(
            db.record_pause_claimed("u1", &claim_id, OperationPauseReason::Permission, None, 2)
                .unwrap()
        );
        assert_eq!(db.send_trouble(FILE).unwrap(), Some(SendTrouble::Stopped));
        assert_eq!(db.fp_change_tip().unwrap() - before, 2, "a pause with another trouble");
    }

    #[cfg(unix)]
    #[test]
    fn the_item_has_the_word_only_while_something_is_wrong() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_file(&dir);
        let entry = db.get_file(FILE).unwrap().unwrap();
        let fine = crate::ipc_socket::file_entry_payload_for_db(&db, &entry, "root");
        assert_eq!(fine.send_trouble, None);
        assert!(serde_json::to_value(&fine).unwrap().get("send_trouble").is_none());
        let version = fine.metadata_version.unwrap();
        for word in ["no_room:", "account:", "stopped:"] {
            assert!(!version.starts_with(word), "{version}");
        }

        queue(&db, "u1", OperationKind::UploadVersion, 1, Some(WAITS_FOR_SPACE));
        let full = crate::ipc_socket::file_entry_payload_for_db(&db, &entry, "root");
        assert_eq!(full.send_trouble.as_deref(), Some("no_room"));
        assert_eq!(full.metadata_version, Some(format!("no_room:{version}")));
        assert_eq!(full.content_version, fine.content_version, "nothing is fetched again");
    }
}
