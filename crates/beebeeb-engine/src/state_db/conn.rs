//! `conn` items split out of `state_db.rs`.

use super::*;

/// [`StateDb::upsert_file`] on an open connection or transaction.
pub(super) fn upsert_file_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, e: &FileEntry) -> Result<()> {
    // Task 1697: capture the OLD row before the upsert so the change log
    // can (a) tell created from modified, (b) skip no-op re-upserts — the
    // metadata sweeps re-upsert every row every tick, and recording every
    // one would advance the anchor with no real change — and (c) carry
    // the old parent for reparent detection.
    type Old = (String, String, i64, i64, i64, Option<String>, bool);
    let old: Option<Old> = conn
        .prepare_cached(
            "SELECT path, status, size_bytes, modified_at, remote_updated_at, parent_id, content_hash IS ?2
             FROM files WHERE file_id = ?1",
        )?
        .query_row(
            params![e.file_id, e.content_hash],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let changed = match &old {
        None => true,
        Some((path, status, size, modified_at, remote_updated_at, ..)) => {
            path != &e.path
                || status != e.status.as_str()
                || *size != e.size_bytes
                || *modified_at != e.modified_at
                || *remote_updated_at != e.remote_updated_at
        }
    };
    // A full list names every row of the account again: one that says what is here already writes nothing, or each of
    // them would go to the disk with its entry in every index.
    if !changed && matches!(&old, Some((.., true))) {
        return Ok(());
    }
    conn.prepare_cached(
        "INSERT INTO files (file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(file_id) DO UPDATE SET
           path=excluded.path, status=excluded.status,
           size_bytes=excluded.size_bytes, modified_at=excluded.modified_at,
           content_hash=excluded.content_hash,
           remote_updated_at=excluded.remote_updated_at",
    )?
    .execute(params![
            e.file_id,
            e.path,
            e.status.as_str(),
            e.size_bytes,
            e.modified_at,
            e.content_hash,
            e.remote_updated_at
        ])?;
    // Task 2523: a queued hydrate writes where the file is now, never at the place it left (a pull's
    // remote rename or move, a parent folder's, a shared row's), as `enqueue_local_rename` does for a local rename.
    if let Some((old_path, ..)) = &old
        && old_path != &e.path
    {
        conn.prepare_cached(
            "UPDATE operation_queue SET target_path = ?2
             WHERE file_id = ?1 AND kind = 'hydrate_file' AND target_path IS NOT NULL AND target_path != ?2",
        )?
        .execute(params![e.file_id, e.path])?;
    }
    if changed {
        // A path change is a rename OR a move; Reparented carries the old
        // parent so the materialized-set filter can test old-OR-new
        // (Apple's Replicated contract). Created/Modified need no old
        // parent.
        let (kind, old_parent): (FpChangeKind, Option<String>) = match &old {
            None => (FpChangeKind::Created, None),
            Some((old_path, _, _, _, _, old_parent, _)) => {
                if old_path != &e.path {
                    (FpChangeKind::Reparented, old_parent.clone())
                } else {
                    (FpChangeKind::Modified, None)
                }
            }
        };
        record_file_change_conn(conn, &e.file_id, kind, old_parent)?;
    }
    Ok(())
}

/// [`StateDb::get_file`] on an open connection or transaction.
pub(super) fn get_file_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    file_id: &str,
) -> Result<Option<FileEntry>> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_id, path, status, size_bytes, modified_at, content_hash, remote_updated_at,
                parent_id, item_kind
         FROM files WHERE file_id = ?1",
    )?;
    let mut rows = stmt.query(params![file_id])?;
    if let Some(row) = rows.next()? {
        Ok(Some(FileEntry {
            file_id: row.get(0)?,
            path: row.get(1)?,
            status: FileStatus::from_str(&row.get::<_, String>(2)?),
            size_bytes: row.get(3)?,
            modified_at: row.get(4)?,
            content_hash: row.get(5)?,
            remote_updated_at: row.get(6)?,
            parent_id: row.get(7)?,
            item_kind: ItemKind::from_str(&row.get::<_, String>(8)?),
        }))
    } else {
        Ok(None)
    }
}

