//! `local_classify` — the `EngineBridge` impl for local path classification and held/tracked edits, split out of `engine_bridge.rs`.

use super::*;
use crate::unknown_check::EntryIdentity;

/// RC2-4: at most this many files are checked a tick after a rebuild ([`EngineBridge::check_after_rebuild`]).
pub const REBUILT_CHECKS_PER_TICK: usize = 20;

/// RC2-4: about this many bytes are downloaded a tick for that check (one file at least, whatever its size).
pub const REBUILT_CHECK_BYTES_PER_TICK: u64 = 256 * 1024 * 1024;

/// RC2-4: what one tick of the rebuild's check did. Counts only.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RebuiltCheckPass {
    /// A check is still owed after this tick.
    pub owed: bool,
    /// Files found to be the account's current version: agreed now.
    pub agreed: usize,
    /// Files found different: held, both versions kept.
    pub differing: usize,
    /// Files left for a later tick.
    pub left: usize,
}

/// Whose entry is at `path`, and whether Windows reports it in sync (`None`: not a placeholder), in one read.
pub(super) fn entry_state(path: &Path) -> (EntryIdentity, Option<bool>) {
    #[cfg(all(target_os = "windows", not(test)))]
    {
        use crate::unknown_check::PlatformView;
        match crate::windows_cf::placeholders::platform_view(path) {
            PlatformView::Missing | PlatformView::PlainFile => (EntryIdentity::NotPlaceholder, None),
            PlatformView::Unreadable => (EntryIdentity::Unreadable, None),
            PlatformView::Placeholder { in_sync, identity, .. } => {
                (identity.map_or(EntryIdentity::Nameless, EntryIdentity::Names), Some(in_sync))
            }
        }
    }
    #[cfg(all(target_os = "windows", test))]
    {
        (
            crate::unknown_check::entry_identity_at(path),
            crate::windows_cf::placeholders::placeholder_in_sync(path),
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        (crate::unknown_check::entry_identity_at(path), None)
    }
}

enum RebuiltVerdict {
    Agreed,
    Differs,
    Later,
}

impl EngineBridge {
    #[cfg(any(test, feature = "test-support"))]
    pub fn classify_local_path(&self, sync_root: &Path, path: &Path) -> Option<FinderWriteTarget> {
        match self.classify_local_path_verdict(sync_root, path) {
            LocalPathVerdict::Write(target) => Some(target),
            LocalPathVerdict::Settled | LocalPathVerdict::NotRead | LocalPathVerdict::Skip => None,
        }
    }

    /// Single, parent-aware classifier shared by every local-write trigger
    /// (the retired `notify` watcher *and* the Windows Cloud Files NOTIFY
    /// callbacks). Given an absolute on-disk `path` under `sync_root`, it
    /// decides whether `path` is a *genuinely-new* user file that should be
    /// uploaded, and if so returns a ready-to-queue [`FinderWriteTarget`] with
    /// `parent_id` resolved from the path's parent directory.
    ///
    /// It runs the three feedback-loop filters, in order, so a download / a
    /// hydration / an engine-internal write is NEVER mistaken for a new upload:
    ///
    /// 1. **Engine-internal paths + OS junk** — anything under `<root>/.beebeeb/`,
    ///    the `<root>/.beebeeb-sync.lock`, any `.beebeeb` path component, and the
    ///    ignored-name set ([`is_ignored_finder_name`]: `~$…`, `desktop.ini`, `.tmp`,
    ///    …). These are writes the engine itself (or the OS) makes constantly. An unfinished name (`.tmp`, `.part`)
    ///    counts for a new file only: at the place of an item it is that item's edit.
    /// 2. **Cloud Files placeholders** (Windows only) — a reparse point under the
    ///    sync root is something WE minted (placeholder seed or post-upload
    ///    convert). Hydration fills a placeholder's data stream WITHOUT clearing
    ///    its reparse-point attribute, so a hydration-write still trips this guard
    ///    and never re-uploads. Checked via
    ///    [`crate::windows_cf::placeholders`]'s `is_cloud_placeholder`.
    /// 3. **Already a known server file** (authoritative) — the item its placeholder
    ///    names (0.9.4), else the row whose entry is at the path. A row means the file already
    ///    lives on the server (cloud-only / downloading / local / uploading), so a write to it
    ///    is a hydration or a re-download, NOT a new creation. Only a file of no item survives.
    ///
    /// `parent_id` resolution (nested uploads): for a survivor at
    /// `<parent_dir>/<name>`, the parent directory's server folder id is looked
    /// up by its server-relative path. A root-level file resolves to `None`; a
    /// nested file resolves to `Some(<parent folder file_id>)` so the upload
    /// lands in the right server folder. 0.9.4: a folder that cannot be named yet is asked for
    /// again, never replaced by the top level; the file is listed while it waits.
    ///
    /// Returns [`LocalPathVerdict::Skip`] when `path` is not a regular file, is filtered out, or the
    /// DB lookup fails (fail-closed: a lookup error skips the upload rather than
    /// risk a spurious one), and [`LocalPathVerdict::NotRead`] when the file is there and could not be
    /// read now. Cross-platform so it type-checks everywhere; only the Windows triggers call it. Task 2229: also tells a tracked file that needs nothing while
    /// its row and its bytes stay as they are ([`LocalPathVerdict::Settled`]).
    ///
    /// 0.9.4: an edit goes to the item under its ROW's name and folder, whatever the entry is still called here, and a
    /// new file gets the path its folder has in the account.
    pub fn classify_local_path_verdict(&self, sync_root: &Path, path: &Path) -> LocalPathVerdict {
        let mut not_sent = None;
        let verdict = self.classify_entry(sync_root, path, &mut not_sent);
        if let Some(rel) = relative_db_path(sync_root, path) {
            not_sent_here::looked_at(path, &rel, not_sent, now_secs());
        }
        verdict
    }

    /// The scan settled the file at `path` without a look: the person need not hear of it (any more).
    pub(crate) fn nothing_holds_back(&self, sync_root: &Path, path: &Path) {
        if let Some(rel) = relative_db_path(sync_root, path) {
            not_sent_here::looked_at(path, &rel, None, now_secs());
        }
    }

    /// [`Self::classify_local_path_verdict`]; `not_sent`: why the person must hear of a file no row can hold.
    fn classify_entry(&self, sync_root: &Path, path: &Path, not_sent: &mut Option<NotSentHere>) -> LocalPathVerdict {
        // The file may have been deleted/renamed during a debounce window — if
        // it is no longer a regular file there is nothing to upload.
        #[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
        let len = match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_file() => m.len(),
            Ok(m) => {
                let file_type = m.file_type();
                tracing::debug!(
                    is_dir = file_type.is_dir(),
                    is_symlink = file_type.is_symlink(),
                    "classify_local_path: rejected non-regular file"
                );
                return LocalPathVerdict::Skip;
            }
            Err(e) => {
                tracing::debug!(
                    error = %e,
                    "classify_local_path: stat failed; skipping"
                );
                return if crate::watcher::is_there_unread(&e) {
                    LocalPathVerdict::NotRead
                } else {
                    LocalPathVerdict::Skip
                };
            }
        };

        // Filter 1 — engine-internal paths + OS junk.
        if path_is_engine_internal(sync_root, path) {
            tracing::debug!("classify_local_path: rejected engine-internal path");
            return LocalPathVerdict::Skip;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else {
            tracing::debug!("classify_local_path: rejected path with non-utf8 filename");
            return LocalPathVerdict::Skip;
        };
        // An ending alone (`.part`, `~`) leaves out a new file, not an edit or a move of an item that has the name.
        let only_an_edit = is_ignored_finder_name(&file_name);
        if only_an_edit
            && !(is_left_out_only_when_new(&file_name)
                && (self.a_file_of_the_account_is_at(sync_root, path) || self.is_a_moved_file(sync_root, path, &file_name)))
        {
            // An item that got such a name while nobody watched: it is not sent, and the person hears of it. Not an original
            // whose copy is made already, nor one of which that cannot be read.
            if is_left_out_only_when_new(&file_name)
                && self.item_without_its_entry(sync_root, path).is_some()
                && relative_db_path(sync_root, path)
                    .is_some_and(|rel| matches!(self.db.is_kept_original_pending(&rel), Ok(false)))
            {
                *not_sent = Some(NotSentHere::UnfinishedName);
            }
            // One a program left in the folder of several shares keeps them together: the person sees which file it is.
            if is_left_out_only_when_new(&file_name)
                && crate::unknown_check::entry_identity_at(path) == EntryIdentity::NotPlaceholder
                && matches!(self.shares_around(sync_root, path), Ok(SharesIn::Several))
            {
                *not_sent = Some(NotSentHere::TwoShares);
            }
            tracing::debug!("classify_local_path: rejected ignored/temp filename");
            return LocalPathVerdict::Skip;
        }

        // Filter 3 (authoritative) — already a known server file? Then it is not a new
        // upload. Task 1640: it may be an edit of that file; `classify_tracked_edit` decides
        // from the content this device last agreed with the server on, before filter 2, which
        // rejects every placeholder (a synced file is one). `rel` is where the entry is on disk, which is not always
        // where its row says (`state_db::moved_places`).
        let Some(rel) = relative_db_path(sync_root, path) else {
            tracing::debug!(
                sync_root = %sync_root.display(),
                "classify_local_path: rejected path outside sync root"
            );
            return LocalPathVerdict::Skip;
        };
        // Task 1640 (review N13): an original whose kept copy is made but which is not removed
        // yet (it was in use) is never sent: a later tick removes it.
        if self.db.is_kept_original_pending(&rel).unwrap_or(false) {
            tracing::debug!("classify_local_path: rejected an original whose copy is kept");
            return LocalPathVerdict::Skip;
        }
        // Task 2204 S0.4: a file at the path a Windows rename vacated waits until that rename is
        // sent: it may be a safe save's new bytes, which fold back onto the original. The rename holds the row's path,
        // and where the entry was when that was another place.
        let vacated = self.db.is_vacated_by_pending_rename(&rel).and_then(|vacated| {
            if vacated.is_some() {
                return Ok(vacated);
            }
            let row_side = self.db.row_path_at_disk(&rel)?;
            if row_side != rel
                && let Some(waits) = self.db.is_vacated_by_pending_rename(&row_side)?
            {
                return Ok(Some(waits));
            }
            self.db.is_old_place_vacated_by_pending_rename(&rel)
        });
        if let Some(waits) = vacated.unwrap_or(Some(false)) {
            // The rename of somebody else's file is not sent while a new file is here (`a_save_is_no_rename`), which can be
            // for good (an own item's only while the file here cannot be read): the person sees the file. Not an item's
            // entry: that is no new file.
            if waits && !matches!(entry_state(path).0, EntryIdentity::Names(_) | EntryIdentity::Nameless) {
                *not_sent = Some(NotSentHere::NoFolder);
            }
            tracing::debug!("classify_local_path: the path a pending rename vacated; skipped this pass");
            return LocalPathVerdict::Skip;
        }
        let rows = match self.db.file_rows_at_disk(&rel) {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "classify_local_path: the rows at a path could not be read; skipping to be safe");
                return LocalPathVerdict::Skip;
            }
        };
        // The one live row of a file that is not wholly on this PC: none of its bytes can be sent, so whose entry it is
        // is not asked (an open per online-only file). Asked all the same until one whole walk knows every place, and
        // when it is not as long as the row's file: two files may have changed places while the app was closed.
        #[cfg(target_os = "windows")]
        if let [row] = rows.as_slice()
            && row.status != FileStatus::Trashing
            && i64::try_from(len) == Ok(row.size_bytes)
            && !crate::windows_cf::placeholders::fully_on_disk(path)
            && self.db.places_known().unwrap_or(false)
        {
            // A change made in the part that is here is held all the same.
            if row.is_dir() || row.status != FileStatus::Local {
                return partly_edited::judge_unsettled(self, path, row);
            }
            partly_edited::hold_if_edited(self, path, &row.file_id);
            return LocalPathVerdict::Skip;
        }
        let (identity, os_in_sync) = entry_state(path);
        match &identity {
            // Something is there that cannot be read now: whose it is, is not known.
            EntryIdentity::Unreadable => return LocalPathVerdict::NotRead,
            EntryIdentity::Names(_) => {
                return self.classify_named_entry(sync_root, path, &rel, &rows, &identity, os_in_sync, not_sent);
            }
            // Its folder may be a new one at the place of an item that was renamed: then no row at this path is this file's.
            EntryIdentity::NotPlaceholder if crate::watcher::in_a_folder_in_doubt(self, sync_root, path) => {
                // The end of the first walk settles most of them. After it a rename that cannot be sent (into the new folder
                // itself) can keep the folder in doubt for good, so the person sees the file.
                if !crate::state_db::first_walk_owed() {
                    *not_sent = Some(NotSentHere::NoFolder);
                }
                return LocalPathVerdict::Skip;
            }
            EntryIdentity::Nameless | EntryIdentity::NotPlaceholder => {}
        }
        match self.row_judging_bytes_at(sync_root, &rel, path, rows) {
            Ok(RowAtPath::One(existing)) => {
                // An ordinary file where an online-only item's line has its entry is that item's newest save, never
                // settled as "nothing here". The tick's look at the disk makes the row `Local` (`decode_os_state`);
                // asked again until then, and the file is sent or held as any edit after it.
                if identity == EntryIdentity::NotPlaceholder
                    && existing.status == FileStatus::CloudOnly
                    && !existing.is_dir()
                    && self.db.moved_place(&existing.file_id).map_or(true, |line| line.is_some())
                {
                    return LocalPathVerdict::Skip;
                }
                // Nor one in a share's folder that names another item, or that several shares have: nothing of this row is
                // known to have been here, so the file is not a change of it.
                if matches!(existing.status, FileStatus::CloudOnly | FileStatus::Local)
                    && !existing.is_dir()
                    && !matches!(place_decides(&self.db, sync_root, &rel), Ok(true))
                {
                    let unknown_here = self.db.nothing_known_here(&existing.file_id).unwrap_or(true)
                        || self.db.placeholder_is_elsewhere(&existing.file_id).unwrap_or(true);
                    let several = self.shares_around(sync_root, path);
                    if unknown_here && matches!(several, Ok(SharesIn::Several)) {
                        *not_sent = Some(NotSentHere::TwoShares);
                        return LocalPathVerdict::Skip;
                    }
                    if (unknown_here || existing.status == FileStatus::CloudOnly)
                        && !matches!(is_another_items_folder(&self.db, sync_root, &rel), Ok(false))
                    {
                        *not_sent = Some(NotSentHere::NoFolder);
                        return LocalPathVerdict::Skip;
                    }
                    if unknown_here && !matches!(several, Ok(SharesIn::One)) {
                        return LocalPathVerdict::Skip;
                    }
                }
                return self.classify_tracked_edit(path, existing, os_in_sync);
            }
            Ok(RowAtPath::Ambiguous { file_ids, rows }) => {
                // file ids and the row count, never the path.
                tracing::warn!(
                    ?file_ids,
                    rows,
                    "sync folder: several synced files share one path and its bytes are none of them; kept on this PC, not sent"
                );
                if matches!(self.shares_around(sync_root, path), Ok(SharesIn::Several)) {
                    *not_sent = Some(NotSentHere::TwoShares);
                }
                return LocalPathVerdict::Settled;
            }
            Ok(RowAtPath::NotWhollyOnDisk) => {
                tracing::debug!("classify_local_path: several rows at a path not wholly on disk; asked again later");
                return LocalPathVerdict::Skip;
            }
            Ok(RowAtPath::NotRead) => return LocalPathVerdict::NotRead,
            Ok(RowAtPath::None) => { /* not tracked — filter 2, then new */ }
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "classify_local_path: could not tell which row the path's bytes belong to (a state DB lookup or a read of the bytes failed); skipping to be safe"
                );
                return match &e {
                    EngineError::Io(error) if crate::watcher::is_there_unread(error) => LocalPathVerdict::NotRead,
                    _ => LocalPathVerdict::Skip,
                };
            }
        }

        // No item's after all: a new file with an unfinished name.
        if only_an_edit {
            return LocalPathVerdict::Skip;
        }

        // Filter 2 — Cloud Files placeholders are engine-owned (Windows only). An
        // untracked reparse point under the sync root is a placeholder we minted or
        // converted whose row is not written yet; the hydration write that fills it
        // does NOT turn it back into a plain file, so we must never treat a
        // placeholder write as a new upload.
        #[cfg(target_os = "windows")]
        if crate::windows_cf::placeholders::is_cloud_placeholder(path) {
            // Task 2191 (D12): an untracked placeholder may be one a remote rename left behind,
            // holding unknown bytes; the tick's retry checks its identity.
            if let Err(e) = self.db.note_untracked_orphan(&rel) {
                tracing::debug!(error = %e, "classify_local_path: could not record an untracked placeholder");
            }
            tracing::debug!("classify_local_path: rejected Cloud Files placeholder");
            return LocalPathVerdict::Skip;
        }

        // A folder that is the place of two shares takes nothing new until each has its own.
        match self.shares_around(sync_root, path) {
            Ok(SharesIn::One) => {}
            Ok(SharesIn::Several) => {
                *not_sent = Some(NotSentHere::TwoShares);
                return LocalPathVerdict::Skip;
            }
            Ok(SharesIn::NotKnown) => return LocalPathVerdict::Skip,
            Err(e) => {
                tracing::warn!(error = %e, "classify_local_path: whose a folder is could not be read; skipping to be safe");
                return LocalPathVerdict::Skip;
            }
        }

        // parent_id resolution: a survivor at `<parent_dir>/<name>`. If the parent
        // directory maps to a known server FOLDER row, attach the new file to it;
        // otherwise upload at the root (None). We never attach to a row that isn't
        // a folder.
        let parent_id = match self.parent_folder_of(sync_root, path) {
            ParentFolder::Live(folder_id) => Some(folder_id),
            ParentFolder::Root => None,
            // Never the top level instead (audit S6). The caller makes the folder where it can, and asks again; the
            // person sees the file meanwhile.
            ParentFolder::Unknown => {
                tracing::debug!("classify_local_path: its folder is not known; asked again");
                if matches!(self.db.get_sync_cursor(), Ok(Some(_))) {
                    *not_sent = Some(NotSentHere::NoFolder);
                }
                return LocalPathVerdict::Skip;
            }
            ParentFolder::Trashed => {
                tracing::debug!("classify_local_path: its folder is in the Trash; skipped until the folder is made again");
                return LocalPathVerdict::Skip;
            }
        };
        // Somebody else's folder, to be looked at only: it takes no new file. Asked again at every pass.
        if parent_id.is_some()
            && self.share_around(parent_id.as_deref()).is_ok_and(|share| share.is_some_and(|share| !share.can_write()))
        {
            *not_sent = Some(NotSentHere::ReadOnlyShare);
            return LocalPathVerdict::Skip;
        }
        // The path the new row gets is the account's: its folder's row, then the name. An item whose own entry is
        // somewhere else may have that very path already (renamed to it on another device): both items stay, that one's
        // entry waits because its name is taken here, and the person sees it (`PlaceWait::NameTaken`).
        let Some(rel) = self.row_path_of_new(parent_id.as_deref(), &file_name) else {
            return LocalPathVerdict::Skip;
        };
        tracing::debug!(
            nested = parent_id.is_some(),
            "classify_local_path: accepted new local file"
        );

        LocalPathVerdict::Write(FinderWriteTarget {
            file_id: None,
            parent_id,
            filename: file_name.clone(),
            // The FULL '/'-joined relative key (e.g. `docs/a.txt`), so the row is
            // stored + the upload's target_path is threaded under the same key
            // that filter-3, finalize, and delete all query.
            rel_path: Some(rel),
            kind: FinderWriteItemKind::File,
            contents_path: Some(path.to_string_lossy().into_owned()),
            content_type: beebeeb_core::media::guess_mime_type(&file_name).map(str::to_string),
            base_version_identifier: None,
        })
    }

    /// Whether a live file of the account has its place at `path`. What cannot be read counts as none.
    fn a_file_of_the_account_is_at(&self, sync_root: &Path, path: &Path) -> bool {
        relative_db_path(sync_root, path)
            .and_then(|rel| self.db.file_rows_at_disk(&rel).ok())
            .is_some_and(|rows| rows.iter().any(|row| !row.is_dir() && row.status != FileStatus::Trashing))
    }

    /// Whether the file at `path` is an item that is called `name` in the account too, moved here while nobody watched, with
    /// nothing at its own place. One the account calls otherwise is not sent: a program keeps a backup under such a name,
    /// and that is no rename. It is listed ([`NotSentHere::UnfinishedName`]).
    fn is_a_moved_file(&self, sync_root: &Path, path: &Path, name: &str) -> bool {
        self.item_without_its_entry(sync_root, path)
            .is_some_and(|row| same_place(&display_name_for_path(&row.path), name))
    }

    /// The live file of the account that the entry at `path` names, when nothing is at that item's own place. What cannot be
    /// read counts as none.
    fn item_without_its_entry(&self, sync_root: &Path, path: &Path) -> Option<FileEntry> {
        let EntryIdentity::Names(named) = crate::unknown_check::entry_identity_at(path) else {
            return None;
        };
        let row = item_id_of(&self.db, &named).and_then(|id| self.db.get_file(&id));
        row.ok().flatten().filter(|row| {
            !row.is_dir()
                && row.status != FileStatus::Trashing
                && entry_place(&self.db, sync_root, &row.file_id, &row.path).is_some_and(|own| {
                    std::fs::symlink_metadata(own).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                })
        })
    }

    /// The path a new item called `name` in the folder `parent_id` (`None`: the top level) gets in the account.
    pub(crate) fn row_path_of_new(&self, parent_id: Option<&str>, name: &str) -> Option<String> {
        let Some(parent_id) = parent_id else {
            return Some(name.to_string());
        };
        let folder = self.db.get_file(parent_id).ok().flatten()?;
        Some(format!("{}/{name}", folder.path.trim_matches('/')))
    }

    /// 0.9.4 (R1): a file whose placeholder names an item is that item's, wherever it is and whatever row has its path.
    #[allow(clippy::too_many_arguments)]
    fn classify_named_entry(
        &self,
        sync_root: &Path,
        path: &Path,
        rel: &str,
        rows: &[FileEntry],
        identity: &EntryIdentity,
        os_in_sync: Option<bool>,
        not_sent: &mut Option<NotSentHere>,
    ) -> LocalPathVerdict {
        let found = match entry_found(&self.db, sync_root, path, identity) {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(error = %e, "classify_local_path: whose entry a file is could not be read; skipping to be safe");
                return LocalPathVerdict::Skip;
            }
        };
        #[cfg(target_os = "windows")]
        let whole = crate::windows_cf::placeholders::fully_on_disk(path);
        #[cfg(not(target_os = "windows"))]
        let whole = true;
        match found {
            EntryFound::InPlace(row) | EntryFound::Followed(row) => self.classify_tracked_edit(path, row, os_in_sync),
            EntryFound::RenamedHere(row) => {
                self.note_renamed_here(path, &row.file_id);
                self.classify_tracked_edit(path, row, os_in_sync)
            }
            EntryFound::Later => LocalPathVerdict::Skip,
            // A copy that was left behind: what the item's own entry holds is what counts. Its bytes are never sent as
            // the item's next version; changed ones are listed.
            EntryFound::LeftBehind(row) => {
                // The item's own place has an ordinary file, its newest save: the bytes here are in the account only as
                // an older version, so they are listed whatever they are (a rename made while the app was closed, with a
                // new file under the old name).
                let saved_over = whole
                    && entry_place(&self.db, sync_root, &row.file_id, &row.path).is_some_and(|own| {
                        crate::unknown_check::entry_identity_at(&own) == EntryIdentity::NotPlaceholder && own.is_file()
                    });
                if saved_over {
                    *not_sent = Some(NotSentHere::LeftBehind);
                    return LocalPathVerdict::Settled;
                }
                if os_in_sync == Some(true) {
                    self.note_left_behind(&row.file_id, path);
                    return LocalPathVerdict::Settled;
                }
                let content = if whole {
                    sync_folder_content(&self.db, &row.file_id, path, os_in_sync)
                } else {
                    Ok(SyncFolderContent::Unknown)
                };
                match content {
                    Ok(SyncFolderContent::Agreed) => {
                        self.note_left_behind(&row.file_id, path);
                        LocalPathVerdict::Settled
                    }
                    Ok(SyncFolderContent::Changed { .. } | SyncFolderContent::Unknown) => {
                        *not_sent = Some(NotSentHere::LeftBehind);
                        LocalPathVerdict::Settled
                    }
                    Ok(SyncFolderContent::Queued | SyncFolderContent::OwnPlacement) | Err(_) => LocalPathVerdict::Skip,
                }
            }
            EntryFound::NotAnItem => {
                let named = match identity {
                    EntryIdentity::Names(id) => item_id_of(&self.db, id).unwrap_or_else(|_| id.clone()),
                    _ => String::new(),
                };
                // The leftover of a trashed item, at its own place: settled while its row stands, as before.
                if let Some(row) = rows.iter().find(|row| row.file_id == named) {
                    // 0.9.4: or the item itself, back before its trash was sent.
                    if row.status == FileStatus::Trashing
                        && self.undo_delete_at(sync_root, path)
                        && let Ok(Some(row)) = self.db.get_file(&named)
                    {
                        return self.classify_tracked_edit(path, row, os_in_sync);
                    }
                    return self.classify_tracked_edit(path, row.clone(), os_in_sync);
                }
                // An id nothing here knows: its place says which file it is.
                let unknown = match identity {
                    EntryIdentity::Names(id) => match place_decides(&self.db, sync_root, rel) {
                        Ok(true) => item_by_place(&self.db, id, rel),
                        Ok(false) => Ok(ByPlace::No),
                        Err(e) => Err(e),
                    },
                    _ => Ok(ByPlace::No),
                };
                match unknown {
                    Ok(ByPlace::Item(row)) => return self.classify_tracked_edit(path, row, os_in_sync),
                    Ok(ByPlace::No) => {}
                    Ok(ByPlace::Later) => return LocalPathVerdict::Skip,
                    Err(e) => {
                        tracing::warn!(error = %e, "classify_local_path: whose entry a file is could not be read; skipping to be safe");
                        return LocalPathVerdict::Skip;
                    }
                }
                // Task 2191 (D12): recorded, so its bytes are never deleted unasked; the tick's retry looks at it.
                if let Err(e) = self.db.note_untracked_orphan(rel) {
                    tracing::debug!(error = %e, "classify_local_path: could not record an untracked placeholder");
                }
                // An item in the Trash is gone too, unless a change of it waits (it may be on its way back): its own place
                // was looked at above, and this entry is somewhere else.
                let gone = match self.db.get_file(&named) {
                    Ok(None) => true,
                    Ok(Some(row)) => {
                        row.status == FileStatus::Trashing
                            && self.db.list_operations_for_file(&named).is_ok_and(|waiting| waiting.is_empty())
                    }
                    Err(_) => false,
                };
                if gone && whole && os_in_sync != Some(true) && matches!(self.db.get_sync_cursor(), Ok(Some(_))) {
                    *not_sent = Some(NotSentHere::NoItem);
                }
                tracing::debug!("classify_local_path: a placeholder of no live item; not sent");
                LocalPathVerdict::Skip
            }
        }
    }

    pub(crate) fn note_renamed_here(&self, path: &Path, file_id: &str) {
        self.renamed_here
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(path.to_path_buf(), file_id.to_string());
    }

    /// 0.9.4: the entries found renamed or moved on this PC that are not sent yet: where each is now, and its item,
    /// folders before what is in them. Whoever sends them (R5d) looks again first: only while [`entry_found`] still says
    /// so. Each stays noted until [`Self::forget_renamed_here`], so the mover and the placeholder pass leave it alone.
    pub(crate) fn noted_renamed_here(&self) -> Vec<(PathBuf, String)> {
        self.renamed_here
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(path, file_id)| (path.clone(), file_id.clone()))
            .collect()
    }

    /// The rename of `file_id` to `path` is sent, or there is nothing to send.
    pub(crate) fn forget_renamed_here(&self, path: &Path, file_id: &str) {
        let mut noted = self.renamed_here.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if noted.get(path).is_some_and(|id| id == file_id) {
            noted.remove(path);
        }
    }

    /// 0.9.4 (R17): the live item `file_id` has no entry at its own place, and where it is instead is not certain.
    /// `last_seen`: where the last event took it (a delete there is then its delete). Nothing is concluded before one
    /// full walk went by.
    pub(crate) fn note_without_entry(&self, file_id: &str, last_seen: Option<&str>) {
        self.without_entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(file_id.to_string(), last_seen.map(str::to_string));
    }

    /// The entry of `file_id` is known again.
    pub(crate) fn has_entry_again(&self, file_id: &str) {
        self.without_entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(file_id);
    }

    pub(crate) fn take_without_entry(&self) -> HashMap<String, Option<String>> {
        std::mem::take(&mut *self.without_entry.lock().unwrap_or_else(|poisoned| poisoned.into_inner()))
    }

    /// Whether the last event about `file_id` took its entry to `rel` (on disk).
    pub(crate) fn last_seen_at(&self, file_id: &str, rel: &str) -> bool {
        self.without_entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(file_id)
            .is_some_and(|seen| seen.as_deref().is_some_and(|seen| same_place(seen, rel)))
    }

    /// Task 2190 (the lead's condition on E3; the Windows test machine's constraints from #167's scan memo): the ONE
    /// call each held branch of [`Self::classify_tracked_edit`] makes. Records that `file_id`'s edit
    /// is held, not sent, with the file's content fingerprint, so the review feed shows it. Nothing
    /// is written while neither the reason nor the fingerprint changed, and the `files` row is never
    /// touched (the memo skips a settled file while that row is unchanged). A failure is logged: the
    /// edit stays held either way.
    /// Task 2244: a hold that writes is logged at DEBUG and counted; the scan logs the count once a
    /// pass, not a line per file (28,224 on every start of 0.8.17 on the maintainer's PC).
    fn hold_unsent_edit(&self, file_id: &str, path: &Path, reason: &str) {
        let fingerprint = ContentFingerprint::of(path)
            .map(|fp| format!("{fp:?}"))
            .unwrap_or_default();
        match self.db.hold_unsent_edit(file_id, reason, &fingerprint, now_secs()) {
            Ok(true) => {
                tracing::debug!(file_id = %file_id, reason, "sync folder: an edit of a synced file is kept on this PC, not sent");
                if reason != HELD_READ_ONLY_SHARE {
                    self.newly_held[usize::from(reason == HELD_BASE_UNKNOWN)].fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(file_id = %file_id, error = %e, "sync folder: could not record a held edit"),
        }
    }

    /// Task 2244: the edits newly held since the last call, for the scan's one line a pass:
    /// (content unknown, base unknown).
    pub fn take_newly_held(&self) -> (usize, usize) {
        let [content_unknown, base_unknown] = &self.newly_held;
        (
            content_unknown.swap(0, Ordering::Relaxed),
            base_unknown.swap(0, Ordering::Relaxed),
        )
    }

    /// RC2-4: after a corrupt `state.db` was moved aside and a fresh one listed the files again
    /// (`local_state::RebuiltCheck`), the files on disk have rows with no agreed content, so every edit of
    /// one would be held as `content_unknown` (a hold made for files hydrated before 0.8.13, not for a
    /// rebuild). Once the first pull is in, each such file is checked against the server's content: its
    /// current version is downloaded (to memory; nothing is written to disk or to its row on the way) and
    /// hashed, and the bytes on disk are hashed. Equal: that version is recorded as the agreed content and
    /// the hold ends, so a later edit is sent on it. Different: it stays held as a real edit, both versions
    /// kept, and is not downloaded again. Never decided from size or time. At most
    /// [`REBUILT_CHECKS_PER_TICK`] files and about [`REBUILT_CHECK_BYTES_PER_TICK`] bytes a tick; the check
    /// ends (its marker removed) once no file is left to check. A failure leaves the file held, as before.
    pub async fn check_after_rebuild(&self, sync_root: &Path) -> RebuiltCheckPass {
        let mut pass = RebuiltCheckPass::default();
        let Ok(state_dir) = crate::state_paths::beebeeb_state_dir_for(self.identity) else {
            return pass;
        };
        let mut owed = match crate::local_state::RebuiltCheck::read(&state_dir) {
            Ok(Some(owed)) => owed,
            Ok(None) => return pass,
            Err(e) => {
                tracing::warn!(error = %e, "rebuilt file list: the check could not be read; asked again next tick");
                return pass;
            }
        };
        pass.owed = true;
        // The first pull lists the files again; until it is in, no row says what to check.
        if !matches!(self.db.get_sync_cursor(), Ok(Some(_))) {
            return pass;
        }
        let now = now_secs();
        let pulled_at = match owed.pulled_at {
            Some(at) => at,
            None => {
                owed.pulled_at = Some(now);
                if let Err(e) = owed.save(&state_dir) {
                    tracing::warn!(error = %e, "rebuilt file list: the check's start could not be recorded");
                }
                now
            }
        };
        let candidates = match self.rebuilt_check_candidates(sync_root, &owed) {
            Ok(candidates) => candidates,
            Err(e) => {
                tracing::warn!(error = %e, "rebuilt file list: the files to check could not be read; asked again next tick");
                return pass;
            }
        };
        if candidates.is_empty() {
            // The marks of the first list's rows still wait for their turn (some thousands a tick), and what is done
            // for them follows this marker (`unknown_check::guard_rows`).
            if now.saturating_sub(pulled_at) < crate::local_state::REBUILT_CHECK_SETTLE_SECS
                || self.db.marks_wait_since(pulled_at).unwrap_or(true)
            {
                return pass;
            }
            match crate::local_state::RebuiltCheck::finish(&state_dir) {
                Ok(()) => tracing::info!(
                    differing = owed.differing.len(),
                    "rebuilt file list: every file on this PC is checked against your account"
                ),
                Err(e) => tracing::warn!(error = %e, "rebuilt file list: the finished check could not be cleared"),
            }
            pass.owed = false;
            return pass;
        }
        let mut bytes_spent: u64 = 0;
        for (file_id, path, size) in candidates {
            if pass.agreed + pass.differing >= REBUILT_CHECKS_PER_TICK
                || (bytes_spent > 0 && bytes_spent.saturating_add(size) > REBUILT_CHECK_BYTES_PER_TICK)
            {
                pass.left += 1;
                continue;
            }
            if self.stopping.load(Ordering::SeqCst) {
                pass.left += 1;
                continue;
            }
            if size > REBUILT_CHECK_BYTES_PER_TICK {
                // Too large to hold in memory for the check: never downloaded; it stays held, as before.
                owed.differing.insert(file_id);
                pass.differing += 1;
                continue;
            }
            bytes_spent = bytes_spent.saturating_add(size);
            match self.check_one_after_rebuild(&file_id, &path).await {
                Ok(RebuiltVerdict::Agreed) => pass.agreed += 1,
                Ok(RebuiltVerdict::Differs) => {
                    owed.differing.insert(file_id);
                    pass.differing += 1;
                }
                Ok(RebuiltVerdict::Later) => pass.left += 1,
                Err(e) => {
                    tracing::warn!(file_id = %file_id, error = %e, "rebuilt file list: a file could not be checked; it stays held and is checked again");
                    pass.left += 1;
                }
            }
        }
        if pass.differing > 0
            && let Err(e) = owed.save(&state_dir)
        {
            tracing::warn!(error = %e, "rebuilt file list: the files found changed could not be recorded; they are checked again");
        }
        tracing::info!(
            agreed = pass.agreed,
            differing = pass.differing,
            left = pass.left,
            "rebuilt file list: files on this PC checked against your account"
        );
        pass
    }

    /// Whether a rebuilt `state.db` still owes [`Self::check_after_rebuild`]. A marker that cannot be read: no.
    pub(crate) fn rebuilt_check_owed(&self) -> bool {
        crate::state_paths::beebeeb_state_dir_for(self.identity)
            .is_ok_and(|dir| matches!(crate::local_state::RebuiltCheck::read(&dir), Ok(Some(_))))
    }

    /// RC2-4: the files a rebuild's check still owes, `(file_id, absolute path, size on disk)`, oldest row
    /// first: synced (`Local`) files with no agreed content and no fetched candidate (held as
    /// `content_unknown`, or not classified yet), wholly on disk, not already found differing.
    fn rebuilt_check_candidates(
        &self,
        sync_root: &Path,
        owed: &crate::local_state::RebuiltCheck,
    ) -> Result<Vec<(String, PathBuf, u64)>, EngineError> {
        let mut ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (file_id, _, reason, _) in self.db.list_held_edits()? {
            if reason == HELD_CONTENT_UNKNOWN && seen.insert(file_id.clone()) {
                ids.push(file_id);
            }
        }
        for row in self.db.list_guarded()? {
            if row.status == FileStatus::Local && seen.insert(row.file_id.clone()) {
                ids.push(row.file_id);
            }
        }
        let mut out = Vec::new();
        for file_id in ids {
            if owed.differing.contains(&file_id) {
                continue;
            }
            let Some(row) = self.db.get_file(&file_id)? else {
                continue;
            };
            if row.is_dir() || row.status != FileStatus::Local {
                continue;
            }
            let Some(path) = entry_place(&self.db, sync_root, &file_id, &row.path) else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            // Another item's file at the place says nothing about this one.
            if !meta.is_file() || !is_items_own(&self.db, &path, &file_id) {
                continue;
            }
            #[cfg(target_os = "windows")]
            if !crate::windows_cf::placeholders::fully_on_disk(&path) {
                // Nothing of a file not wholly on disk can be compared; it is not this check's.
                continue;
            }
            if !matches!(
                sync_folder_content(&self.db, &file_id, &path, None)?,
                SyncFolderContent::Unknown
            ) {
                continue;
            }
            out.push((file_id, path, meta.len()));
        }
        Ok(out)
    }

    /// RC2-4: one file of [`Self::check_after_rebuild`].
    async fn check_one_after_rebuild(&self, file_id: &str, path: &Path) -> Result<RebuiltVerdict, EngineError> {
        // The row's version, read before the download, as a legacy download records it: it can say less
        // than the bytes are (a later edit then parks as stale), never more.
        let legacy_version = self.legacy_download_version(file_id)?;
        let meta = self.api.get_file(file_id).await?;
        let Some(version) = meta["download_version"]["version_number"].as_i64().or(legacy_version) else {
            // No version can be named: never agreed; it stays held.
            return Ok(RebuiltVerdict::Differs);
        };
        let (plaintext, _) = self.hydrate_whole_file(file_id, &meta, None).await?;
        let server_hash = sha256_hex(&plaintext);
        drop(plaintext);
        let disk_hash = sha256_file_hex(path)?;
        if disk_hash != server_hash {
            tracing::debug!(file_id = %file_id, "rebuilt file list: a file on this PC differs from your account's; it stays held, both kept");
            return Ok(RebuiltVerdict::Differs);
        }
        // Still a synced file with no agreed content (nothing landed, queued or fetched meanwhile).
        let still = self
            .db
            .get_file(file_id)?
            .is_some_and(|row| row.status == FileStatus::Local && !row.is_dir());
        if !still
            || !matches!(
                sync_folder_content(&self.db, file_id, path, None)?,
                SyncFolderContent::Unknown
            )
        {
            return Ok(RebuiltVerdict::Later);
        }
        // A change of the bytes after they were hashed reads as an edit on this version: sent, never lost.
        self.db.record_local_baseline(file_id, version, &server_hash)?;
        self.release_unsent_edit(file_id);
        tracing::debug!(file_id = %file_id, version, "rebuilt file list: a file on this PC is your account's current version");
        Ok(RebuiltVerdict::Agreed)
    }

    /// Task 2190: the one call that ends a held edit's record, when the file reads as agreed, is
    /// queued, or can be sent on a known base.
    fn release_unsent_edit(&self, file_id: &str) {
        if let Err(e) = self.db.release_unsent_edit(file_id) {
            tracing::warn!(file_id = %file_id, error = %e, "sync folder: could not clear a held edit");
        }
    }

    /// Task 2271: the row the scan judges the bytes at `rel` by. Normally the one row there. When
    /// several share the path (0.8.18's reconcile pass left the server's file of that name and the
    /// copy this PC sent at one path), the row that records content this PC agreed on decides: the
    /// only such row, or the one whose agreed content the bytes are. With no such row it is the
    /// path's first, as before. With several and bytes that are none of them, no row is guessed.
    /// Choosing among several reads the bytes once, and only when they are wholly on this PC.
    /// 0.9.3: a row in the Trash judges only its own leftover: the placeholder that names it, or a plain
    /// file while its trash still waits ([`Self::trashed_row_of_plain_file`]; task 2230 before it).
    ///
    /// 0.9.4: `rows` are the ones whose entry is at `rel` ([`StateDb::file_rows_at_disk`]).
    fn row_judging_bytes_at(
        &self,
        sync_root: &Path,
        rel: &str,
        path: &Path,
        mut rows: Vec<FileEntry>,
    ) -> Result<RowAtPath, EngineError> {
        if rows.iter().any(|row| row.status == FileStatus::Trashing) {
            let live = rows.iter().any(|row| row.status != FileStatus::Trashing);
            match crate::unknown_check::entry_identity_at(path) {
                EntryIdentity::Names(id) => {
                    let id = self.db.resolve_alias(&id)?.unwrap_or(id);
                    let named = rows
                        .iter()
                        .position(|row| row.file_id == id && row.status == FileStatus::Trashing);
                    if let Some(at) = named {
                        return Ok(RowAtPath::One(rows.swap_remove(at)));
                    }
                    if !live {
                        return Ok(RowAtPath::None);
                    }
                }
                EntryIdentity::Nameless if !live => return Ok(RowAtPath::One(rows.swap_remove(0))),
                EntryIdentity::Unreadable => return Ok(RowAtPath::NotRead),
                EntryIdentity::NotPlaceholder if !live => {
                    return self.trashed_row_of_plain_file(sync_root, rel, path, rows);
                }
                EntryIdentity::Nameless | EntryIdentity::NotPlaceholder => {}
            }
            rows.retain(|row| row.status != FileStatus::Trashing);
        }
        // One of them is here by its line: another with that row's path has its own entry there, not here.
        if rows.len() > 1 && self.db.any_moved_place()? {
            let mut here = Vec::with_capacity(rows.len());
            for row in &rows {
                if self.db.disk_path_of(&row.file_id, &row.path)?.trim_matches('/') == rel.trim_matches('/') {
                    here.push(row.file_id.clone());
                }
            }
            if !here.is_empty() {
                rows.retain(|row| here.contains(&row.file_id));
            }
        }
        if rows.len() < 2 {
            return Ok(rows.pop().map_or(RowAtPath::None, RowAtPath::One));
        }
        // 0.9.3: several live items at one path (a restore beside a new file of its name): the placeholder names the
        // one the entry is, and an ordinary file is the only one of them that is on this PC. Else the content decides.
        let own = match crate::unknown_check::entry_identity_at(path) {
            crate::unknown_check::EntryIdentity::Names(id) => {
                let id = self.db.resolve_alias(&id)?.unwrap_or(id);
                rows.iter().position(|row| !row.is_dir() && row.file_id == id)
            }
            crate::unknown_check::EntryIdentity::NotPlaceholder => {
                let mut here = rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| !row.is_dir() && row.status != FileStatus::CloudOnly);
                match (here.next(), here.next()) {
                    (Some((at, _)), None) => Some(at),
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(at) = own {
            return Ok(RowAtPath::One(rows.swap_remove(at)));
        }
        let mut recorded = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            if row.is_dir() {
                continue;
            }
            let agreed = match self
                .db
                .get_file_contract_state(&row.file_id)?
                .and_then(|c| c.local_hash)
            {
                Some(hash) => Some(Some(hash)),
                None => self.db.fetched_content(&row.file_id)?.map(|(_, hash)| hash),
            };
            if let Some(agreed) = agreed {
                recorded.push((at, agreed));
            }
        }
        let at = match recorded[..] {
            [] => 0,
            [(at, _)] => at,
            [(first, _), ..] => {
                // Windows: reading a placeholder that is not wholly on disk would fetch the rest of
                // it (as in `classify_tracked_edit`); the scan asks again once it is.
                #[cfg(target_os = "windows")]
                if !crate::windows_cf::placeholders::fully_on_disk(path) {
                    return Ok(RowAtPath::NotWhollyOnDisk);
                }
                let bytes = cached_sha256_file_hex(&rows[first].file_id, path)?;
                // A mixed fetch (no single version) is never agreed.
                let matching: Vec<usize> = recorded
                    .iter()
                    .filter(|(_, agreed)| agreed.as_deref() == Some(bytes.as_str()))
                    .map(|(at, _)| *at)
                    .collect();
                match matching[..] {
                    [at] => at,
                    _ => {
                        let file_ids = recorded.iter().map(|(at, _)| rows[*at].file_id.clone()).collect();
                        return Ok(RowAtPath::Ambiguous {
                            file_ids,
                            rows: rows.len(),
                        });
                    }
                }
            }
        };
        Ok(RowAtPath::One(rows.swap_remove(at)))
    }

    /// Task 1640: a close or scan of a tracked sync-folder file is an edit when the file is a
    /// synced (`Local`) file and its bytes differ from the content this device last agreed with
    /// the server on. The edit is a content modify of that file, sent with the version its bytes
    /// are based on, so the server refuses it as stale when the file changed elsewhere meanwhile
    /// (it then parks with its bytes). Anything else is not an upload: a folder, a row in
    /// transfer or in conflict, agreed bytes, an upload already queued, no agreed content
    /// recorded, or an edit whose base is not known (never sent without one: it would replace
    /// the server's version unseen).
    ///
    /// 0.9.4: sent under the row's name, folder and path, never the ones the entry still has here: a rename made
    /// elsewhere is not undone by an edit made here (audit S2).
    fn classify_tracked_edit(
        &self,
        path: &Path,
        existing: FileEntry,
        os_in_sync: Option<bool>,
    ) -> LocalPathVerdict {
        if existing.is_dir()
            || (existing.status != FileStatus::Local && !self.is_plain_over_online_only(path, &existing))
        {
            tracing::debug!(
                file_id = %existing.file_id,
                "classify_local_path: rejected already-tracked server file"
            );
            return partly_edited::judge_unsettled(self, path, &existing);
        }
        // Windows: reading a placeholder that is not wholly on disk would fetch the rest of it.
        #[cfg(target_os = "windows")]
        if !crate::windows_cf::placeholders::fully_on_disk(path) {
            partly_edited::hold_if_edited(self, path, &existing.file_id);
            return LocalPathVerdict::Skip;
        }
        // 0.9.4: an ordinary file is not the item's while the item itself may be under another name here, or in a folder that
        // is (renamed while the app was closed, and a new file or folder put at the old name): then this file is a new one,
        // whatever is in it. Asked again at every pass: the walk finds that entry, and once its rename is sent this place
        // has no row.
        if os_in_sync.is_none()
            && (crate::state_db::first_walk_owed() || self.renames_waiting().takes_along(&existing.file_id))
        {
            return LocalPathVerdict::Skip;
        }
        let base = match sync_folder_content(&self.db, &existing.file_id, path, os_in_sync) {
            Ok(SyncFolderContent::Changed { base: Some(base) }) => base,
            Ok(SyncFolderContent::Changed { base: None }) => {
                self.hold_unsent_edit(&existing.file_id, path, HELD_BASE_UNKNOWN);
                // Task 2229: held until its row records a base; no change of its bytes sends it.
                return LocalPathVerdict::Settled;
            }
            // A file hydrated before this build has no agreed content: its change is kept on
            // disk (out of sync, so never stamped or freed) but not sent (task 2191).
            // Task 2190: not reported in sync (Windows), or not a placeholder (an atomic save left a
            // plain file; and every build without Cloud Files) may hold an edit.
            // W4: unless no byte of the server's was ever here: then it is a change on the version shown here.
            Ok(SyncFolderContent::Unknown) if os_in_sync != Some(true) => match self.base_of_plain_file(path, &existing) {
                Some(base) => base,
                None => {
                    self.hold_unsent_edit(&existing.file_id, path, HELD_CONTENT_UNKNOWN);
                    if self.waits_for_the_rebuilt_check(path, &existing) {
                        return LocalPathVerdict::Skip;
                    }
                    return LocalPathVerdict::Settled;
                }
            },
            // Task 2229: unknown content is held until its row records the agreed content, whatever
            // its bytes and its in-sync state; the scan remembers it like agreed bytes.
            Ok(SyncFolderContent::Agreed | SyncFolderContent::Unknown) => {
                self.release_unsent_edit(&existing.file_id);
                return LocalPathVerdict::Settled;
            }
            Ok(SyncFolderContent::Queued) => {
                self.release_unsent_edit(&existing.file_id);
                return LocalPathVerdict::Skip;
            }
            // The engine's own placement of a save made in the app, and not that save's bytes: never an edit, so
            // never sent and never held as one. Its own pass empties it; the next look judges what is there then.
            Ok(SyncFolderContent::OwnPlacement) => return LocalPathVerdict::Skip,
            Err(e) => {
                tracing::warn!(file_id = %existing.file_id, error = %e, "sync folder: could not compare a synced file with its agreed content");
                return LocalPathVerdict::Skip;
            }
        };
        let contract = self.db.get_file_contract_state(&existing.file_id).ok().flatten();
        // Somebody else's, to be looked at only: held and listed. Its row changes when the account may write to it.
        if contract.as_ref().is_some_and(|contract| contract.is_shared() && !contract.can_write()) {
            self.hold_unsent_edit(&existing.file_id, path, HELD_READ_ONLY_SHARE);
            return LocalPathVerdict::Settled;
        }
        self.release_unsent_edit(&existing.file_id);
        tracing::debug!(
            file_id = %existing.file_id,
            base_version = base,
            "classify_local_path: accepted an edit of a synced file"
        );
        let rel = existing.path.trim_matches('/').to_string();
        let file_name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        LocalPathVerdict::Write(FinderWriteTarget {
            file_id: Some(existing.file_id),
            parent_id: contract.as_ref().and_then(|contract| contract.parent_id.clone()),
            content_type: contract
                .and_then(|contract| contract.content_type)
                .or_else(|| beebeeb_core::media::guess_mime_type(&file_name).map(str::to_string)),
            filename: file_name,
            rel_path: Some(rel),
            kind: FinderWriteItemKind::File,
            contents_path: Some(path.to_string_lossy().into_owned()),
            base_version_identifier: Some(base.to_string()),
        })
    }
}
