//! New files and folders in a folder somebody else shared with this account: where one is, by the rows of the folders above
//! it, and the change of its queued create when the person moves it.
//!
//! Such an item is not sent (`engine_bridge/shared_create.rs`); its create waits with [`WAITS_FOR_ITEM_KEY`]. Moved into a
//! folder of the account's own it is a new own item: its create goes there, under the id it has.
//!
//! Also here: the moves of any item into a new folder that is not made yet, once the item left it again (those a delete
//! ended are kept, for when it is taken back); and the places a
//! file of the share was renamed away from, which its delete asks about.

use super::*;

/// More folders above one another than an account can have: a walk up the rows always ends.
const MOST_FOLDERS_UP: usize = 256;

/// Where a new item is, by the folders above it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaceOfNew {
    OwnDrive,
    /// A folder somebody else shared, or one in it: the nearest folder whose row says so.
    Share(String),
    /// One of the folders above it has no row here.
    Unknown,
}

/// A folder made here reads as an own one until the share's list names it, so the folders above it are asked too. By the
/// key of each row: as many reads as there are folders above it.
pub(super) fn place_of_new_conn(conn: &Connection, parent_id: Option<&str>) -> Result<PlaceOfNew> {
    let mut stmt = conn.prepare_cached("SELECT namespace = 'shared_with_me', parent_id FROM files WHERE file_id = ?1")?;
    let mut above = parent_id.map(str::to_string);
    for _ in 0..MOST_FOLDERS_UP {
        let Some(id) = above.filter(|id| !id.is_empty()) else {
            return Ok(PlaceOfNew::OwnDrive);
        };
        let row: Option<(bool, Option<String>)> =
            stmt.query_row(params![id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        match row {
            Some((true, _)) => return Ok(PlaceOfNew::Share(id)),
            Some((false, parent_id)) => above = parent_id,
            None => return Ok(PlaceOfNew::Unknown),
        }
    }
    Ok(PlaceOfNew::Unknown)
}

/// Whether `file_id` is an item the server never had, in a folder somebody else shared: it is only on this PC, and this
/// version does not send it. By the key of its row and of the folders above it.
pub(super) fn is_new_in_share_conn(conn: &Connection, file_id: &str) -> Result<bool> {
    let parent: Option<Option<String>> = conn
        .prepare_cached("SELECT parent_id FROM files WHERE file_id = ?1 AND current_version <= 0 AND remote_updated_at <= 0")?
        .query_row(params![file_id], |row| row.get(0))
        .optional()?;
    Ok(match parent {
        Some(parent) => matches!(place_of_new_conn(conn, parent.as_deref())?, PlaceOfNew::Share(_)),
        None => false,
    })
}

/// The queued create of a new item, as [`new_item_follows_its_row_conn`] reads it.
struct QueuedCreate {
    op_id: String,
    parent_id: Option<String>,
    metadata: serde_json::Value,
    waits: bool,
    untried: bool,
}

/// The row of `file_id` was moved. When it is a new item whose create waits because of a shared folder, or a new item
/// never tried yet that is moved into one, the create goes to the folder the row is in now and is due at once; an upload
/// session opened for the old folder is not continued. The moves of it into a shared folder that wait too would be
/// refused: what they say of the name stays, as a rename.
/// `false`: it is no such item, or it is where its create says and does not wait there; nothing is written.
pub(super) fn new_item_follows_its_row_conn(conn: &Connection, file_id: &str, now: i64) -> Result<bool> {
    let create = conn
        .prepare_cached(&format!(
            "SELECT o.op_id, NULLIF(o.parent_id, ''), o.metadata_json, o.last_error IS '{WAITS_FOR_ITEM_KEY}',
                    o.attempts = 0 AND o.claim_id IS NULL
                        AND NOT EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = o.op_id)
             FROM operation_queue o
             WHERE o.file_id = ?1 AND {CREATE_OP_SQL} AND o.origin != 'backup'
               AND NOT EXISTS (SELECT 1 FROM upload_resume r WHERE r.op_id = o.op_id AND r.completed_version IS NOT NULL)
             LIMIT 1"
        ))?
        .query_row(params![file_id], |row| {
            Ok(QueuedCreate {
                op_id: row.get(0)?,
                parent_id: row.get(1)?,
                metadata: row
                    .get::<_, Option<String>>(2)?
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_else(|| serde_json::json!({})),
                waits: row.get(3)?,
                untried: row.get(4)?,
            })
        })
        .optional()?;
    let Some(QueuedCreate { op_id, parent_id: queued_for, mut metadata, waits, untried }) = create else {
        return Ok(false);
    };
    let row: Option<(Option<String>, String, bool)> = conn
        .prepare_cached(
            "SELECT NULLIF(parent_id, ''), path, current_version > 0 OR remote_updated_at > 0 FROM files WHERE file_id = ?1",
        )?
        .query_row(params![file_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .optional()?;
    // A row without a folder is at the top level only when its path says so too.
    let Some((parent_id, _, false)) = row.filter(|(parent_id, path, _)| {
        parent_id.is_some() || !path.trim_matches('/').contains('/')
    }) else {
        return Ok(false);
    };
    // Held while it was in a shared folder, and back in the own folder its create still names: due again as after any move.
    let back_again = waits && matches!(place_of_new_conn(conn, parent_id.as_deref())?, PlaceOfNew::OwnDrive);
    if parent_id == queued_for && !back_again {
        return Ok(false);
    }
    let from_a_share = match place_of_new_conn(conn, queued_for.as_deref())? {
        PlaceOfNew::Share(_) => true,
        PlaceOfNew::Unknown => ["shared_root_id", "share_id"].iter().any(|field| metadata[*field].is_string()),
        PlaceOfNew::OwnDrive => false,
    };
    let into_a_share = matches!(place_of_new_conn(conn, parent_id.as_deref())?, PlaceOfNew::Share(_));
    let due_again = waits || from_a_share || (untried && into_a_share);
    if !due_again {
        return Ok(false);
    }
    const OF_THE_SHARE: [&str; 3] = ["shared_root_id", "share_id", "permission_bits"];
    match place_of_new_conn(conn, parent_id.as_deref())? {
        PlaceOfNew::OwnDrive => {
            if let Some(metadata) = metadata.as_object_mut() {
                OF_THE_SHARE.iter().for_each(|field| drop(metadata.remove(*field)));
            }
        }
        PlaceOfNew::Share(folder) => {
            if let Some(share) = get_file_contract_state_conn(conn, &folder)? {
                metadata["shared_root_id"] = serde_json::json!(share.shared_root_id);
                metadata["share_id"] = serde_json::json!(share.share_id);
                metadata["permission_bits"] = serde_json::json!(share.permission_bits);
            }
        }
        PlaceOfNew::Unknown => return Ok(false),
    }
    // Without its claim: an attempt that found it waiting a moment ago writes nothing over this.
    conn.execute(
        "UPDATE operation_queue
            SET parent_id = ?2, metadata_json = ?3, attempts = 0, next_retry_at = ?4, last_error = NULL,
                last_error_class = NULL, claim_id = NULL, claimed_at = NULL, updated_at = ?4,
                paused_reason = NULLIF(paused_reason, 'permission')
          WHERE op_id = ?1",
        params![op_id, parent_id, metadata.to_string(), now],
    )?;
    conn.execute("DELETE FROM upload_resume WHERE op_id = ?1", params![op_id])?;
    conn.execute(
        "UPDATE operation_queue SET parent_id = ?3
          WHERE file_id = ?1 AND op_id != ?2 AND kind IN ('upload_version', 'upload_file')",
        params![file_id, op_id, parent_id],
    )?;
    let moves: Vec<(String, Option<String>, bool)> = conn
        .prepare_cached(
            "SELECT op_id, parent_id, COALESCE(CASE WHEN json_valid(metadata_json)
                                                    THEN json_extract(metadata_json, '$.name_encrypted') END, '') != ''
               FROM operation_queue
              WHERE file_id = ?1 AND kind = 'move_file' AND claim_id IS NULL
              ORDER BY created_at, rowid",
        )?
        .query_map(params![file_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_>>()?;
    // The last one says where the item is, except when it comes from the own drive into a share: no move of it ran.
    let take_all = !from_a_share && into_a_share;
    let taken = if take_all { moves.len() } else { moves.len().saturating_sub(1) };
    for (move_id, into, has_name) in moves.iter().take(taken) {
        if !take_all && !matches!(place_of_new_conn(conn, into.as_deref())?, PlaceOfNew::Share(_)) {
            continue;
        }
        if *has_name {
            conn.execute(
                "UPDATE operation_queue SET kind = 'rename_file', parent_id = ?2 WHERE op_id = ?1",
                params![move_id, parent_id],
            )?;
        } else {
            conn.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![move_id])?;
        }
    }
    tracing::info!(op_id = %op_id, "a new item that was not sent was moved; it is sent to the folder it is in now");
    Ok(true)
}

/// `op`, a move or the trash of an item, is about to be claimed. The earlier moves of the item into other folders whose
/// own create is still in the queue were never sent (`DUE_PARENT_GATE_SQL`): the server has the item where the first of
/// them took it from. They leave the queue. A move of `op` starts from that place then, and a name only they gave stays,
/// as a rename. The edits made before `op` go to where the item is: `op`'s folder, or for a trash the one the server has it
/// in. Those a trash ends are kept ([`queue_ended_moves_again_conn`]). `false`: there are none, nothing is written.
pub(super) fn moves_into_a_new_folder_end_conn(conn: &Connection, op: &PendingOperation) -> Result<bool> {
    let is_move = op.kind == OperationKind::MoveFile;
    let into_a_new_folder = format!(
        "FROM operation_queue AS this CROSS JOIN operation_queue AS earlier ON earlier.file_id = this.file_id
         WHERE this.op_id = ?1 AND ({EARLIER_IN_QUEUE_SQL}) AND earlier.claim_id IS NULL AND earlier.origin != 'backup'
           AND (this.kind = 'trash_file' OR earlier.parent_id IS NOT this.parent_id)
           AND EXISTS (SELECT 1 FROM operation_queue AS made
                        WHERE made.kind = 'create_folder' AND made.file_id = earlier.parent_id)"
    );
    let moves: Vec<(String, Option<String>, bool)> = conn
        .prepare_cached(&format!(
            "SELECT earlier.op_id, earlier.metadata_json, earlier.kind = 'move_file' {into_a_new_folder}
               AND (earlier.kind = 'move_file' OR (earlier.kind = 'rename_file' AND this.kind = 'trash_file'))
               AND earlier.attempts = 0 AND earlier.claimed_at IS NULL AND earlier.paused_reason IS NULL
               AND earlier.write_id IS NULL
             ORDER BY earlier.created_at, earlier.rowid"
        ))?
        .query_map(params![op.op_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_>>()?;
    let read = |raw: Option<&str>| -> serde_json::Value {
        raw.and_then(|raw| serde_json::from_str(raw).ok()).unwrap_or_else(|| serde_json::json!({}))
    };
    let Some(first) = moves.iter().find(|(.., is_move)| *is_move).map(|(_, metadata, _)| read(metadata.as_deref())) else {
        return Ok(false);
    };
    let mut metadata = read(op.metadata_json.as_deref());
    let keeps_the_name = |metadata: &serde_json::Value| metadata["name_changed"].as_bool() == Some(false);
    let folder = if is_move { op.parent_id.clone() } else { first["vacated_parent_id"].as_str().map(str::to_string) };
    // The other changes made in that folder: only their folder is another one.
    if is_move || first.get("vacated_parent_id").is_some() {
        conn.execute(
            &format!(
                "UPDATE operation_queue SET parent_id = ?2 WHERE op_id IN (
                     SELECT earlier.op_id {into_a_new_folder}
                        AND earlier.kind IN ('upload_version', 'upload_file', 'rename_file')
                        AND COALESCE(CASE WHEN json_valid(earlier.metadata_json)
                                          THEN json_extract(earlier.metadata_json, '$.operation') END, '') != 'create_file')"
            ),
            params![op.op_id, folder],
        )?;
    }
    if !is_move && let Some(file_id) = op.file_id.as_deref() {
        keep_ended_moves_conn(conn, file_id, moves.iter().map(|(move_id, ..)| move_id.as_str()))?;
    }
    for (move_id, its, _) in &moves {
        if is_move && keeps_the_name(&metadata) && !keeps_the_name(&read(its.as_deref())) {
            conn.execute(
                "UPDATE operation_queue SET kind = 'rename_file', parent_id = ?2 WHERE op_id = ?1",
                params![move_id, folder],
            )?;
        } else {
            conn.execute("DELETE FROM operation_queue WHERE op_id = ?1", params![move_id])?;
        }
    }
    if is_move && first.get("vacated_path").is_some() {
        for field in ["vacated_path", "vacated_parent_id", "vacated_line"] {
            match first.get(field) {
                Some(value) => metadata[field] = value.clone(),
                None => {
                    if let Some(metadata) = metadata.as_object_mut() {
                        metadata.remove(field);
                    }
                }
            }
        }
        conn.execute(
            "UPDATE operation_queue SET metadata_json = ?2 WHERE op_id = ?1",
            params![op.op_id, metadata.to_string()],
        )?;
    }
    tracing::info!(op_id = %op.op_id, items = moves.len(), "a move into a new folder that is not made yet is not sent; the item left it again");
    Ok(true)
}

/// `sync_state`: the renames and moves the trash of an item (this and its id) ended as it was claimed, a JSON list in queue
/// order. The trash can still fail and be taken back, and the item is in the new folder again then. Until the trash landed.
pub(super) const ENDED_MOVES_KEY: &str = "ended_moves:";

#[derive(serde::Serialize, serde::Deserialize)]
struct EndedMove {
    op_id: String,
    kind: String,
    parent_id: Option<String>,
    target_path: Option<String>,
    metadata_json: Option<String>,
    base_object_version_id: Option<String>,
    max_attempts: i64,
}

fn ended_moves_conn(conn: &Connection, file_id: &str) -> Result<Vec<EndedMove>> {
    let ended: Option<String> = conn
        .prepare_cached("SELECT value FROM sync_state WHERE key = ?1 || ?2")?
        .query_row(params![ENDED_MOVES_KEY, file_id], |row| row.get(0))
        .optional()?;
    Ok(ended.and_then(|ended| serde_json::from_str(&ended).ok()).unwrap_or_default())
}

fn keep_ended_moves_conn<'a>(conn: &Connection, file_id: &str, op_ids: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut ended = ended_moves_conn(conn, file_id)?;
    for op_id in op_ids {
        ended.push(conn.query_row(
            "SELECT op_id, kind, parent_id, target_path, metadata_json, base_object_version_id, max_attempts
               FROM operation_queue WHERE op_id = ?1",
            params![op_id],
            |row| {
                Ok(EndedMove {
                    op_id: row.get(0)?,
                    kind: row.get(1)?,
                    parent_id: row.get(2)?,
                    target_path: row.get(3)?,
                    metadata_json: row.get(4)?,
                    base_object_version_id: row.get(5)?,
                    max_attempts: row.get(6)?,
                })
            },
        )?);
    }
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1 || ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![ENDED_MOVES_KEY, file_id, serde_json::json!(ended).to_string()],
    )?;
    Ok(())
}

pub(super) fn forget_ended_moves_conn(conn: &Connection, file_id: &str) -> Result<()> {
    conn.prepare_cached("DELETE FROM sync_state WHERE key = ?1 || ?2")?
        .execute(params![ENDED_MOVES_KEY, file_id])?;
    Ok(())
}

/// The trash of `file_id` was taken back or refused, and its row is live again, in the folder it was moved to: the renames
/// and moves the trash ended are in the queue again, behind the restore that may go first. Not when the item is in another
/// folder by now.
pub(super) fn queue_ended_moves_again_conn(conn: &Connection, file_id: &str) -> Result<()> {
    let ended = ended_moves_conn(conn, file_id)?;
    let Some(last) = ended.iter().rfind(|ended| ended.kind == OperationKind::MoveFile.as_str()) else {
        return Ok(());
    };
    forget_ended_moves_conn(conn, file_id)?;
    // A folder made here can have the server's id since.
    let folder_now = |id: Option<&str>| -> Result<Option<String>> {
        let Some(id) = id.filter(|id| !id.is_empty()) else {
            return Ok(None);
        };
        let server_id: Option<String> = conn
            .query_row(
                "SELECT server_id FROM id_aliases
                  WHERE provisional_id = ?1 AND NOT EXISTS (SELECT 1 FROM files WHERE file_id = ?1)",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(Some(server_id.unwrap_or_else(|| id.to_string())))
    };
    let is_in = get_file_conn(&conn, file_id)?.and_then(|row| row.parent_id).filter(|id| !id.is_empty());
    if folder_now(last.parent_id.as_deref())? != is_in {
        return Ok(());
    }
    let now = now_secs();
    for ended in &ended {
        insert_operation_conn(
            conn,
            &PendingOperation {
                op_id: ended.op_id.clone(),
                kind: OperationKind::from_str(&ended.kind),
                file_id: Some(file_id.to_string()),
                parent_id: folder_now(ended.parent_id.as_deref())?,
                target_path: ended.target_path.clone(),
                metadata_json: ended.metadata_json.clone(),
                payload_path: None,
                base_version: None,
                base_object_version_id: ended.base_object_version_id.clone(),
                attempts: 0,
                max_attempts: ended.max_attempts,
                next_retry_at: now,
                last_error: None,
                backup_source_key: None,
                created_at: now,
                updated_at: now,
            },
        )?;
    }
    tracing::info!(items = ended.len(), "a delete was taken back; the moves it ended are in the queue again");
    Ok(())
}

impl StateDb {
    /// The trash of `file_id` landed: the renames and moves it ended are over.
    pub fn forget_ended_moves(&self, file_id: &str) -> Result<()> {
        forget_ended_moves_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }

    pub fn place_of_new(&self, parent_id: Option<&str>) -> Result<PlaceOfNew> {
        place_of_new_conn(&self.0.lock().expect("state_db mutex poisoned"), parent_id)
    }

    /// [`is_new_in_share_conn`].
    pub fn is_new_in_share(&self, file_id: &str) -> Result<bool> {
        is_new_in_share_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)
    }

    /// Whether `file_id` is a new item whose create is still in the queue, in any state. A waiting edit is none.
    pub(crate) fn create_is_queued(&self, file_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached(&format!(
            "SELECT EXISTS(SELECT 1 FROM operation_queue o WHERE o.file_id = ?1 AND {CREATE_OP_SQL})"
        ))?
        .query_row(params![file_id], |row| row.get(0))
    }

    /// Whether `file_id`, a file a share's list names while it goes up, is a new file of this device: its create is in the
    /// queue, under this id or under the one it had before it was sent.
    pub(crate) fn is_own_new_upload(&self, file_id: &str) -> Result<bool> {
        if self.create_is_queued(file_id)? {
            return Ok(true);
        }
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.prepare_cached("SELECT EXISTS(SELECT 1 FROM upload_resume WHERE server_file_id = ?1 AND is_create = 1)")?
            .query_row(params![file_id], |row| row.get(0))
    }

    /// [`new_item_follows_its_row_conn`] for an item whose move was queued by an older version.
    pub fn new_item_follows_its_row(&self, file_id: &str, now: i64) -> Result<bool> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let follows = new_item_follows_its_row_conn(&tx, file_id, now)?;
        tx.commit()?;
        Ok(follows)
    }

    /// The owner renamed or moved the shared folder `folder_id`, from the path `was` to `now_at`. What the share's list names
    /// in it gets its path from that list; the new items in it that are not sent, and what is in those, get theirs here.
    /// By the folder, never by the namespace (`+`): that would read the whole account.
    pub fn new_items_follow_their_folder(&self, folder_id: &str, was: &str, now_at: &str) -> Result<usize> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.execute(
            "UPDATE files SET path = (CASE WHEN substr(path, 1, 1) = '/' THEN '/' ELSE '' END)
                                     || ?3 || substr(TRIM(path, '/'), length(?2) + 1)
             WHERE file_id IN (WITH RECURSIVE new_in(id) AS (
                       SELECT file_id FROM files
                        WHERE parent_id = ?1 AND +namespace = 'my_files' AND current_version <= 0 AND remote_updated_at <= 0
                       UNION SELECT f.file_id FROM new_in CROSS JOIN files f ON f.parent_id = new_in.id)
                   SELECT id FROM new_in)
               AND substr(TRIM(path, '/'), 1, length(?2) + 1) = ?2 || '/'",
            params![folder_id, was.trim_matches('/'), now_at.trim_matches('/')],
        )
    }

    /// Whether something in the folder `folder_id`, at any depth, is a new item of this account that is not in the Trash.
    /// By the folder, never by the namespace, as above.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn folder_holds_a_new_item(&self, folder_id: &str) -> Result<bool> {
        let conn = self.0.lock().expect("state_db mutex poisoned");
        conn.query_row(
            "WITH RECURSIVE inside(id) AS (
                 SELECT ?1
                 UNION
                 SELECT f.file_id FROM inside CROSS JOIN files f ON f.parent_id = inside.id
                  WHERE +f.status != 'trashing'
             )
             SELECT EXISTS(SELECT 1 FROM inside CROSS JOIN files f ON f.file_id = inside.id
                            WHERE inside.id != ?1 AND +f.namespace = 'my_files')",
            params![folder_id],
            |row| row.get(0),
        )
    }

    /// Whether another item at `path`, a place of `file_id`, is a new one whose create is in the queue. On a Mac: one that
    /// waits because of a shared folder.
    pub fn new_item_waits_at(&self, path: &str, file_id: &str) -> Result<bool> {
        new_item_is_at_conn(&self.0.lock().expect("state_db mutex poisoned"), path, file_id)
    }

    /// Where the entry of the shared file `file_id` was in the sync folder before it was renamed or moved here, the newest
    /// first, and only those it left at `since` or later (Unix seconds). Each by its folder, wherever that is now; one
    /// whose folder has no row any more is left out. One an older version wrote down has no time, and counts.
    pub fn places_left(&self, file_id: &str, since: i64) -> Result<Vec<String>> {
        let left = places_left_conn(&self.0.lock().expect("state_db mutex poisoned"), file_id)?;
        let mut places = Vec::with_capacity(left.len());
        for LeftAt { place: (folder, name), at } in left {
            if at.is_some_and(|at| at < since) {
                continue;
            }
            places.extend(self.line_on_disk(folder.as_deref(), &name)?);
        }
        Ok(places)
    }
}

