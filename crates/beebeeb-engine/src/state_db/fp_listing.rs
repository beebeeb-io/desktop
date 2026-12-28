//! mac-261: a File Provider container listed in one read of the state.
//!
//! Before, a listing read every row of `files` and took the state lock again per row (the contract's parent),
//! and again per listed row (its presentation, its child count, its parent row). Twelve at once held every
//! engine worker and the one connection. Here a container is one lock hold: one statement for its rows (through
//! `idx_files_parent_id`, or `idx_status` for the trash), each carrying the contract columns, the held-write
//! columns, the folder's child count and its parent row's status, plus one grouped statement for the queue facts.

use super::send_trouble::TROUBLE_LEVEL_SQL;
use super::*;
use std::collections::HashMap;

/// Which container a Finder listing asks for.
#[derive(Debug, Clone, Copy)]
pub enum FpContainer<'a> {
    /// The Beebeeb root: the rows with no parent, in My files, not trashing.
    Root,
    /// The system trash: the Trashing rows whose parent row is not itself Trashing.
    Trash,
    /// A real folder: its children, the Trashing ones only when the folder is itself trashed.
    Folder(&'a str),
    /// The folder "Shared with me" (`fp_shared.rs`): the shared rows with no parent, not trashing.
    Shared,
}

/// One listed row with everything its payload needs, read with the rows.
#[derive(Debug, Clone)]
pub struct FpListedRow {
    pub entry: FileEntry,
    /// What `StateDb::item_presentation` gives for this row (never `None`: the row is its own contract).
    pub presentation: ItemPresentation,
    /// `Some` for a folder: the rows whose parent it is, whatever their status.
    pub child_count: Option<i64>,
    /// The parent row exists and is Trashing.
    pub parent_trashing: bool,
    /// What `StateDb::send_trouble` gives for this row.
    pub send_trouble: Option<SendTrouble>,
}

const LISTED_COLUMNS: &str =
    "f.file_id, f.path, f.status, f.size_bytes, f.modified_at, f.content_hash, f.remote_updated_at,
        f.parent_id, f.item_kind,
        f.namespace, f.shared_root_id, f.share_id, f.permission_bits, f.content_type, f.current_version,
        f.current_object_version_id, f.local_base_version, f.local_hash, f.cache_path, f.cache_bytes,
        f.pin_state, f.inherited_pin_state, f.last_sync_at, f.owner_email,
        f.held_write_id, f.held_base, f.held_version, f.held_object_version_id, f.version_filled,
        CASE WHEN f.item_kind = 'folder' THEN (SELECT COUNT(*) FROM files c WHERE c.parent_id = f.file_id) END,
        (SELECT p.status FROM files p WHERE p.file_id = f.parent_id),
        COALESCE(f.name_unreadable, 0) <> 0";

impl StateDb {
    /// The rows of `container` as a Finder lists them, in no particular order (the extension sorts).
    /// The device-manifest filter is the caller's: it needs the Backups roots, which are another read.
    pub fn fp_container_rows(&self, container: FpContainer<'_>) -> Result<Vec<FpListedRow>> {
        Ok(self.fp_container_part(container, None, None)?.0)
    }

    /// [`Self::fp_container_rows`] in parts: at most `limit` rows, by id, that come after the id `after`, and the id the
    /// next part goes on after (`None`: there are no more). Without a `limit` it is the whole container, and `after` is
    /// not looked at.
    pub fn fp_container_part(
        &self,
        container: FpContainer<'_>,
        after: Option<&str>,
        limit: Option<u32>,
    ) -> Result<(Vec<FpListedRow>, Option<String>)> {
        let mut conn = self.0.lock().expect("state_db mutex poisoned");
        let tx = conn.transaction()?;

        // The Finder upload facts of every file that has one, in one statement.
        let mut uploads: HashMap<String, (bool, bool)> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT file_id, MAX(attempts < max_attempts), MAX(attempts >= max_attempts)
                 FROM operation_queue
                 WHERE file_id IS NOT NULL AND write_id IS NOT NULL
                   AND kind IN ('upload_version', 'upload_file')
                 GROUP BY file_id",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, (row.get(1)?, row.get(2)?))))?;
            for row in rows {
                let (file_id, facts) = row?;
                uploads.insert(file_id, facts);
            }
        }