/// A local content write is queued: the row is `Uploading` and describes
/// the bytes the write holds (`size_bytes`, `modified_at`). Path, content
/// hash and the remote stamp are left alone, so the content version does
/// not move until the upload lands. A missing row is left missing.
pub(super) fn record_local_write_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    file_id: &str,
    size_bytes: i64,
    modified_at: i64,
) -> Result<()> {
    let old: Option<(String, i64, i64)> = conn
        .query_row(
            "SELECT status, size_bytes, modified_at FROM files WHERE file_id = ?1",
            params![file_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((status, old_size, old_modified_at)) = old else {
        return Ok(());
    };
    conn.execute(
        "UPDATE files SET status = ?1, size_bytes = ?2, modified_at = ?3 WHERE file_id = ?4",
        params![FileStatus::Uploading.as_str(), size_bytes, modified_at, file_id],
    )?;
    if status != FileStatus::Uploading.as_str() || old_size != size_bytes || old_modified_at != modified_at {
        record_file_change_conn(conn, file_id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// Spec §7.2 (final review): the full relative path of the item `name` under `parent_id`, as a
/// snapshot writes it: the parent row's path, `/`, the name. The name alone at the root, and
/// when the parent row is unknown or has no path. Where an item is listed is decided by its
/// parent alone; the path carries its name, and its folders for the readers that use them.
pub(super) fn relative_path_under_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    parent_id: Option<&str>,
    name: &str,
) -> Result<String> {
    let name = path_leaf(name);
    let parent_path: Option<String> = match parent_id {
        Some(parent_id) => conn
            .query_row("SELECT path FROM files WHERE file_id = ?1", params![parent_id], |row| {
                row.get(0)
            })
            .optional()?,
        None => None,
    };
    Ok(match parent_path.as_deref().map(|path| path.trim_matches('/')) {
        Some(parent_path) if !parent_path.is_empty() => format!("{parent_path}/{name}"),
        _ => name.to_string(),
    })
}

/// Spec §7.2 (final review): `file_id` has a queued or parked File Provider write (an upload
/// with a write id). The path sweeps never delete such a row.
pub(super) fn has_finder_write_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, file_id: &str) -> Result<bool> {
    conn.prepare_cached(
        "SELECT EXISTS(SELECT 1 FROM operation_queue
                        WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file'))",
    )?
    .query_row(params![file_id], |row| row.get(0))
}

/// Whether a sign-out closed Finder accepts, read inside the caller's transaction (spec 2026-10-10 §15 question 3).
pub(super) fn finder_accepts_closed_conn(conn: &Connection) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
        params![FINDER_ACCEPTS_CLOSED_KEY],
        |row| row.get(0),
    )
}

/// [`StateDb::enqueue_operation`]'s insert on an open connection or transaction: a new op, or an op with the same id
/// replaced.
/// Queue `op`, or replace the op with its id. Task 2267 (self-review F3): an op acting on an item whose changes are held
/// for the person's decision (`found_while_paused`: the item itself, or the folder it is in) is held with them, and a
/// held op queued again stays held, so nothing of that item is sent before the person decides.
pub(super) fn insert_operation_conn(conn: &Connection, op: &PendingOperation) -> Result<()> {
    conn.execute(
        "INSERT INTO operation_queue (
                op_id, kind, file_id, parent_id, target_path, metadata_json, payload_path,
                base_version, base_object_version_id, attempts, max_attempts, next_retry_at,
                last_error, last_error_class, paused_reason, backup_source_key, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL,
                CASE WHEN EXISTS (SELECT 1 FROM operation_queue held
                                  WHERE held.paused_reason = ?17 AND held.file_id IN (?3, ?4))
                     THEN ?17 END,
                ?14, ?15, ?16)
             ON CONFLICT(op_id) DO UPDATE SET
                kind = excluded.kind,
                file_id = excluded.file_id,
                parent_id = excluded.parent_id,
                target_path = excluded.target_path,
                metadata_json = excluded.metadata_json,
                payload_path = excluded.payload_path,
                base_version = excluded.base_version,
                base_object_version_id = excluded.base_object_version_id,
                attempts = excluded.attempts,
                max_attempts = excluded.max_attempts,
                next_retry_at = excluded.next_retry_at,
                last_error = excluded.last_error,
                last_error_class = excluded.last_error_class,
                paused_reason = CASE WHEN operation_queue.paused_reason = ?17 THEN ?17 ELSE excluded.paused_reason END,
                backup_source_key = excluded.backup_source_key,
                updated_at = excluded.updated_at",
        params![
            op.op_id,
            op.kind.as_str(),
            op.file_id,
            op.parent_id,
            op.target_path,
            op.metadata_json,
            op.payload_path,
            op.base_version,
            op.base_object_version_id,
            op.attempts,
            op.max_attempts,
            op.next_retry_at,
            op.last_error,
            op.backup_source_key,
            op.created_at,
            op.updated_at,
            OperationPauseReason::FoundWhilePaused.as_str()
        ],
    )?;
    // In the caller's transaction where there is one: an earlier save of the item is never overtaken by this op.
    settling::end_waits_for_op_conn(conn, op)
}

/// Spec §7.2 (final review): the path sweeps' last step, in their transaction, after their
/// deletes. Each row with a queued or parked File Provider write whose parent no longer names a
/// row is re-homed at the top level ([`rehome_kept_row_conn`]). A row whose folder is still
/// there is left exactly as it is: a path prefix also reaches the rows of another folder with
/// the same path (one in the trash, or two of the same name), and those are not orphaned.
pub(super) fn rehome_orphaned_writes_conn<C: std::ops::Deref<Target = Connection>>(conn: &C) -> Result<()> {
    let orphans: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT f.file_id FROM files AS f
             JOIN operation_queue AS o ON o.file_id = f.file_id
             WHERE o.write_id IS NOT NULL AND o.kind IN ('upload_version', 'upload_file')
               AND f.parent_id IS NOT NULL
               AND NOT EXISTS(SELECT 1 FROM files AS p WHERE p.file_id = f.parent_id)",
        )?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    for file_id in orphans {
        rehome_kept_row_conn(conn, &file_id)?;
    }
    Ok(())
}

