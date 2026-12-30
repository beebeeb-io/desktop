//! A file an app is still writing (a browser's `.crdownload`, an app's `.tmp`) comes as one save after another, and
//! each save is the whole file. Such a save waits in the queue ([`mark`]), and the next one takes the place of one that
//! still waits, so the file is sent once it rests and not once for every piece.
//!
//! - It waits [`SETTLE_SECS`] after the last save, and never longer than [`SETTLE_AT_MOST_SECS`] after the first: a
//!   file that never rests is still sent. That is the limit of a new file; once the account has a save of it, the next
//!   ones wait [`SETTLE_AGAIN_AT_MOST_SECS`] at most.
//! - A save that was tried and waits for space or the connection is replaced too, and the new one keeps its next try. Not
//!   one that is due, is being sent or has an upload session: those go first.
//! - Any other change of the file (a rename to its final name, a move, a trash) ends the wait, so the changes of one
//!   item go in the order they were made ([`end_wait_conn`]). So does the trash of a folder the file is in or was moved
//!   out of; the trash of anything else does not.
//! - Nothing is lost: every save is staged and queued as any other, and only a save with later bytes of the same file
//!   replaces one, by the hand-over a parked save has too ([`hand_over_conn`]), in the transaction that queues it. The
//!   wait is in the queue itself, so a stop keeps it.
//!
//! A Mac only: elsewhere such a name is not sent, and nothing here changes the queue.
//! Must not: decide which names wait (`engine_bridge/ignored_names.rs`).

use super::*;

pub const SETTLE_SECS: i64 = 60;
pub const SETTLE_AT_MOST_SECS: i64 = 30 * 60;
/// The account has an earlier save of this file: how long the next ones wait at most.
pub const SETTLE_AGAIN_AT_MOST_SECS: i64 = 4 * 60 * 60;

/// In the op's metadata: when the first of the saves it stands for was queued.
const SINCE_KEY: &str = "settling_since";

/// [`SINCE_KEY`] of an op, or NULL. `json_valid` first: `json_extract` fails on a damaged record. The index
/// `idx_operation_queue_settling` holds the ops that have one.
pub(super) const SINCE_SQL: &str =
    "CASE WHEN json_valid(metadata_json) THEN json_extract(metadata_json, '$.settling_since') END";

/// Whether saves wait here.
const WAITS_HERE: bool = cfg!(any(target_os = "macos", test));

/// Make the save with this metadata one that waits.
pub(crate) fn mark(metadata: &mut serde_json::Value, now: i64) {
    metadata[SINCE_KEY] = serde_json::json!(now);
}

/// When the save being accepted is due, and the unsent save of the file it replaces.
pub(super) struct Settled {
    pub(super) due_at: i64,
    replaces: Option<(Predecessor, Unsent)>,
}

/// A save of an unfinished file that nothing was sent of.
struct Unsent {
    rowid: i64,
    since: i64,
    attempts: i64,
    next_retry_at: i64,
    last_error: Option<String>,
}

/// Decided before the save's own op is inserted. A save that does not wait ends the wait of the earlier ones. One that
/// does replaces the save it follows ([`replaceable_conn`]) and keeps its start.
pub(super) fn settle_conn(
    conn: &Connection,
    accept: &FinderAccept<'_>,
    after_write_id: Option<&str>,
    metadata_json: &mut String,
) -> Result<Settled> {
    if !WAITS_HERE {
        return Ok(Settled {
            due_at: accept.now,
            replaces: None,
        });
    }
    let mut metadata: serde_json::Value = serde_json::from_str(metadata_json).unwrap_or_default();
    // Never later than now, also when the clock was set back.
    let own_since = metadata[SINCE_KEY].as_i64().map(|since| since.min(accept.now));
    let replaces = replaceable_conn(conn, accept, after_write_id)?;
    let Some((earlier, unsent)) = &replaces else {
        end_wait_conn(conn, accept.file_id, accept.now)?;
        return Ok(Settled {
            due_at: own_since.map_or(accept.now, |_| accept.now + SETTLE_SECS),
            replaces,
        });
    };
    let since = unsent.since.min(accept.now);
    if own_since.is_some() {
        metadata[SINCE_KEY] = serde_json::json!(since);
    }
    // The move this save sends on is the earlier one's, and so is what is said about it.
    let before: serde_json::Value =
        earlier.metadata_json.as_deref().and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_default();
    if metadata["parent_changed"] == true && metadata["owner_only"].is_null() && !before["owner_only"].is_null() {
        for field in ["owner_only", "owner_only_in"] {
            metadata[field] = before[field].clone();
        }
    }
    *metadata_json = metadata.to_string();
    let at_most = if before["operation"] == "create_file" {
        SETTLE_AT_MOST_SECS
    } else {
        SETTLE_AGAIN_AT_MOST_SECS
    };
    Ok(Settled {
        due_at: match own_since {
            _ if unsent.attempts > 0 => unsent.next_retry_at,
            Some(_) => (accept.now + SETTLE_SECS).min(since + at_most),
            None => accept.now,
        },
        replaces,
    })
}