pub(super) fn new_item_is_at_conn(conn: &Connection, path: &str, file_id: &str) -> Result<bool> {
    conn.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM files f JOIN operation_queue o ON o.file_id = f.file_id
                            WHERE f.path IN (?1, ?2) AND f.file_id != ?3 AND f.status != 'trashing'
                              AND {CREATE_OP_SQL} AND (?4 OR o.last_error = '{WAITS_FOR_ITEM_KEY}'))"
        ),
        params![path, toggled_slash(path), file_id, cfg!(not(target_os = "macos"))],
        |row| row.get(0),
    )
}

/// `sync_state`: the places the entry of a shared file left (this and its id), a JSON list, each as a line of
/// `moved_places` has it: the folder and the name in it, or no folder and the whole path; then when it left (Unix seconds,
/// 0.9.5). Kept until the row goes: once a rename was sent, nothing else says where the file was.
const PLACES_LEFT_KEY: &str = "places_left:";
const MOST_PLACES_LEFT: usize = 8;

type PlaceLeft = (Option<String>, String);

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(from = "LeftLine", into = "LeftLine")]
struct LeftAt {
    place: PlaceLeft,
    at: Option<i64>,
}

/// A place as it is written down: with its time, or as 0.9.4 wrote it.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
enum LeftLine {
    Timed(Option<String>, String, i64),
    Untimed(Option<String>, String),
}