/// Spec §7.2 (final review): a row a path sweep kept, because a File Provider write of it is
/// queued or parked, whose folder is gone ([`rehome_orphaned_writes_conn`]). It is re-homed at
/// the top level in the sweep's transaction: no parent, its name alone as the path, one
/// `reparented` change, and its writes' parent cleared. A create then lands at the top level; a
/// save sends the move there with its bytes (`parent_changed`). The row stays listed, at the
/// root, throughout.
pub(super) fn rehome_kept_row_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, file_id: &str) -> Result<()> {
    let Some(row) = get_file_conn(conn, file_id)? else {
        return Ok(());
    };
    conn.execute(
        "UPDATE files SET parent_id = NULL, path = ?2 WHERE file_id = ?1",
        params![file_id, path_leaf(&row.path)],
    )?;
    let writes: Vec<(String, Option<String>)> = {
        let mut stmt = conn.prepare(
            "SELECT op_id, metadata_json FROM operation_queue
             WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')",
        )?;
        let rows = stmt.query_map(params![file_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>>>()?
    };
    for (op_id, metadata_json) in writes {
        // A save (not a create, which its `init` places) records the move, so its metadata step
        // sends the top level.
        let metadata_json = metadata_json.map(|raw| match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(mut metadata) if metadata["operation"].as_str() != Some("create_file") && metadata.is_object() => {
                // One that moved the file already left the folder it recorded: the server still has the file there.
                let moved_before = metadata["parent_changed"] == true;
                metadata["parent_changed"] = serde_json::json!(true);
                // P2-3: the folder it left is the source the adoption guard
                // names; the row is already at the top level.
                if let Some(parent) = row.parent_id.as_ref().filter(|_| !moved_before) {
                    metadata["vacated_parent_id"] = serde_json::json!(parent);
                }
                metadata.to_string()
            }
            _ => raw,
        });
        conn.execute(
            "UPDATE operation_queue SET parent_id = NULL, metadata_json = ?2 WHERE op_id = ?1",
            params![op_id, metadata_json],
        )?;
        // A session opened for the folder it was in is not continued.
        conn.execute(
            "UPDATE upload_resume SET acked_chunks = 0
              WHERE op_id = ?1 AND completed_version IS NULL AND acked_chunks < chunk_count",
            params![op_id],
        )?;
    }
    send_rehomed_writes_conn(conn, file_id)?;
    record_file_change_conn(conn, file_id, FpChangeKind::Reparented, row.parent_id)
}

/// 0.9.5: the writes of `file_id` that stopped because its folder was in the Trash are due: that folder is gone for good, and
/// nothing would make them due again. The row leaves the Trash with any write that is still to be sent, as the account makes
/// the file again from it, unless it has a delete of its own in the queue, which is sent after that. A file that was in
/// the Trash on its own before its folder was stays deleted: its writes count as given up, for the person to try again.
fn send_rehomed_writes_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, file_id: &str) -> Result<()> {
    let (own_trash, trashed_before): (bool, bool) = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE file_id = ?1 AND kind = 'trash_file'),
                EXISTS(SELECT 1 FROM trash_undo_folders t
                        CROSS JOIN json_each(CASE WHEN json_valid(t.trashed_before) THEN t.trashed_before ELSE '[]' END) e
                        WHERE e.value = ?1)",
        params![file_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if trashed_before && !own_trash {
        conn.execute(
            "UPDATE operation_queue SET last_error = 'its folder was deleted for good', updated_at = ?2
              WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
                AND last_error = ?3 AND claim_id IS NULL",
            params![file_id, now_secs(), STOPPED_PARENT_TRASHED],
        )?;
        return Ok(());
    }
    conn.execute(
        "UPDATE operation_queue SET attempts = 0, last_error = NULL, next_retry_at = ?2, updated_at = ?2
          WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
            AND last_error = ?3 AND claim_id IS NULL AND paused_reason IS NULL AND last_error_class IS NULL",
        params![file_id, now_secs(), STOPPED_PARENT_TRASHED],
    )?;
    if !own_trash {
        conn.execute(
            "UPDATE files SET status = 'uploading'
              WHERE file_id = ?1 AND status IN ('trashing', 'error', 'cloud_only')
                AND EXISTS (SELECT 1 FROM operation_queue
                             WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
                               AND attempts < max_attempts AND paused_reason IS NULL)",
            params![file_id],
        )?;
    }
    Ok(())
}

/// Spec §7.2 (P2-3): whether a queued File Provider save of `file_id`, parked or not,
/// recorded that it moved the file, and the parent it recorded as vacated with it — the
/// source the upload's adoption guard needs, copied onto a follow-on save.
pub(super) fn queued_save_move_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    file_id: &str,
) -> Result<(bool, Option<String>)> {
    let mut stmt = conn.prepare(
        "SELECT metadata_json FROM operation_queue
         WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')",
    )?;
    let rows = stmt.query_map(params![file_id], |row| row.get::<_, Option<String>>(0))?;
    for raw in rows {
        let Some(metadata) = raw?
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        else {
            continue;
        };
        if metadata["parent_changed"].as_bool() == Some(true) {
            return Ok((true, metadata["vacated_parent_id"].as_str().map(str::to_string)));
        }
    }
    Ok((false, None))
}

/// Audit S12: whether a queued File Provider save of `file_id`, parked or not, renamed the file: a save after it sends
/// that name too. One accepted by an older version did not record it and counts as a rename, as it was sent then; a
/// create gives the file its name itself.
pub(super) fn queued_save_rename_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue
           WHERE file_id = ?1 AND write_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
             AND CASE WHEN json_valid(metadata_json)
                 THEN json_extract(metadata_json, '$.operation') IS NOT 'create_file'
                      AND COALESCE(json_extract(metadata_json, '$.name_changed'), 1) = 1
                 ELSE 1 END)",
        params![file_id],
        |row| row.get(0),
    )
}

