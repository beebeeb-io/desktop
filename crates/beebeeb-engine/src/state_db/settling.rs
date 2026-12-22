//! A file an app is still writing (a browser's `.crdownload`, an editor's `.swp`) comes as one save after another, and
//! each save is the whole file. Such a save waits in the queue ([`mark`]), and the next one takes the place of one that
//! still waits, so the file is sent once it rests and not once for every piece.
//!
//! - It waits [`SETTLE_SECS`] after the last save, and never longer than [`SETTLE_AT_MOST_SECS`] after the first: a
//!   file that never rests is still sent.
//! - Any other change of the file (a rename to its final name, a move, a trash) ends the wait, so the changes of one
//!   item go in the order they were made ([`end_wait_conn`]).
//! - Nothing is lost: every save is staged and queued as any other, and only a save with later bytes of the same file
//!   replaces one, by the hand-over a parked save has too ([`hand_over_conn`]).
//!
//! Must not: decide which names wait (`engine_bridge/ignored_names.rs`).

use super::*;

pub const SETTLE_SECS: i64 = 60;
pub const SETTLE_AT_MOST_SECS: i64 = 30 * 60;

/// In the op's metadata: when the first of the saves it stands for was queued.
const SINCE_KEY: &str = "settling_since";

/// [`SINCE_KEY`] of an op, or NULL. `json_valid` first: `json_extract` fails on a damaged record.
const SINCE_SQL: &str = "CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.settling_since') END";

/// Make the save with this metadata one that waits.
pub(crate) fn mark(metadata: &mut serde_json::Value, now: i64) {
    metadata[SINCE_KEY] = serde_json::json!(now);
}

/// When the save being accepted is due, and the waiting save of the file it replaces.
pub(super) struct Settled {
    pub(super) due_at: i64,
    pub(super) replaces: Option<Predecessor>,
}

/// Decided before the save's own op is inserted. A save that does not wait ends the wait of the earlier ones. One that
/// does replaces the save it follows while that one waits under the same name in the same folder, and keeps its start.
pub(super) fn settle_conn(
    conn: &Connection,
    accept: &FinderAccept<'_>,
    after_write_id: Option<&str>,
    metadata_json: &mut String,
) -> Result<Settled> {
    let at_once = Settled {
        due_at: accept.now,
        replaces: None,
    };
    let mut metadata: serde_json::Value = serde_json::from_str(metadata_json).unwrap_or_default();
    let Some(mut since) = metadata[SINCE_KEY].as_i64() else {
        end_wait_conn(conn, accept.file_id, accept.now)?;
        return Ok(at_once);
    };
    let mut replaces = None;
    if let Some(write_id) = after_write_id
        && let Some(earlier) = predecessor_conn(conn, write_id)?
        && earlier.origin == Some(WriteOrigin::Minted)
        && !earlier.completed
        && let Some(earlier_since) = waits_since_conn(conn, &earlier.op_id, accept.now)?
        && earlier.parent_id.as_deref() == accept.parent_id
        && earlier.target_path.as_deref().map(path_leaf) == accept.target_path.map(path_leaf)
    {
        since = earlier_since;
        metadata[SINCE_KEY] = serde_json::json!(since);
        *metadata_json = metadata.to_string();
        replaces = Some(earlier);
    } else {
        end_wait_conn(conn, accept.file_id, accept.now)?;
    }
    Ok(Settled {
        due_at: (accept.now + SETTLE_SECS).min(since + SETTLE_AT_MOST_SECS),
        replaces,
    })
}

/// The start of the wait of an op that still waits: not due yet, never tried, not being sent.
fn waits_since_conn(conn: &Connection, op_id: &str, now: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {SINCE_SQL} FROM operation_queue
                 WHERE op_id = ?1 AND next_retry_at > ?2 AND attempts = 0 AND claim_id IS NULL AND paused_reason IS NULL"
            ),
            params![op_id, now],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten())
}