impl From<LeftLine> for LeftAt {
    fn from(line: LeftLine) -> Self {
        match line {
            LeftLine::Timed(folder, name, at) => Self { place: (folder, name), at: Some(at) },
            LeftLine::Untimed(folder, name) => Self { place: (folder, name), at: None },
        }
    }
}

impl From<LeftAt> for LeftLine {
    fn from(LeftAt { place: (folder, name), at }: LeftAt) -> Self {
        match at {
            Some(at) => Self::Timed(folder, name, at),
            None => Self::Untimed(folder, name),
        }
    }
}

fn places_left_conn(conn: &Connection, file_id: &str) -> Result<Vec<LeftAt>> {
    let left: Option<String> = conn
        .prepare_cached("SELECT value FROM sync_state WHERE key = ?1 || ?2")?
        .query_row(params![PLACES_LEFT_KEY, file_id], |row| row.get(0))
        .optional()?;
    Ok(left.and_then(|left| serde_json::from_str(&left).ok()).unwrap_or_default())
}

/// `row` is about to be renamed or moved with its entry: when it is a file somebody else shared, the place it leaves is
/// written down.
pub(super) fn note_place_left_conn(conn: &Connection, row: &FileEntry) -> Result<()> {
    if row.is_dir() || !get_file_contract_state_conn(conn, &row.file_id)?.is_some_and(|item| item.is_shared()) {
        return Ok(());
    }
    let place = match super::moved_places::place_conn(conn, &row.file_id)? {
        Some(line) => (line.parent_id, line.name),
        None if row.parent_id.is_some() => (row.parent_id.clone(), path_leaf(&row.path).to_string()),
        None => (None, row.path.trim_matches('/').to_string()),
    };
    let mut left = places_left_conn(conn, &row.file_id)?;
    left.retain(|other| other.place != place);
    left.insert(0, LeftAt { place, at: Some(now_secs()) });
    left.truncate(MOST_PLACES_LEFT);
    conn.execute(
        "INSERT INTO sync_state (key, value) VALUES (?1 || ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![PLACES_LEFT_KEY, row.file_id, serde_json::json!(left).to_string()],
    )?;
    Ok(())
}