/// Audit S12: whether this device has a rename (first) or a move (second) of `file_id` that the server does not have
/// yet. A `local_rename` op holds both until it is gone, parked included, as in `upsert_server_file_row`; so does a
/// Finder rename or move that can still be sent, and a create, whose item the server has no word on. 0.9.4: a rename holds
/// only the name, but on macOS. A save holds what it says it changed; one accepted by an older version did not say, and
/// holds.
pub(super) fn own_place_unsent_conn(conn: &Connection, file_id: &str) -> Result<(bool, bool)> {
    conn.query_row(
        "WITH ops AS (
             SELECT kind, write_id, attempts < max_attempts AND COALESCE(paused_reason, '') != 'permission' AS live,
                    CASE WHEN json_valid(metadata_json) THEN metadata_json ELSE '{}' END AS meta
             FROM operation_queue WHERE file_id = ?1),
         held AS (
             SELECT CASE WHEN kind IN ('rename_file', 'move_file')
                         THEN live OR COALESCE(json_extract(meta, '$.local_rename'), 0) = 1
                         WHEN kind IN ('upload_version', 'upload_file')
                         THEN COALESCE(json_extract(meta, '$.operation'), '') = 'create_file'
                         ELSE kind = 'create_folder' END AS both,
                    ?2 AND kind = 'rename_file' AS name_only,
                    kind IN ('upload_version', 'upload_file') AS upload, write_id IS NOT NULL AS accepted, meta
             FROM ops)
         SELECT COALESCE(MAX(both OR (upload AND COALESCE(json_extract(meta, '$.name_changed'), accepted))), 0),
                COALESCE(MAX((both AND NOT name_only)
                             OR (upload AND COALESCE(json_extract(meta, '$.parent_changed'), accepted))), 0)
         FROM held",
        params![file_id, super::files::RENAME_HOLDS_THE_NAME_ONLY],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// The row of `file_id` goes to `new_path` in `new_parent_id`, a folder with everything below it, for a change made on
/// this PC. Queued fetches write there. `old_path` is where the row was. Where the entry is, the caller says in the same
/// transaction: it went along ([`forget_place_conn`](super::moved_places::forget_place_conn)), it is at another place
/// ([`entry_is_at_conn`]), or it did not move, and then the line the trigger wrote or left is right.
pub(super) fn move_row_with_entry_conn(
    conn: &Connection,
    file_id: &str,
    old_path: &str,
    new_path: &str,
    new_parent_id: Option<&str>,
) -> Result<()> {
    conn.execute(
        "UPDATE files SET path = ?2, parent_id = ?3 WHERE file_id = ?1",
        params![file_id, new_path, new_parent_id],
    )?;
    // A folder's descendants keep their folder: only the leading part of their path changes. Both stored forms
    // ("/Docs/a.txt" and "Docs/a.txt") exist (`idx_files_trimmed_path`), so the match is on the trimmed path and
    // each row is rebuilt in its own form.
    let (old_trim, new_trim) = (old_path.trim_matches('/'), new_path.trim_matches('/'));
    conn.execute(
        "UPDATE files SET path = (CASE WHEN substr(path, 1, 1) = '/' THEN '/' ELSE '' END)
                                 || ?3 || substr(TRIM(path, '/'), length(?2) + 1)
         WHERE EXISTS (SELECT 1 FROM files WHERE file_id = ?1 AND item_kind = 'folder')
           AND file_id IN (WITH RECURSIVE d(id) AS (
                  SELECT file_id FROM files WHERE parent_id = ?1
                  UNION SELECT f.file_id FROM files f JOIN d ON f.parent_id = d.id)
              SELECT id FROM d)
           AND substr(TRIM(path, '/'), 1, length(?2) + 1) = ?2 || '/'",
        params![file_id, old_trim, new_trim],
    )?;
    // A queued hydrate writes where the file is now, never over a new file at the old name. By the op's own row (its
    // primary key), never by a search for what is in the folder.
    conn.execute(
        "UPDATE operation_queue SET target_path = (SELECT path FROM files WHERE file_id = operation_queue.file_id)
         WHERE kind = 'hydrate_file' AND target_path IS NOT NULL
           AND EXISTS (SELECT 1 FROM files AS f WHERE f.file_id = operation_queue.file_id
                         AND (f.file_id = ?1 OR substr(TRIM(f.path, '/'), 1, length(?2) + 1) = ?2 || '/'))",
        params![file_id, new_trim],
    )?;
    Ok(())
}

/// A folder's row went from `old_path` to `new_path` for a change made on this PC: the places that waiting renames of what
/// is in it left follow. Not `op_id`'s, the folder's own.
pub(super) fn vacated_paths_follow_conn(conn: &Connection, old_path: &str, new_path: &str, op_id: &str) -> Result<()> {
    conn.execute(
        "UPDATE operation_queue SET metadata_json = json_set(metadata_json, '$.vacated_path',
             ?2 || substr(TRIM(json_extract(metadata_json, '$.vacated_path'), '/'), length(?1) + 1))
         WHERE kind IN ('rename_file', 'move_file') AND op_id != ?3
           AND CASE WHEN json_valid(metadata_json)
                    THEN json_extract(metadata_json, '$.local_rename') = 1
                         AND substr(TRIM(json_extract(metadata_json, '$.vacated_path'), '/'), 1, length(?1) + 1)
                             = ?1 || '/' END",
        params![old_path.trim_matches('/'), new_path.trim_matches('/'), op_id],
    )?;
    Ok(())
}

/// The entry of `file_id` is at `name` in the folder `folder` (`None`: `name` is its whole path), which is not its row's
/// place: its line says so, whatever it said. It is moved from `due` (Unix seconds) on.
pub(super) fn entry_is_at_conn(
    conn: &Connection,
    file_id: &str,
    folder: Option<&str>,
    name: &str,
    due: i64,
) -> Result<()> {
    super::moved_places::forget_place_conn(conn, file_id)?;
    conn.execute(
        "INSERT INTO moved_places(file_id, parent_id, name, retry_at, since)
         VALUES (?1, ?2, ?3, ?4, CAST(strftime('%s', 'now') AS INTEGER))",
        params![file_id, folder, name, due],
    )?;
    Ok(())
}

