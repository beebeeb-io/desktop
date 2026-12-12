//! LD-0113 Task D4: the backup pass's server side of the tree (`BackupHost::{device_tree, ensure_folder,
//! move_file}`): listing, folder creates and moves under `Backups/<device>/<category>`. Every request goes through
//! the backup client (`X-Beebeeb-Origin: backup`, spec Amendment 8), never through the app's mutation commands, so
//! the protection layer (`check_app_mutation`, `check_drive_mutation`) is never on the way (it guards the drive
//! surface; the engine's own placeholder changes pass it as `by_this_process`). Names are sealed and opened on this
//! device only; the logs carry ids and counts.

use super::*;
use beebeeb_core::backup::RebuildClock;

/// The most entries one backup listing reads before it stops and reports itself partial (core then marks nothing
/// removed elsewhere from it).
pub const BACKUP_LISTING_CAP: usize = 200_000;

/// One live child of a folder, its name opened on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupChild {
    pub id: String,
    /// `None` when the name cannot be opened (yet): live by its id, never matched by name.
    pub name: Option<String>,
    pub is_folder: bool,
    pub size: u64,
    /// The server's `uploaded_at` (else `updated_at`), in Unix ms.
    pub uploaded_at_ms: i64,
    /// How many chunks the file's current version has (a small file's read, the device manifest's).
    pub chunk_count: u32,
    /// The content record of a file's sealed name (its format pin and version commitment), opened on this
    /// device: what a read of the file's content is checked against. `None` for a folder and for a name
    /// that does not open as a file's.
    pub record: Option<crate::content_record::ContentRecord>,
}

/// A folder the backup knows by id, as the server has it now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupFolderState {
    Live,
    /// Trashed, or no longer there (404, 410).
    Gone,
}

/// Of two clocks of the same listing, the measured one with the smaller margin; a measured clock always beats
/// `RebuildClock::UNKNOWN`.
pub fn tighter_clock(a: RebuildClock, b: RebuildClock) -> RebuildClock {
    match (a.offset_ms, b.offset_ms) {
        (Some(_), Some(_)) if b.margin_ms < a.margin_ms => b,
        (Some(_), _) => a,
        (None, _) => b,
    }
}

pub(super) fn timestamp_ms(entry: &serde_json::Value) -> i64 {
    ["uploaded_at", "updated_at"]
        .iter()
        .find_map(|field| entry[*field].as_str())
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map_or(0, |at| at.timestamp_millis())
}

/// RE3-a: the account's whole live tree from ONE `GET /sync/snapshot`, its rows indexed by parent. A full listing of a
/// backup reads its subtree from here instead of one `GET /files` per folder (0.9.0 made ~2,700 of those every 10
/// minutes). `seq_id` is the op cursor the snapshot was read at: `/sync/ops?since=seq_id` says what changed after it.
pub struct BackupSnapshot {
    pub seq_id: i64,
    by_parent: std::collections::HashMap<String, Vec<serde_json::Value>>,
    /// dm-111: built from the local state DB (names already open, no content records): the rows by parent, and the
    /// ids the mirror holds.
    local: Option<LocalTree>,
}

struct LocalTree {
    by_parent: std::collections::HashMap<String, Vec<BackupChild>>,
    known: std::collections::HashSet<String>,
}

impl BackupSnapshot {
    /// Index a snapshot's nodes by parent; a trashed row (the server lists none) and a row with no id are left out.
    pub fn new(seq_id: i64, nodes: Vec<serde_json::Value>) -> Self {
        let mut by_parent: std::collections::HashMap<String, Vec<serde_json::Value>> = Default::default();
        for node in nodes {
            if node["is_trashed"].as_bool() == Some(true) || node["id"].as_str().is_none() {
                continue;
            }
            if let Some(parent) = node["parent_id"].as_str() {
                by_parent.entry(parent.to_string()).or_default().push(node);
            }
        }
        Self {
            seq_id,
            by_parent,
            local: None,
        }
    }

    /// dm-111: the tree the local mirror holds, current to op cursor `seq_id`. A row's `path` ends in its name.
    pub fn from_local(seq_id: i64, rows: Vec<(String, String, Option<String>, bool, i64, i64)>) -> Self {
        let mut by_parent: std::collections::HashMap<String, Vec<BackupChild>> = Default::default();
        let mut known = std::collections::HashSet::new();
        for (id, path, parent, is_folder, size, updated_secs) in rows {
            known.insert(id.clone());
            let Some(parent) = parent else { continue };
            let name = local_name(&path);
            by_parent.entry(parent).or_default().push(BackupChild {
                id,
                name,
                is_folder,
                size: size.max(0) as u64,
                uploaded_at_ms: updated_secs.saturating_mul(1000),
                chunk_count: 0,
                record: None,
            });
        }
        Self {
            seq_id,
            by_parent: Default::default(),
            local: Some(LocalTree { by_parent, known }),
        }
    }