/// The save of an unfinished file this one follows, when this one can take its place: nothing of it was sent, it is not
/// due, it is the last change of the file, and this one is for the same folder.
fn replaceable_conn(
    conn: &Connection,
    accept: &FinderAccept<'_>,
    after_write_id: Option<&str>,
) -> Result<Option<(Predecessor, Unsent)>> {
    let Some(write_id) = after_write_id else {
        return Ok(None);
    };
    let Some(earlier) = predecessor_conn(conn, write_id)? else {
        return Ok(None);
    };
    if earlier.origin != Some(WriteOrigin::Minted) || earlier.parent_id.as_deref() != accept.parent_id {
        return Ok(None);
    }
    Ok(unsent_conn(conn, &earlier.op_id, accept.now)?.map(|unsent| (earlier, unsent)))
}

fn unsent_conn(conn: &Connection, op_id: &str, now: i64) -> Result<Option<Unsent>> {
    conn.query_row(
        &format!(
            "SELECT q.rowid, {SINCE_SQL}, q.attempts, q.next_retry_at, q.last_error FROM operation_queue AS q
             WHERE q.op_id = ?1 AND q.next_retry_at > ?2 AND {SINCE_SQL} IS NOT NULL
               AND q.attempts < q.max_attempts AND q.claim_id IS NULL AND q.paused_reason IS NULL
               AND NOT EXISTS (SELECT 1 FROM upload_resume AS r WHERE r.op_id = q.op_id)
               AND NOT EXISTS (SELECT 1 FROM operation_queue AS later
                                WHERE later.file_id = q.file_id AND later.rowid > q.rowid
                                  AND later.kind NOT IN ('hydrate_file', 'pin_tree'))"
        ),
        params![op_id, now],
        |row| {
            Ok(Unsent {
                rowid: row.get(0)?,
                since: row.get(1)?,
                attempts: row.get(2)?,
                next_retry_at: row.get(3)?,
                last_error: row.get(4)?,
            })
        },
    )
    .optional()
}

/// The save just inserted has the earlier one's bytes and what was written since: it takes that one's role, and its place
/// in the queue, so what waits for the earlier one waits for this one. A new file is made under the name it has now.
/// Returns the staged copy to unlink after the commit.
pub(super) fn take_the_place_conn(
    conn: &Connection,
    op_id: &str,
    write_id: &str,
    settled: Settled,
) -> Result<Option<String>> {
    let Some((earlier, unsent)) = settled.replaces else {
        return Ok(None);
    };
    let op = conn.query_row(
        &format!("SELECT {PENDING_OPERATION_COLUMNS} FROM operation_queue WHERE op_id = ?1"),
        params![op_id],
        pending_operation_from_row,
    )?;
    hand_over_conn(conn, op_id, write_id, &op, &earlier)?;
    conn.execute(
        "UPDATE operation_queue
            SET rowid = ?2, attempts = ?3, last_error = CASE WHEN ?3 > 0 THEN ?4 ELSE last_error END, target_path = ?5
          WHERE op_id = ?1",
        params![op_id, unsent.rowid, unsent.attempts, unsent.last_error, op.target_path],
    )?;
    Ok(earlier.payload_path)
}

/// The waiting saves of `file_id` are due now.
fn end_wait_conn(conn: &Connection, file_id: &str, now: i64) -> Result<()> {
    conn.prepare_cached(&end_wait_sql())?.execute(params![file_id, now])?;
    Ok(())
}

fn end_wait_sql() -> String {
    format!(
        "UPDATE operation_queue SET next_retry_at = ?2
          WHERE file_id = ?1 AND next_retry_at > ?2 AND attempts = 0 AND {SINCE_SQL} IS NOT NULL"
    )
}

/// The trash of `item_id` must not overtake a waiting save of it, of a file in it, or one that moves its file out of it:
/// those are due now. By the index of the waiting saves alone; from each of them up by primary key.
fn end_waits_inside_conn(conn: &Connection, item_id: &str, now: i64) -> Result<()> {
    conn.prepare_cached(&end_waits_inside_sql())?.execute(params![item_id, now])?;
    Ok(())
}