/// The name and parent a File Provider save was made under, applied in its accept (spec §7.2).
/// The system hands a rename or a move over with the contents and takes the reply's item as
/// the truth for both, so the row describes them from the accept on; a snapshot or an op echo
/// leaves an `Uploading` or `Error` row's name alone. The path is the full relative path under
/// the new parent. Nothing is written when neither changed.
pub(super) fn apply_save_name_and_parent_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    entry: &FileEntry,
    target_path: Option<&str>,
    parent_id: Option<&str>,
) -> Result<()> {
    let Some(target_path) = target_path else {
        return Ok(());
    };
    let moved = entry.parent_id.as_deref() != parent_id;
    if path_leaf(&entry.path) == path_leaf(target_path) && !moved {
        return Ok(());
    }
    let path = relative_path_under_conn(conn, parent_id, target_path)?;
    conn.execute(
        "UPDATE files SET path = ?2, parent_id = ?3 WHERE file_id = ?1",
        params![entry.file_id, path, parent_id],
    )?;
    // A rename or a move, with the old parent, as `upsert_file_conn` records a path change. A move OUT of the top level
    // names it ([`FP_LOG_TOP`]), for the extension's filter (see `StateDb::enqueue_app_rename`).
    let left = if moved {
        entry.parent_id.clone().or_else(|| Some(FP_LOG_TOP.to_string()))
    } else {
        entry.parent_id.clone()
    };
    record_file_change_conn(conn, &entry.file_id, FpChangeKind::Reparented, left)
}

/// [`StateDb::delete_file`] on an open connection or transaction.
/// Task 2267, "Keep on this PC only": the queued operations acting on the rows `ids` (their own row or the folder they
/// act in), and the staged copies they hold (payload and resume paths), sorted, once each.
#[cfg(any(target_os = "windows", target_os = "macos", test, feature = "test-support"))]
pub(super) fn keep_ops_conn(conn: &Connection, ids: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    let mut ops: Vec<(String, Option<String>)> = Vec::new();
    let mut stmt =
        conn.prepare("SELECT op_id, payload_path FROM operation_queue WHERE file_id = ?1 OR parent_id = ?1")?;
    for id in ids {
        for op in stmt.query_map(params![id], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let op = op?;
            if !ops.iter().any(|(op_id, _)| *op_id == op.0) {
                ops.push(op);
            }
        }
    }
    let mut staged: Vec<String> = Vec::new();
    for (op_id, payload) in &ops {
        let resumed: Option<String> = conn
            .query_row(
                "SELECT payload_path FROM upload_resume WHERE op_id = ?1",
                params![op_id],
                |row| row.get(0),
            )
            .optional()?;
        staged.extend(
            payload
                .iter()
                .chain(resumed.iter())
                .filter(|path| !path.is_empty())
                .cloned(),
        );
    }
    staged.sort();
    staged.dedup();
    Ok((ops.into_iter().map(|(op_id, _)| op_id).collect(), staged))
}

pub(super) fn delete_file_conn<C: std::ops::Deref<Target = Connection>>(conn: &C, file_id: &str) -> Result<()> {
    // Task 1697: capture the parent BEFORE the delete — the change row is
    // what tells the replica's materialized filter where the item was.
    let old_parent: Option<String> = conn
        .prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1")?
        .query_row(params![file_id], |row| row.get::<_, Option<String>>(0))
        .optional()?
        .flatten();
    // A folder's items come here one by one, and each prepare of a delete prepares every trigger of `files` with it.
    conn.prepare_cached("DELETE FROM files WHERE file_id = ?1")?.execute(params![file_id])?;
    conn.prepare_cached("DELETE FROM trash_undo_folders WHERE folder_id = ?1")?
        .execute(params![file_id])?;
    record_file_change_conn(conn, file_id, FpChangeKind::Deleted, old_parent)?;
    Ok(())
}