/// The marker in `sync_state` that the once-at-first-start pass for new items in somebody else's folder ran.
/// It says nothing of an account: a new database has it before anybody signed in (`sql::account_rows`).
pub(super) const NEW_IN_SHARE_SENDING_KEY: &str = "new_in_share_sending";

/// The places a file left go with its row, and so do the moves its trash ended, what is known of its content, the newer
/// version of it that did not open and the person's wish to have it again.
/// Once at the first start of a version that sends new items into somebody else's folder: what 0.9.4 held with
/// `last_error` item_key_not_here is due again now, instead of resting its day.
pub(super) fn create_trigger(conn: &Connection) -> Result<()> {
    // Read first: every opening of the database comes here, and one that writes empties the page cache of the others.
    let ran: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sync_state WHERE key = ?1)",
        params![NEW_IN_SHARE_SENDING_KEY],
        |row| row.get(0),
    )?;
    if !ran {
        conn.execute(
            "INSERT INTO sync_state (key, value) VALUES (?1, '1') ON CONFLICT(key) DO NOTHING",
            params![NEW_IN_SHARE_SENDING_KEY],
        )?;
        conn.execute(
            &format!(
                "UPDATE operation_queue
                    SET attempts = 0, next_retry_at = 0, updated_at = ?1
                  WHERE last_error = '{WAITS_FOR_ITEM_KEY}'
                    AND kind IN ('upload_version', 'upload_file', 'create_folder')
                    AND origin != 'backup'"
            ),
            params![now_secs()],
        )?;
    }
    conn.execute_batch(&format!(
        "CREATE TRIGGER IF NOT EXISTS places_left_follow_delete AFTER DELETE ON files
         BEGIN
             DELETE FROM sync_state WHERE key = '{PLACES_LEFT_KEY}' || OLD.file_id;
         END;
         CREATE TRIGGER IF NOT EXISTS ended_moves_follow_delete AFTER DELETE ON files
         BEGIN
             DELETE FROM sync_state WHERE key = '{ENDED_MOVES_KEY}' || OLD.file_id;
         END;
         CREATE TRIGGER IF NOT EXISTS content_opens_follow_delete AFTER DELETE ON files
         BEGIN
             DELETE FROM sync_state WHERE key = '{content}' || OLD.file_id;
         END;
         CREATE TRIGGER IF NOT EXISTS newer_and_asked_again_follow_delete AFTER DELETE ON files
         BEGIN
             DELETE FROM sync_state WHERE key IN ('{newer}' || OLD.file_id, '{again}' || OLD.file_id);
         END;",
        content = super::content_opens::CONTENT_OPENS_KEY,
        newer = super::name_unreadable::NEWER_NOT_OPENED_KEY,
        again = super::fill::ASKED_AGAIN_KEY
    ))
}