fn end_waits_inside_sql() -> String {
    format!(
        "UPDATE operation_queue AS q INDEXED BY idx_operation_queue_settling SET next_retry_at = ?2
          WHERE q.next_retry_at > ?2 AND {SINCE_SQL} IS NOT NULL AND q.attempts = 0
            AND (q.file_id = ?1 OR EXISTS (
                WITH RECURSIVE above(id) AS (
                    SELECT f.parent_id FROM files AS f WHERE f.file_id = q.file_id
                    UNION
                    SELECT json_extract(q.metadata_json, '$.vacated_parent_id')
                    UNION
                    SELECT f.parent_id FROM above CROSS JOIN files AS f ON f.file_id = above.id)
                SELECT 1 FROM above WHERE above.id = ?1))"
    )
}

/// `op` was queued: the waits it ends.
pub(super) fn end_waits_for_op_conn(conn: &Connection, op: &PendingOperation) -> Result<()> {
    match (&op.kind, op.file_id.as_deref()) {
        _ if !WAITS_HERE => Ok(()),
        (OperationKind::HydrateFile | OperationKind::PinTree, _) | (_, None) => Ok(()),
        (OperationKind::TrashFile, Some(item_id)) => end_waits_inside_conn(conn, item_id, now_secs()),
        (_, Some(file_id)) => end_wait_conn(conn, file_id, now_secs()),
    }
}