/// [`StateDb::set_file_contract_state`] on an open connection or transaction.
pub(super) fn set_file_contract_state_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    state: &FileContractState,
) -> Result<()> {
    // Task 1697: the contract write is what moves an item BETWEEN
    // containers (parent change) — record a reparent with the old parent
    // so the materialized filter can test old-or-new. Other contract
    // metadata changes (kind, current_version, content_type) record a
    // plain modified. A no-op write records nothing.
    // What may be done with somebody else's item is read again when it changes.
    let Some(old) = get_file_contract_state_conn(conn, &state.file_id)? else {
        return Ok(());
    };
    // As in `upsert_file_conn`: a full list says of nearly every row what is here already. The time of the last look
    // (`last_sync_at`) is written with a change only: alone it would write every row of the account. A landing changes the
    // version with it (`came_here_last` reads it).
    if (FileContractState {
        last_sync_at: old.last_sync_at,
        ..state.clone()
    }) == old
    {
        return Ok(());
    }
    conn.prepare_cached(
        "UPDATE files SET
           namespace = ?2,
           parent_id = ?3,
           shared_root_id = ?4,
           share_id = ?5,
           permission_bits = ?6,
           item_kind = ?7,
           content_type = ?8,
           current_version = ?9,
           current_object_version_id = ?10,
           local_base_version = ?11,
           local_hash = ?12,
           cache_path = ?13,
           cache_bytes = ?14,
           pin_state = ?15,
           inherited_pin_state = ?16,
           last_sync_at = ?17,
           owner_email = ?18
         WHERE file_id = ?1",
    )?
    .execute(params![
            state.file_id,
            state.namespace.as_str(),
            state.parent_id,
            state.shared_root_id,
            state.share_id,
            state.permission_bits,
            state.item_kind.as_str(),
            state.content_type,
            state.current_version,
            state.current_object_version_id,
            state.local_base_version,
            state.local_hash,
            state.cache_path,
            state.cache_bytes,
            state.pin_state.as_str(),
            state.inherited_pin_state.as_str(),
            state.last_sync_at,
            state.owner_email,
        ])?;
    let parent_changed = old.parent_id != state.parent_id;
    let metadata_changed = old.item_kind != state.item_kind
        || old.content_type.unwrap_or_default() != state.content_type.clone().unwrap_or_default()
        || old.current_version != state.current_version;
    let is_shared = |namespace: &Namespace| *namespace == Namespace::SharedWithMe;
    let rights_changed = (is_shared(&old.namespace) || is_shared(&state.namespace))
        && (old.permission_bits != state.permission_bits || old.namespace != state.namespace);
    if parent_changed {
        record_file_change_conn(conn, &state.file_id, FpChangeKind::Reparented, old.parent_id)?;
    } else if metadata_changed || rights_changed {
        record_file_change_conn(conn, &state.file_id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

pub(super) fn get_file_contract_state_conn(conn: &Connection, file_id: &str) -> Result<Option<FileContractState>> {
    let mut stmt = conn.prepare_cached(
        "SELECT file_id, namespace, parent_id, shared_root_id, share_id, permission_bits,
                item_kind, content_type, current_version, current_object_version_id,
                local_base_version, local_hash, cache_path, cache_bytes, pin_state,
                inherited_pin_state, last_sync_at, owner_email
         FROM files WHERE file_id = ?1",
    )?;
    let mut rows = stmt.query(params![file_id])?;
    if let Some(row) = rows.next()? {
        Ok(Some(FileContractState {
            file_id: row.get(0)?,
            namespace: Namespace::from_str(&row.get::<_, String>(1)?),
            parent_id: row.get(2)?,
            shared_root_id: row.get(3)?,
            share_id: row.get(4)?,
            owner_email: row.get(17)?,
            permission_bits: row.get(5)?,
            item_kind: ItemKind::from_str(&row.get::<_, String>(6)?),
            content_type: row.get(7)?,
            current_version: row.get(8)?,
            current_object_version_id: row.get(9)?,
            local_base_version: row.get(10)?,
            local_hash: row.get(11)?,
            cache_path: row.get(12)?,
            cache_bytes: row.get(13)?,
            pin_state: PinState::from_str(&row.get::<_, String>(14)?),
            inherited_pin_state: PinState::from_str(&row.get::<_, String>(15)?),
            last_sync_at: row.get(16)?,
        }))
    } else {
        Ok(None)
    }
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn finder_write_conn(conn: &Connection, op_id: &str) -> Result<Option<FinderWrite>> {
    conn.query_row(
        "SELECT write_id, write_origin, after_write_id, base_pending FROM operation_queue
         WHERE op_id = ?1 AND write_id IS NOT NULL",
        params![op_id],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)?,
            ))
        },
    )
    .optional()
    .map(|found| {
        found.map(|(write_id, origin, after_write_id, base_pending)| FinderWrite {
            write_id,
            // A write id without an origin can only come from a bug; treat it as
            // earlier-build so it is never handed over (spec §8.4, m-2).
            origin: WriteOrigin::from_db(origin.as_deref()).unwrap_or(WriteOrigin::EarlierBuild),
            after_write_id,
            base_pending,
        })
    })
}

/// The claim's transaction ends in a wait, which is not an attempt (S3 steps 2–4). After
/// a hand-over it commits that, and the caller logs it and releases the payload (S6).
pub(super) fn finish_wait(tx: super::conn_lock::WriteTx<'_>, took_over: Option<TookOver>) -> Result<ClaimOutcome> {
    tx.commit()?;
    Ok(match took_over {
        None => ClaimOutcome::Wait,
        Some(took_over) => ClaimOutcome::WaitAfterHandOver(took_over),
    })
}

/// The park of an op that holds no claim (spec §8.4): attempts used up, the reason
/// recorded, the bytes kept. The claim's parks and the snapshot count's both use it, so
/// a later save on the parked write's token takes its role the same way at its claim.
/// An op whose completion is recorded is never parked (§8.6 rule 6): 0 rows.
pub(super) fn park_unclaimed_conn(conn: &Connection, op_id: &str, reason: ParkReason, now: i64) -> Result<usize> {
    conn.execute(
        "UPDATE operation_queue
         SET attempts = max_attempts, last_error = ?2, last_error_class = ?2, updated_at = ?3
         WHERE op_id = ?1
           AND NOT EXISTS (SELECT 1 FROM upload_resume WHERE op_id = ?1 AND completed_version IS NOT NULL)",
        params![op_id, reason.as_str(), now],
    )
}

/// §9.1–§9.2, after a park, in the park's own transaction: a parked upload presents `error`
/// (read-only, still not evictable), unless another Finder upload of the file has not parked
/// (§8.4: a successor waiting to take over keeps the item `uploading`). Only an `uploading` row
/// moves: a `Trashing` row keeps its trash presentation (m-8), a `Conflict` row its own.
/// Write-keyed: only a Finder upload is ever parked, so Windows and Linux never reach it. A flip
/// is recorded for the system, as every status change is.
pub(super) fn settle_status_after_park_conn<C: std::ops::Deref<Target = Connection>>(
    conn: &C,
    file_id: &str,
) -> Result<()> {
    let flipped = conn.execute(
        "UPDATE files SET status = 'error'
         WHERE file_id = ?1 AND status = 'uploading'
           AND NOT EXISTS (SELECT 1 FROM operation_queue
                           WHERE file_id = ?1 AND write_id IS NOT NULL
                             AND kind IN ('upload_version', 'upload_file')
                             AND attempts < max_attempts)",
        params![file_id],
    )?;
    if flipped == 1 {
        record_file_change_conn(conn, file_id, FpChangeKind::Modified, None)?;
    }
    Ok(())
}

