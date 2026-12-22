//! A rename or move the system hands over without contents: the item gets its new place here at once, in the
//! transaction that queues the change for the server, so the reply names the place Finder already shows.
//!
//! Owns: which rename or move is queued, which changes nothing, and which cannot be (the reply then names the item's
//! real place, and the system puts it back there).
//! Must not: queue contents (`finder_edit.rs`), or touch anything on disk.
//! Tests: engine_bridge/tests/finder_move.rs

use super::*;

/// One rename or move at a time: a file's new path is built from its folder's row, which another one may be moving.
static PLACING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The most folders the walk to the top reads (a path has fewer; a cycle in the rows never ends).
const MOST_LEVELS: usize = 512;

/// The `/`-joined folder part of `path`, without slashes at either end.
fn folder_of(path: &str) -> &str {
    path.trim_matches('/').rsplit_once('/').map_or("", |(folder, _)| folder)
}

impl EngineBridge {
    /// The File Provider's rename or move of an item that has a row. A tag or a date alone names the item's own place
    /// and queues nothing.
    pub(super) fn queue_finder_place(
        &self,
        target: FinderWriteTarget,
        present_as: Option<String>,
    ) -> anyhow::Result<FpWrite> {
        if self.is_stopping() {
            return Err(anyhow::anyhow!(
                "engine is stopping; refusing to enqueue a new local write"
            ));
        }
        let _turn = PLACING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let placed = |outcome| FpWrite {
            outcome,
            token: None,
            present_as: present_as.clone(),
        };
        let file_id = target
            .file_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("Finder modify callback did not include a file id"))?;
        let Some(row) = self.db.get_file(&file_id)? else {
            if is_ignored_finder_name(&target.filename) {
                return Ok(FpWrite::plain(ignored_finder_item(&target.filename)));
            }
            return Err(anyhow::Error::new(UnknownItem {
                requested_id: present_as.unwrap_or(file_id),
            }));
        };
        let in_trash = |id: &str| crate::state_db::is_file_provider_trash(id);
        if row.status == FileStatus::Trashing || target.parent_id.as_deref().is_some_and(in_trash) {
            return Err(anyhow::Error::new(ItemInTrash));
        }
        let leaf = row.path.trim_matches('/').rsplit('/').next().unwrap_or_default();
        let same_name = target.filename == leaf;
        if !same_name && is_ignored_finder_name(&target.filename) {
            return Ok(FpWrite::plain(ignored_finder_item(&target.filename)));
        }
        let same_parent = target.parent_id == row.parent_id;
        if same_name && same_parent {
            return Ok(placed(where_it_is(file_id, "unchanged place; nothing to send")));
        }

        let item_contract = self.ensure_item_allows_shared_write(&file_id, "modify")?;
        self.refuse_protected_drive_change(&file_id, &target, item_contract.as_ref())?;
        let folder = if same_parent {
            folder_of(&row.path).to_string()
        } else {
            match self.folder_to_move_into(&file_id, target.parent_id.as_deref())? {
                Some(folder) => folder,
                None => {
                    tracing::warn!(
                        file_id = %file_id,
                        "a move into a folder that is gone, in the Trash or inside the item: the item stays where it is"
                    );
                    return Ok(placed(where_it_is(file_id, "the folder takes no items; not moved")));
                }
            }
        };
        let mut new_path = match folder.as_str() {
            "" => target.filename.clone(),
            folder => format!("{folder}/{}", target.filename),
        };
        if row.path.starts_with('/') {
            new_path.insert(0, '/');
        }
        self.enqueue_placed(target, file_id, item_contract, &row.path, &new_path, !same_name)
            .map(placed)
    }

    /// The path of the folder `parent_id` (`""`: the top level) when `file_id` can move into it. `None`: it has no row,
    /// is a file, is in the Trash itself or through a folder above it, or is `file_id` or inside it (the server's side
    /// can have moved the folder there meanwhile).
    fn folder_to_move_into(&self, file_id: &str, parent_id: Option<&str>) -> anyhow::Result<Option<String>> {
        let Some(parent_id) = parent_id else {
            return Ok(Some(String::new()));
        };
        let Some(folder) = self.db.get_file(parent_id)? else {
            return Ok(None);
        };
        if !folder.is_dir() {
            return Ok(None);
        }
        self.ensure_item_allows_shared_write(parent_id, "modify")?;
        let path = folder.path.trim_matches('/').to_string();
        let mut above = Some(folder);
        for _ in 0..MOST_LEVELS {
            let Some(level) = above else {
                return Ok(Some(path));
            };
            if level.file_id == file_id || level.status == FileStatus::Trashing {
                return Ok(None);
            }
            above = match level.parent_id.as_deref() {
                Some(next) => self.db.get_file(next)?,
                None => None,
            };
        }
        Ok(None)
    }
}

/// Nothing queued: the reply reads the item back from its row.
fn where_it_is(file_id: String, message: &str) -> FinderWriteOutcome {
    FinderWriteOutcome::Queued {
        op_id: "unchanged".to_string(),
        file_id: Some(file_id),
        kind: OperationKind::RenameFile,
        ignored: false,
        message: message.to_string(),
    }
}