    /// Does this snapshot know `id` as an item (a local one holds only what the mirror has)? A remote one is whole.
    pub fn knows(&self, id: &str) -> bool {
        self.local.as_ref().is_none_or(|local| local.known.contains(id))
    }
}

/// The last segment of a mirror row's local path: Windows paths end in a name after a `\\`, others after a `/`.
fn local_name(path: &str) -> Option<String> {
    let separators: &[char] = if cfg!(windows) { &['/', '\\'] } else { &['/'] };
    path.rsplit(separators)
        .next()
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod local_name_tests {
    use super::*;

    #[test]
    fn a_row_matches_by_its_server_name_whatever_its_local_path_looks_like() {
        let row = |path: &str| ("f1".to_string(), path.to_string(), Some("p".to_string()), false, 1, 1);
        let snapshot = BackupSnapshot::from_local(1, vec![row("Backups/dev/report.txt")]);
        let kids = &snapshot.local.as_ref().unwrap().by_parent["p"];
        assert_eq!(kids[0].name.as_deref(), Some("report.txt"));
        let windows = local_name("C:\\Users\\sam\\Beebeeb\\Backups\\dev\\report.txt");
        if cfg!(windows) {
            assert_eq!(windows.as_deref(), Some("report.txt"));
        }
    }
}

/// A snapshot row's stamp. The snapshot carries no `uploaded_at` (RE3-a), and `created_at`/`updated_at` are not the
/// current version's upload time, so a listing read from it is NEVER used to rebuild records (that reads the pages).
fn snapshot_stamp_ms(entry: &serde_json::Value) -> i64 {
    ["created_at", "uploaded_at", "updated_at"]
        .iter()
        .find_map(|field| entry[*field].as_str())
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
        .map_or(0, |at| at.timestamp_millis())
}

impl EngineBridge {
    /// One listed row as a [`BackupChild`], its name (and a file's content record) opened on this device.
    fn backup_child(&self, id: &str, entry: &serde_json::Value, uploaded_at_ms: i64) -> BackupChild {
        let is_folder = entry["is_folder"].as_bool() == Some(true);
        BackupChild {
            id: id.to_string(),
            name: self.open_backup_name(id, entry["name_encrypted"].as_str()),
            record: (!is_folder)
                .then(|| self.open_backup_record(id, entry["name_encrypted"].as_str()))
                .flatten(),
            is_folder,
            size: entry["size_bytes"].as_u64().unwrap_or(0),
            uploaded_at_ms,
            chunk_count: entry["chunk_count"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0),
        }
    }

    /// RE3-a: the account's whole live tree in ONE request (`GET /sync/snapshot`), for a full listing of a backup.
    ///
    /// dm-111: built from the local state DB when it holds a tree (no request at all); the server's snapshot only
    /// when the mirror was never bootstrapped or `remote` asks for it.
    pub async fn backup_snapshot(&self) -> Result<BackupSnapshot, EngineError> {
        if let Ok(Some((cursor, rows))) = self.db().backup_tree_rows() {
            return Ok(BackupSnapshot::from_local(cursor, rows));
        }
        self.backup_snapshot_remote().await
    }

    /// The server's snapshot (`GET /sync/snapshot`): for a backup folder the local mirror does not hold.
    pub async fn backup_snapshot_remote(&self) -> Result<BackupSnapshot, EngineError> {
        let snapshot = self.backup_api().sync_snapshot_for_backup().await?;
        Ok(BackupSnapshot::new(snapshot.seq_id, snapshot.nodes))
    }

    /// The live children of `parent` in `snapshot`, names opened on this device. A snapshot is whole, so this is
    /// complete.
    pub fn backup_children_in(&self, snapshot: &BackupSnapshot, parent: &str) -> Vec<BackupChild> {
        if let Some(local) = &snapshot.local {
            return local.by_parent.get(parent).cloned().unwrap_or_default();
        }
        snapshot.by_parent.get(parent).map_or_else(Vec::new, |rows| {
            rows.iter()
                .filter_map(|row| Some(self.backup_child(row["id"].as_str()?, row, snapshot_stamp_ms(row))))
                .collect()
        })
    }

    /// RE3-a: the account's ops after `since` (`GET /sync/ops`, one page): what a cached backup listing checks
    /// before it is used again.
    pub async fn backup_ops_since(&self, since: i64) -> Result<crate::api_client::SyncOps, EngineError> {
        Ok(self.backup_api().sync_ops(since).await?)
    }

    pub(super) fn open_backup_name(&self, id: &str, name_encrypted: Option<&str>) -> Option<String> {
        let (key, _) = owned_key_and_pin(&self.db, self.api.master_key(), id).ok()?;
        beebeeb_core::encrypt::decrypt_name_with_key(&key, name_encrypted?)
    }

    /// The content record of a listed backup FILE's sealed name, authenticated under the item's own key (core's
    /// file-metadata reader: a plaintext name carries no record).
    pub(super) fn open_backup_record(
        &self,
        id: &str,
        name_encrypted: Option<&str>,
    ) -> Option<crate::content_record::ContentRecord> {
        let (key, _) = owned_key_and_pin(&self.db, self.api.master_key(), id).ok()?;
        beebeeb_core::encrypt::decrypt_file_metadata_with_key(&key, name_encrypted?)
            .ok()
            .map(|opened| crate::content_record::ContentRecord::of(&opened))
    }

    /// Every live child of `parent`, every page read. `complete` is `false` when a page cursor repeated, the cap
    /// was reached, or a page was cut short: the caller then lists what it has and claims nothing about the rest.
    pub async fn backup_list_children(&self, parent: &str) -> Result<(Vec<BackupChild>, bool), EngineError> {
        let (children, complete, _) = self.backup_list_children_clocked(parent).await?;
        Ok((children, complete))
    }

    /// [`Self::backup_list_children`] with the listing's clock (LD-0123): every page measures the device's offset
    /// from the server's `Date` header, and the measurement with the smallest margin is kept (each bounds the same
    /// offset; the shortest round trip bounds it tightest). No page measured: `RebuildClock::UNKNOWN`.
    pub async fn backup_list_children_clocked(
        &self,
        parent: &str,
    ) -> Result<(Vec<BackupChild>, bool, RebuildClock), EngineError> {
        let mut children = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = std::collections::HashSet::new();
        let mut clock = RebuildClock::UNKNOWN;
        loop {
            let (page, page_clock) = self
                .backup_api()
                .list_owned_folder_page_clocked(parent, cursor.as_deref())
                .await?;
            clock = tighter_clock(clock, page_clock);
            let Some(files) = page["files"].as_array() else {
                return Ok((children, false, clock));
            };
            for entry in files {
                let Some(id) = entry["id"].as_str() else {
                    return Ok((children, false, clock));
                };
                if entry["is_trashed"].as_bool() == Some(true) {
                    continue;
                }
                children.push(self.backup_child(id, entry, timestamp_ms(entry)));
            }
            if children.len() >= BACKUP_LISTING_CAP {
                return Ok((children, false, clock));
            }
            match &page["next_cursor"] {
                serde_json::Value::String(next) if !next.is_empty() && seen.insert(next.clone()) => {
                    cursor = Some(next.clone())
                }
                serde_json::Value::Null => return Ok((children, true, clock)),
                _ => return Ok((children, false, clock)),
            }
        }
    }

    /// LD-0139 (spec Amendments 12c and 12d): the notice check a backup pass starts with: EVERY page of the backup
    /// notices from `since_ms` on (server clock), following `next_cursor` until it is null. The clock and `Date` are
    /// the first page's (`crate::backup::stop::first_page`). A failure on any page, a cursor seen twice, or more than
    /// `MAX_NOTICE_PAGES` pages fails the whole check (core's `CheckFailed`: no pass runs), in words with no server
    /// text; a partial listing is never handed to core.
    pub async fn backup_notice_check(&self, since_ms: i64) -> Result<crate::backup::stop::NoticeCheck, String> {
        self.backup_notice_check_capped(since_ms, crate::backup::stop::MAX_NOTICE_PAGES)
            .await
    }

    /// [`Self::backup_notice_check`] reading at most `max_pages` pages (review 2026-11-08: a server that keeps
    /// answering new cursors ends in a failed check, not a tick that never returns).
    pub async fn backup_notice_check_capped(
        &self,
        since_ms: i64,
        max_pages: usize,
    ) -> Result<crate::backup::stop::NoticeCheck, String> {
        let failed = |page: usize| {
            move |error: anyhow::Error| {
                let error = EngineError::from(error);
                format!("the notices request failed on page {page} ({})", error_category(&error))
            }
        };
        let api = self.backup_api();
        let (body, clock, server_now_ms) = api.list_backup_notices_page(since_ms, None).await.map_err(failed(1))?;
        let (mut check, mut next) = crate::backup::stop::first_page(&body, clock, server_now_ms, since_ms)?;
        let mut seen = std::collections::HashSet::new();
        let mut page = 1;
        while let Some(cursor) = next {
            page += 1;
            if page > max_pages {
                return Err(format!("the notices listing has more than {max_pages} pages"));
            }
            if !seen.insert(cursor.clone()) {
                return Err(format!("the notices listing repeated a page at page {page}"));
            }
            let (body, _, _) = api
                .list_backup_notices_page(since_ms, Some(&cursor))
                .await
                .map_err(failed(page))?;
            let (notices, after) = crate::backup::stop::read_page(&body)?;
            check.notices.extend(notices);
            next = after;
        }
        Ok(check)
    }

    /// Whether the folder `id` is live: `GET /files/{id}`, trashed or 404/410 is gone. Any other failure is an error,
    /// never "gone" (a turn-off from a network error would be a silent loss of the backup).
    pub async fn backup_folder_state(&self, id: &str) -> Result<BackupFolderState, EngineError> {
        match self.backup_api().get_file(id).await {
            Ok(file) if file["is_trashed"].as_bool() == Some(true) => Ok(BackupFolderState::Gone),
            Ok(_) => Ok(BackupFolderState::Live),
            Err(error) if matches!(error_http_status(&error), Some(404 | 410)) => Ok(BackupFolderState::Gone),
            Err(error) => Err(error.into()),
        }
    }

    /// `BackupHost::ensure_folder`: the live folder `name` under `parent`, else a new one with a minted id and the
    /// name sealed for it. The listing match is exact (the pass folds names itself where the platform does).
    pub async fn backup_ensure_folder(&self, parent: &str, name: &str) -> Result<String, EngineError> {
        let (children, complete) = self.backup_list_children(parent).await?;
        let mut existing: Vec<&BackupChild> = children
            .iter()
            .filter(|c| c.is_folder && c.name.as_deref() == Some(name))
            .collect();
        existing.sort_by(|a, b| a.id.cmp(&b.id));
        if let Some(found) = existing.first() {
            return Ok(found.id.clone());
        }
        // Review (2026-11-07): a folder missing from a partial listing may be there (the old mirror's
        // `TestPC/Pictures`); creating one would start a second folder of that name and upload it all again.
        if !complete {
            return Err(
                anyhow::anyhow!("backup_listing_incomplete: the folder is not created from a partial listing").into(),
            );
        }
        self.backup_create_folder(parent, name).await
    }

    /// A new folder `name` under `parent`, with an id minted here and its name sealed for it. Never adopts an existing
    /// folder of that name: a device folder named like another device's is that device's (core's identity rule).
    pub async fn backup_create_folder(&self, parent: &str, name: &str) -> Result<String, EngineError> {
        let id = self.backup_new_folder_id()?;
        self.backup_create_folder_as(parent, name, &id).await?;
        Ok(id)
    }

    /// A new item id for a backup folder, minted as every id this device makes, so its folder can be recorded before
    /// it is created ([`Self::backup_create_folder_as`]).
    pub fn backup_new_folder_id(&self) -> Result<String, EngineError> {
        let master = beebeeb_core::kdf::MasterKey::from_bytes(*self.api.master_key());
        Ok(beebeeb_core::item_id::NewItemId::owner(&master)?.as_str().to_string())
    }

    /// [`Self::backup_create_folder`] with the id `id` ([`Self::backup_new_folder_id`]).
    pub async fn backup_create_folder_as(&self, parent: &str, name: &str, id: &str) -> Result<(), EngineError> {
        let sealed = owned_metadata_for_name(&self.db, self.api.master_key(), id, name, None)?;
        let created = self.backup_api().create_folder(&sealed, Some(parent), Some(id)).await?;
        if created["id"].as_str() != Some(id) {
            return Err(anyhow::anyhow!(
                "server_changed_item_id: the folder create did not answer with the id this device chose"
            )
            .into());
        }
        tracing::info!(folder_id = %id, "backup: folder created");
        Ok(())
    }

    /// `BackupHost::move_file`: move and rename the server file `id` (its name sealed again for its own id).
    pub async fn backup_move_file(&self, id: &str, new_parent: &str, new_name: &str) -> Result<(), EngineError> {
        let mime = beebeeb_core::media::guess_mime_type(new_name);
        // The row's CURRENT record, from the server's row: the new name carries its pin and its version commitment,
        // so the file's content stays readable under it (this device holds no key record of a backup row).
        let (key, record, _) = self.backup_row_material(id).await?;
        let sealed = record.seal_name(&key, new_name, mime)?;
        self.backup_api()
            .update_metadata(id, Some(&sealed), crate::api_client::ParentChange::Folder(new_parent))
            .await?;
        tracing::info!(file_id = %id, "backup: file moved");
        Ok(())
    }
}