/// The claim parks the op with its bytes (spec §8.4, S5), in its own transaction.
pub(super) fn park_in_claim(
    tx: super::conn_lock::WriteTx<'_>,
    op: &PendingOperation,
    reason: ParkReason,
    took_over: Option<TookOver>,
    now: i64,
) -> Result<ClaimOutcome> {
    // The claim never parks an op whose completion is recorded (it skips steps 3–4 for it);
    // were one to reach here, the park refuses it and it waits, which is not an attempt.
    if park_unclaimed_conn(&tx, &op.op_id, reason, now)? != 1 {
        return finish_wait(tx, took_over);
    }
    if let Some(file_id) = op.file_id.as_deref() {
        settle_status_after_park_conn(&tx, file_id)?;
    }
    tx.commit()?;
    Ok(ClaimOutcome::Parked {
        op_id: op.op_id.clone(),
        file_id: op.file_id.clone(),
        reason,
        took_over,
    })
}

pub(super) fn predecessor_conn(conn: &Connection, write_id: &str) -> Result<Option<Predecessor>> {
    conn.query_row(
        "SELECT q.op_id, q.kind, q.parent_id, q.target_path, q.metadata_json, q.payload_path,
                q.base_version, q.base_object_version_id, q.after_write_id, q.base_pending,
                q.attempts, q.max_attempts, q.write_origin,
                EXISTS (SELECT 1 FROM upload_resume r
                        WHERE r.op_id = q.op_id AND r.completed_version IS NOT NULL),
                q.last_error_class
         FROM operation_queue q WHERE q.write_id = ?1",
        params![write_id],
        |row| {
            Ok(Predecessor {
                op_id: row.get(0)?,
                kind: row.get(1)?,
                parent_id: row.get(2)?,
                target_path: row.get(3)?,
                metadata_json: row.get(4)?,
                payload_path: row.get(5)?,
                base_version: row.get(6)?,
                base_object_version_id: row.get(7)?,
                after_write_id: row.get(8)?,
                base_pending: row.get(9)?,
                attempts: row.get(10)?,
                max_attempts: row.get(11)?,
                origin: WriteOrigin::from_db(row.get::<_, Option<String>>(12)?.as_deref()),
                completed: row.get(13)?,
                park_reason: row.get(14)?,
            })
        },
    )
    .optional()
}

/// N's metadata as it takes over the save W. When W moved the file and the server has not heard of it, the server has the
/// file in the folder W left: N moves it from there, also when N itself took it on from W's folder. Not when N put the
/// file back in that folder.
fn with_the_move_of_conn(
    conn: &Connection,
    n: &PendingOperation,
    w: &Predecessor,
    w_metadata: &serde_json::Value,
) -> Result<Option<String>> {
    let left = w_metadata["vacated_parent_id"].as_str();
    if w_metadata["parent_changed"] != true || left == n.parent_id.as_deref() {
        return Ok(n.metadata_json.clone());
    }
    // W's session, or W itself once that is gone (null: the top level).
    let folder = |parent: &Option<String>| parent.clone().filter(|id| !id.is_empty());
    let moved_to = w_metadata.get("moved_to").map(|to| to.as_str().map(str::to_string));
    let sent = moved_to == Some(folder(&w.parent_id))
        || conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM upload_resume WHERE op_id = ?1 AND metadata_applied != 0)",
            params![w.op_id],
            |row| row.get::<_, bool>(0),
        )?;
    let metadata = n.metadata_json.as_deref().and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let Some(mut metadata) = metadata.filter(serde_json::Value::is_object) else {
        return Ok(n.metadata_json.clone());
    };
    if sent {
        // N is for the folder the server has the file in: a save after N asks N.
        if folder(&n.parent_id) == folder(&w.parent_id) {
            metadata["moved_to"] = serde_json::json!(folder(&n.parent_id));
        }
        return Ok(Some(metadata.to_string()));
    }
    metadata["parent_changed"] = serde_json::json!(true);
    // Null: the top level.
    metadata["vacated_parent_id"] = serde_json::json!(left);
    Ok(Some(metadata.to_string()))
}