/// At the engine's start: a clock that was set back leaves no save waiting longer than a new one would.
pub(super) fn shorten_waits_conn(conn: &Connection, now: i64) -> Result<usize> {
    if !WAITS_HERE {
        return Ok(0);
    }
    conn.execute(
        &format!(
            "UPDATE operation_queue INDEXED BY idx_operation_queue_settling SET next_retry_at = ?1
              WHERE next_retry_at > ?1 AND {SINCE_SQL} IS NOT NULL AND attempts = 0"
        ),
        params![now + SETTLE_SECS],
    )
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
    fn once_the_file_is_sent_its_later_saves_wait_longer() {
        let (_dir, db) = db();
        let (mut token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        let start = 1_000 + SETTLE_SECS;
        assert_eq!(due(&db, start), vec!["op-0"], "the create is due");
        token = save(&db, "op-1", NAME, Some(&token), start, true).0;
        let ends = start + SETTLE_AGAIN_AT_MOST_SECS;
        let (mut now, mut n) = (start, 1);
        while now + 50 < ends {
            now += 50;
            n += 1;
            let (next, replaced) = save(&db, &format!("op-{n}"), NAME, Some(&token), now, true);
            assert_eq!(replaced, vec![format!("/staged/op-{}", n - 1)], "one save waits, the last");
            assert_eq!(due(&db, now), vec!["op-0"]);
            token = next;
        }
        assert_eq!(ops(&db).len(), 2);
        assert_eq!(due(&db, ends - 1), vec!["op-0"]);
        let mut both = due(&db, ends);
        both.sort();
        let mut expected = vec!["op-0".to_string(), format!("op-{n}")];
        expected.sort();
        assert_eq!(both, expected, "the last save is due too");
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

    fn sql(db: &StateDb, sql: &str) {
        assert_eq!(db.0.lock().unwrap().execute(sql, []).unwrap(), 1, "{sql}");
    }

    /// The ops in the order of the queue.
    fn places(db: &StateDb) -> Vec<String> {
        let conn = db.0.lock().unwrap();
        let mut stmt = conn.prepare("SELECT op_id FROM operation_queue ORDER BY rowid").unwrap();
        stmt.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    }

    #[test]
    fn a_trash_of_a_folder_above_it_ends_the_wait_and_a_download_or_another_trash_does_not() {
        let (_dir, db) = db();
        save(&db, "op-0", NAME, None, now_secs(), true);
        sql(&db, "INSERT INTO files(file_id, path, parent_id, item_kind) VALUES('inner', 'Top/Inner', 'top', 'folder')");
        sql(&db, "UPDATE files SET parent_id = 'inner' WHERE file_id = 'f'");
        change(&db, "op-1", OperationKind::HydrateFile, "f");
        change(&db, "op-2", OperationKind::TrashFile, "another-folder");
        assert_eq!(due(&db, now_secs()), vec!["op-1", "op-2"]);
        change(&db, "op-3", OperationKind::TrashFile, "top");
        assert_eq!(due(&db, now_secs()), vec!["op-0", "op-1", "op-2", "op-3"]);
    }

    /// The trash waits for the save, which takes the file out of the folder; the save does not make it wait longer.
    #[test]
    fn a_trash_of_the_folder_a_waiting_save_left_ends_the_wait() {
        let (_dir, db) = db();
        save(&db, "op-0", NAME, None, now_secs(), true);
        sql(&db, "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_parent_id', 'left')");
        change(&db, "op-1", OperationKind::TrashFile, "left");
        assert_eq!(due(&db, now_secs()), vec!["op-0", "op-1"]);
    }

    /// No room in the account: the later save is tried when the earlier one would have been, in its place in the queue.
    #[test]
    fn a_save_that_was_refused_for_space_is_replaced_and_its_next_try_stays() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        change(&db, "op-1", OperationKind::TrashFile, "another-folder");
        db.record_operation_attempt("op-0", 3, 2_000, Some(crate::state_db::WAITS_FOR_SPACE)).unwrap();
        let (_, replaced) = save(&db, "op-2", NAME, Some(&token), 1_500, true);
        assert_eq!(replaced, vec!["/staged/op-0"]);
        assert_eq!(places(&db), vec!["op-2", "op-1"]);
        let op = ops(&db).remove(0);
        assert_eq!((op.attempts, op.next_retry_at), (3, 2_000));
        assert_eq!(op.last_error.as_deref(), Some(crate::state_db::WAITS_FOR_SPACE));
        assert_eq!(op.payload_path.as_deref(), Some("/staged/op-2"));
    }

    /// Part of it is on the server: it goes first, and the later save waits behind it.
    #[test]
    fn a_save_with_an_upload_session_is_not_replaced() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        db.put_upload_resume(&UploadResume {
            op_id: "op-0".into(),
            payload_path: "/staged/op-0".into(),
            payload_size: 1,
            payload_mtime_ns: 1,
            upload_session_id: "session".into(),
            server_file_id: "f".into(),
            object_version_id: "object".into(),
            chunk_size_bytes: 1,
            chunk_count: 1,
            acked_chunks: 0,
            metadata_applied: true,
            is_create: true,
            self_minted: false,
            direct: false,
            completed_version: None,
            completed_object_version_id: None,
            completed_mime_type: None,
        })
        .unwrap();
        db.record_operation_attempt("op-0", 1, 2_000, Some("no connection")).unwrap();
        assert!(save(&db, "op-1", NAME, Some(&token), 1_500, true).1.is_empty());
        assert_eq!(places(&db), vec!["op-0", "op-1"]);
    }

    /// A file the account has: the finished file takes the place of the half-written one, which is never sent.
    #[test]
    fn the_finished_file_replaces_a_waiting_edit_and_is_due_at_once() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        sql(&db, "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.operation', 'upload_version')");
        let (_, replaced) = save(&db, "op-1", "Film.zip", Some(&token), 1_010, false);
        assert_eq!(replaced, vec!["/staged/op-0"]);
        assert_eq!(due(&db, 1_010), vec!["op-1"]);
        assert_eq!(ops(&db)[0].target_path.as_deref(), Some("Film.zip"));
    }

    /// The database is read again after a stop: the wait and the save are both still there.
    #[test]
    fn a_stop_keeps_the_wait_and_a_clock_set_back_does_not_make_it_longer() {
        let (dir, db) = db();
        let now = now_secs();
        save(&db, "op-0", NAME, None, now, true);
        drop(db);
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.engine_start_repair().unwrap();
        assert!(due(&db, now).is_empty());
        assert_eq!(due(&db, now + SETTLE_SECS), vec!["op-0"]);
        sql(&db, "UPDATE operation_queue SET next_retry_at = next_retry_at + 86400");
        db.engine_start_repair().unwrap();
        assert_eq!(due(&db, now_secs() + SETTLE_SECS), vec!["op-0"]);
    }

    #[test]
    fn a_queued_change_reads_only_the_waiting_saves() {
        let (_dir, db) = db();
        let conn = db.0.lock().unwrap();
        for (sql, index) in [
            (end_wait_sql(), "idx_operation_queue_file_id (file_id=?)"),
            (end_waits_inside_sql(), "idx_operation_queue_settling (next_retry_at>?)"),
        ] {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let steps = stmt.query_map(params!["x", 1], |row| row.get::<_, String>(3)).unwrap();
            let plan = steps.map(Result::unwrap).collect::<Vec<_>>().join("\n");
            assert!(plan.contains(index), "{plan}");
            assert!(!plan.contains("SCAN operation_queue") && !plan.contains("SCAN f"), "{plan}");
        }
    }

    /// The last bytes and the final name of a new file in one save: one create, under that name.
    #[test]
    fn a_new_files_save_under_its_final_name_is_its_create() {
        let (_dir, db) = db();
        let (token, _) = save(&db, "op-0", NAME, None, 1_000, true);
        let (_, replaced) = save(&db, "op-1", "Film.zip", Some(&token), 1_010, false);
        assert_eq!(replaced, vec!["/staged/op-0"]);
        assert_eq!(due(&db, 1_010), vec!["op-1"]);
        let op = ops(&db).remove(0);
        assert_eq!(op.target_path.as_deref(), Some("Film.zip"));
        let metadata: serde_json::Value = serde_json::from_str(op.metadata_json.as_deref().unwrap()).unwrap();
        assert_eq!(metadata["operation"], "create_file");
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