        // Why a file is not sent, of every file that has a reason.
        let mut troubles: HashMap<String, SendTrouble> = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(&format!(
                "SELECT file_id, {TROUBLE_LEVEL_SQL}
                 FROM operation_queue
                 WHERE file_id IS NOT NULL AND kind IN ('upload_version', 'upload_file')
                 GROUP BY file_id"
            ))?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
            for row in rows {
                let (file_id, level) = row?;
                if let Some(trouble) = SendTrouble::from_level(level) {
                    troubles.insert(file_id, trouble);
                }
            }
        }
        // The files the account does not have as they are here: read once for the whole listing.
        let noted = super::only_here::noted_conn(&tx)?;

        let (filter, bind): (&str, Option<(&str, bool)>) = match container {
            FpContainer::Root => ("f.parent_id IS NULL AND f.status != 'trashing'", None),
            FpContainer::Trash => ("f.status = 'trashing'", None),
            FpContainer::Shared => (
                "f.parent_id IS NULL AND f.namespace = 'shared_with_me' AND f.status != 'trashing'",
                None,
            ),
            FpContainer::Folder(id) => {
                let trashed = tx
                    .query_row("SELECT status FROM files WHERE file_id = ?1", params![id], |row| {
                        row.get::<_, String>(0)
                    })
                    .optional()?
                    .is_some_and(|status| FileStatus::from_str(&status) == FileStatus::Trashing);
                (
                    "f.parent_id = ?1 AND (?2 OR f.status != 'trashing')",
                    Some((id, trashed)),
                )
            }
        };
        // The ids of a part are chosen first: the counts and the parent's state are then read for that part only.
        let mut stmt = tx.prepare_cached(&match limit {
            Some(_) => format!(
                "SELECT {LISTED_COLUMNS} FROM files f WHERE f.file_id IN (
                     SELECT f.file_id FROM files f WHERE ({filter}) AND (?3 IS NULL OR f.file_id > ?3)
                     ORDER BY f.file_id LIMIT ?4)"
            ),
            None => format!("SELECT {LISTED_COLUMNS} FROM files f WHERE {filter}"),
        })?;
        let map = |row: &rusqlite::Row<'_>| -> rusqlite::Result<FpListedRow> {
            let entry = FileEntry {
                file_id: row.get(0)?,
                path: row.get(1)?,
                status: FileStatus::from_str(&row.get::<_, String>(2)?),
                size_bytes: row.get(3)?,
                modified_at: row.get(4)?,
                content_hash: row.get(5)?,
                remote_updated_at: row.get(6)?,
                parent_id: row.get(7)?,
                item_kind: ItemKind::from_str(&row.get::<_, String>(8)?),
            };
            let contract = FileContractState {
                file_id: entry.file_id.clone(),
                namespace: Namespace::from_str(&row.get::<_, String>(9)?),
                parent_id: entry.parent_id.clone(),
                shared_root_id: row.get(10)?,
                share_id: row.get(11)?,
                owner_email: row.get(23)?,
                permission_bits: row.get(12)?,
                item_kind: entry.item_kind.clone(),
                content_type: row.get(13)?,
                current_version: row.get(14)?,
                current_object_version_id: row.get(15)?,
                local_base_version: row.get(16)?,
                local_hash: row.get(17)?,
                cache_path: row.get(18)?,
                cache_bytes: row.get(19)?,
                pin_state: PinState::from_str(&row.get::<_, String>(20)?),
                inherited_pin_state: PinState::from_str(&row.get::<_, String>(21)?),
                last_sync_at: row.get(22)?,
            };
            let held = match row.get::<_, Option<String>>(24)? {
                Some(write_id) => Some(crate::write_token::HeldWrite {
                    write_id,
                    base: row.get::<_, i64>(25)?,
                    version: row.get(26)?,
                    object_version_id: row.get(27)?,
                }),
                None => None,
            };
            let version_filled = row.get::<_, i64>(28)? != 0;
            let child_count: Option<i64> = row.get(29)?;
            let parent_trashing = row
                .get::<_, Option<String>>(30)?
                .is_some_and(|status| FileStatus::from_str(&status) == FileStatus::Trashing);
            let (unparked_finder_upload, parked_finder_upload) =
                uploads.get(&entry.file_id).copied().unwrap_or_default();
            let send_trouble = troubles
                .get(&entry.file_id)
                .copied()
                .or_else(|| noted.contains(&entry.file_id).then_some(SendTrouble::OnlyHere));
            #[cfg(not(any(test, feature = "test-support")))]
            let _ = version_filled;
            Ok(FpListedRow {
                entry,
                presentation: ItemPresentation {
                    contract,
                    held,
                    held_write_queued: false,
                    unparked_finder_upload,
                    parked_finder_upload,
                    name_unreadable: row.get(31)?,
                    #[cfg(any(test, feature = "test-support"))]
                    version_filled,
                },
                child_count,
                parent_trashing,
                send_trouble,
            })
        };
        let mut listed: Vec<FpListedRow> = match (limit, bind) {
            (Some(limit), bind) => {
                let id = bind.map(|(id, _)| id);
                let trashed = bind.is_some_and(|(_, trashed)| trashed);
                stmt.query_map(params![id, trashed, after, limit], map)?
                    .collect::<Result<_>>()?
            }
            (None, Some((id, trashed))) => stmt.query_map(params![id, trashed], map)?.collect::<Result<_>>()?,
            (None, None) => stmt.query_map([], map)?.collect::<Result<_>>()?,
        };
        drop(stmt);
        // Only a row with a held write asks whether an op carries it (rare, and `idx_operation_queue_write_id`).
        for row in &mut listed {
            if let Some(held) = &row.presentation.held {
                row.presentation.held_write_queued = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM operation_queue WHERE write_id = ?1)",
                    params![held.write_id],
                    |r| r.get(0),
                )?;
            }
        }
        tx.commit()?;
        let next = match limit {
            Some(limit) if listed.len() >= limit as usize => {
                listed.iter().map(|row| row.entry.file_id.as_str()).max().map(str::to_string)
            }
            _ => None,
        };
        Ok((listed, next))
    }
}