/// §8.4: successor N takes parked predecessor W's role. N's bytes contain W's (§8.2,
/// last point), so no byte the person saved is lost. W's op and resume row are removed
/// and its payload is journalled for release; the caller unlinks it after the commit
/// (S6). Both rows are addressed exactly; anything else fails and the transaction
/// rolls back.
pub(super) fn hand_over_conn(
    conn: &Connection,
    n_op_id: &str,
    n_write_id: &str,
    n: &PendingOperation,
    w: &Predecessor,
) -> Result<()> {
    let w_metadata: serde_json::Value = w
        .metadata_json
        .as_deref()
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let w_is_create = w_metadata["operation"].as_str() == Some("create_file");
    // A Finder create is `upload_version` with `"operation": "create_file"`.
    // N takes W's create: W's kind, parent (unless N moved the file) and path, and N's metadata as a create.
    let (kind, parent_id, target_path, metadata_json) = if w_is_create {
        let mut metadata: serde_json::Value = n
            .metadata_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        metadata["operation"] = serde_json::json!("create_file");
        // N moved the file too: it is made in the folder N put it in, and there is no move left to send.
        let moved = metadata["parent_changed"] == true;
        if let Some(map) = metadata.as_object_mut() {
            map.remove("base_version_identifier");
            if moved {
                map.insert("parent_changed".into(), serde_json::json!(false));
                map.remove("vacated_parent_id");
                map.remove("owner_only");
            }
        }
        (
            w.kind.clone(),
            if moved { n.parent_id.clone() } else { w.parent_id.clone() },
            w.target_path.clone(),
            Some(metadata.to_string()),
        )
    } else {
        (
            n.kind.as_str().to_string(),
            n.parent_id.clone(),
            n.target_path.clone(),
            with_the_move_of_conn(conn, n, w, &w_metadata)?,
        )
    };
    let moved = conn.execute(
        "UPDATE operation_queue
         SET base_version = ?3, base_object_version_id = ?4, after_write_id = ?5, base_pending = ?6,
             kind = ?7, parent_id = ?8, target_path = ?9, metadata_json = ?10
         WHERE op_id = ?1 AND write_id = ?2",
        params![
            n_op_id,
            n_write_id,
            w.base_version,
            w.base_object_version_id,
            w.after_write_id,
            w.base_pending,
            kind,
            parent_id,
            target_path,
            metadata_json,
        ],
    )?;
    let retired = conn.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![w.op_id])?;
    if moved != 1 || retired != 1 {
        // The caller's `?` drops the transaction, which rolls back.
        return Err(rusqlite::Error::StatementChangedRows(moved + retired));
    }
    conn.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![w.op_id])?;
    if let Some(path) = &w.payload_path {
        conn.execute(
            "INSERT INTO staged_payloads(path, completed) VALUES (?1, 1)
             ON CONFLICT(path) DO UPDATE SET completed = 1",
            params![path],
        )?;
    }
    Ok(())
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn held_write_conn(
    conn: &Connection,
    file_id: &str,
) -> Result<(Option<crate::write_token::HeldWrite>, bool)> {
    conn.query_row(
        "SELECT held_write_id, held_base, held_version, held_object_version_id, version_filled
         FROM files WHERE file_id = ?1",
        params![file_id],
        |row| {
            let write_id: Option<String> = row.get(0)?;
            let held = match write_id {
                Some(write_id) => Some(crate::write_token::HeldWrite {
                    write_id,
                    // The two are written together (`set_held_write_conn`). A NULL
                    // `held_base` beside a write id is a bug, and reading it fails
                    // rather than map a base through `b = 0`.
                    base: row.get::<_, i64>(1)?,
                    version: row.get(2)?,
                    object_version_id: row.get(3)?,
                }),
                None => None,
            };
            Ok((held, row.get::<_, i64>(4)? != 0))
        },
    )
}

/// The one writer of a new held write: `held_write_id` and `held_base` are set together,
/// in one statement, and the landing columns are cleared. Exactly one row must match.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn set_held_write_conn(conn: &Connection, file_id: &str, write_id: &str, base: i64) -> Result<()> {
    let n = conn.execute(
        "UPDATE files SET held_write_id = ?2, held_base = ?3, held_version = NULL,
                          held_object_version_id = NULL
         WHERE file_id = ?1",
        params![file_id, write_id, base],
    )?;
    if n == 1 {
        Ok(())
    } else {
        Err(rusqlite::Error::QueryReturnedNoRows)
    }
}

/// The §6.1 facts of `file_id`, read inside the caller's transaction (spec §8.7 S1.1).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub(super) fn base_facts_conn(
    conn: &Connection,
    file_id: &str,
    contract: &FileContractState,
    legacy_identifiers: Vec<String>,
) -> Result<crate::write_token::BaseFacts> {
    let (held, version_filled) = held_write_conn(conn, file_id)?;
    let held_write_queued = match &held {
        Some(held) => conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE write_id = ?1)",
            params![held.write_id],
            |row| row.get(0),
        )?,
        None => false,
    };
    // The CASE keeps a malformed metadata row from failing every save of the file.
    let create_queued: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM operation_queue
          WHERE file_id = ?1 AND kind IN ('upload_version', 'upload_file')
            AND CASE WHEN json_valid(metadata_json)
                     THEN json_extract(metadata_json, '$.operation') END = 'create_file')",
        params![file_id],
        |row| row.get(0),
    )?;
    let minted_resolved_bases = {
        let mut stmt = conn.prepare(
            "SELECT base_version FROM operation_queue
             WHERE file_id = ?1 AND write_origin = ?2 AND after_write_id IS NULL
               AND base_pending = 0 AND base_version IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![file_id, WriteOrigin::Minted.as_str()], |row| {
            row.get::<_, i64>(0)
        })?;
        rows.collect::<Result<Vec<_>>>()?
    };
    Ok(crate::write_token::BaseFacts {
        current_version: contract.current_version,
        version_filled,
        held,
        held_write_queued,
        create_queued: create_queued && contract.current_version == 0,
        minted_resolved_bases,
        legacy_identifiers,
    })
}

/// A finalization journal row, with its payload marked completed: the landing writes it in
/// its own transaction (Windows creates).
pub(super) fn insert_upload_finalization_conn(conn: &Connection, row: &UploadFinalization) -> Result<()> {
    conn.execute(
        "INSERT INTO upload_finalizations(op_id,local_file_id,server_file_id,target_path,payload_path,stamped)
        VALUES(?1,?2,?3,?4,?5,0)",
        params![
            row.op_id,
            row.local_file_id,
            row.server_file_id,
            row.target_path,
            row.payload_path
        ],
    )?;
    conn.execute(
        "INSERT INTO staged_payloads(path,completed) VALUES(?1,1)
        ON CONFLICT(path) DO UPDATE SET completed=1",
        params![row.payload_path],
    )?;
    Ok(())
}