/// The waiting saves of `file_id` are due now.
pub(super) fn end_wait_conn(conn: &Connection, file_id: &str, now: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE operation_queue SET next_retry_at = ?2
             WHERE file_id = ?1 AND next_retry_at > ?2 AND attempts = 0 AND {SINCE_SQL} IS NOT NULL"
        ),
        params![file_id, now],
    )?;
    Ok(())
}

/// Every waiting save is due now: a trash of a folder must not overtake a save in it.
fn end_every_wait_conn(conn: &Connection, now: i64) -> Result<()> {
    conn.execute(
        &format!(
            "UPDATE operation_queue SET next_retry_at = ?1
             WHERE next_retry_at > ?1 AND attempts = 0 AND {SINCE_SQL} IS NOT NULL"
        ),
        params![now],
    )?;
    Ok(())
}

/// `op` was queued: the waits it ends.
pub(super) fn end_waits_for_op_conn(conn: &Connection, op: &PendingOperation) -> Result<()> {
    match (&op.kind, op.file_id.as_deref()) {
        (OperationKind::HydrateFile | OperationKind::PinTree, _) | (_, None) => Ok(()),
        (OperationKind::TrashFile, _) => end_every_wait_conn(conn, now_secs()),
        (_, Some(file_id)) => end_wait_conn(conn, file_id, now_secs()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAME: &str = "Film.zip.crdownload";

    fn db() -> (tempfile::TempDir, StateDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        (dir, db)
    }

    /// One save of the file `f` at `now`: a create without `base`. `waits`: under an unfinished name.
    fn save(db: &StateDb, op_id: &str, name: &str, base: Option<&str>, now: i64, waits: bool) -> (String, Vec<String>) {
        let payload_path = format!("/staged/{op_id}");
        db.track_staged_payload(&payload_path, None, false).unwrap();
        let row = FileEntry {
            file_id: "f".into(),
            path: name.into(),
            status: FileStatus::Uploading,
            size_bytes: 1,
            modified_at: now,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        let mut metadata = serde_json::json!({ "operation": if base.is_some() { "upload_version" } else { "create_file" } });
        if waits {
            mark(&mut metadata, now);
        }
        let (outcome, replaced) = db
            .accept_finder_write_superseding(
                &FinderAccept {
                    retire_parked: None,
                    op_id,
                    file_id: "f",
                    kind: match base {
                        Some(_) => FinderAcceptKind::Modify { incoming_base: base },
                        None => FinderAcceptKind::Create { row: &row },
                    },
                    parent_id: None,
                    target_path: Some(name),
                    metadata_json: &metadata.to_string(),
                    payload_path: &payload_path,
                    size_bytes: now,
                    modified_at: now,
                    backup_source_key: None,
                    now,
                },
                &|_, _| Vec::new(),
                &crate::write_token::ChainAfter::Any,
                None,
            )
            .unwrap();
        match outcome {
            AcceptOutcome::Queued { token, .. } => (token, replaced),
            other => panic!("the save is queued: {other:?}"),
        }
    }

    fn ops(db: &StateDb) -> Vec<PendingOperation> {
        db.list_operations_for_file("f").unwrap()
    }

    fn due(db: &StateDb, now: i64) -> Vec<String> {
        db.list_due_operations(now).unwrap().into_iter().map(|op| op.op_id).collect()
    }

    fn change(db: &StateDb, op_id: &str, kind: OperationKind, file_id: &str) {
        let now = now_secs();
        db.enqueue_operation(&PendingOperation {
            op_id: op_id.into(),
            kind,
            file_id: Some(file_id.into()),
            parent_id: None,
            target_path: None,
            metadata_json: Some("{}".into()),
            payload_path: None,
            base_version: None,
            base_object_version_id: None,
            attempts: 0,
            max_attempts: 25,
            next_retry_at: now,
            last_error: None,
            backup_source_key: None,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
    }

    /// A download written for ten minutes: one create in the queue, with the last bytes, due once it rests.
    #[test]
    fn a_file_still_being_written_is_one_waiting_create_with_the_last_bytes() {
        let (_dir, db) = db();
        let (mut token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        for n in 1..=60 {
            let now = 1_000 + n * 10;
            let (next, replaced) = save(&db, &format!("op-{n}"), NAME, Some(&token), now, true);
            assert_eq!(replaced, vec![format!("/staged/op-{}", n - 1)], "the earlier copy is released");
            assert!(due(&db, now).is_empty(), "nothing is sent while it is written");
            token = next;
        }
        let queued = ops(&db);
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].payload_path.as_deref(), Some("/staged/op-60"));
        let metadata: serde_json::Value = serde_json::from_str(queued[0].metadata_json.as_deref().unwrap()).unwrap();
        assert_eq!(metadata["operation"], "create_file", "still the create of the file");
        assert!(due(&db, 1_600 + SETTLE_SECS - 1).is_empty());
        assert_eq!(due(&db, 1_600 + SETTLE_SECS), vec!["op-60"]);
        assert!(matches!(
            db.claim_operation("op-60", 1_600 + SETTLE_SECS).unwrap(),
            ClaimOutcome::Claimed(_)
        ));
    }

    #[test]
    fn a_file_that_never_rests_is_still_sent() {
        let (_dir, db) = db();
        let (mut token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        let mut now = 1_000;
        let mut n = 0;
        while due(&db, now).is_empty() {
            now += 30;
            n += 1;
            assert!(now <= 1_000 + SETTLE_AT_MOST_SECS + 30, "sent in time");
            token = save(&db, &format!("op-{n}"), NAME, Some(&token), now, true).0;
        }
        // The one that is due keeps its place; the next save waits behind it.
        let first = due(&db, now);
        save(&db, "op-next", NAME, Some(&token), now, true);
        assert_eq!(due(&db, now), first);
        assert_eq!(ops(&db).len(), 2);
    }

    #[test]
    fn a_rename_or_a_trash_ends_the_wait_and_goes_after_the_save() {
        for kind in [OperationKind::RenameFile, OperationKind::TrashFile] {
            let (_dir, db) = db();
            save(&db, "op-0", NAME, None, now_secs(), true);
            assert!(due(&db, now_secs()).is_empty(), "it waits");
            change(&db, "op-1", kind, "f");
            assert_eq!(due(&db, now_secs()), vec!["op-0", "op-1"], "in the order they were made");
        }
    }

    #[test]
    fn a_trash_of_its_folder_ends_the_wait_and_a_download_of_it_does_not() {
        let (_dir, db) = db();
        save(&db, "op-0", NAME, None, now_secs(), true);
        change(&db, "op-1", OperationKind::HydrateFile, "f");
        assert_eq!(due(&db, now_secs()), vec!["op-1"]);
        change(&db, "op-2", OperationKind::TrashFile, "its-folder");
        assert_eq!(due(&db, now_secs()), vec!["op-0", "op-1", "op-2"]);
    }

    /// The last bytes and the final name in one save: it goes after the one that waited, and neither is lost.
    #[test]
    fn a_save_under_the_final_name_ends_the_wait_and_replaces_nothing() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        let (_, replaced) = save(&db, "op-1", "Film.zip", Some(&token), 1_010, false);
        assert!(replaced.is_empty());
        assert_eq!(due(&db, 1_010), vec!["op-0", "op-1"]);
        assert_eq!(db.get_file("f").unwrap().unwrap().path, "Film.zip");
    }

    /// A save that is being sent is never replaced.
    #[test]
    fn a_save_being_sent_is_not_replaced() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        let now = 1_000 + SETTLE_SECS;
        assert!(matches!(db.claim_operation("op-0", now).unwrap(), ClaimOutcome::Claimed(_)));
        assert!(save(&db, "op-1", NAME, Some(&token), now, true).1.is_empty());
        assert_eq!(ops(&db).len(), 2);
    }

    #[test]
    fn an_ordinary_save_is_due_at_once_and_replaces_nothing() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", "a.txt", None, 1_000, false);
        assert!(save(&db, "op-1", "a.txt", Some(&token), 1_000, false).1.is_empty());
        assert_eq!(due(&db, 1_000), vec!["op-0", "op-1"]);
    }
}
