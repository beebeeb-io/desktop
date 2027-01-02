//! Encrypted recovery blobs for open documents, on this PC: one blob per open document under the account's
//! own folder in the app-data dir (`<state dir>/office-recovery/<account>/`), so the work in a document that was
//! never saved survives a crash or a power cut. An Office document's blob holds its package; a text's holds the text
//! behind a mark ([`mark_text`]), so one is never read as the other ([`text_of`]).
//!
//! - The engine calls core: every blob is sealed by `beebeeb_core::local_seal` under the account's key, bound to the
//!   file id (a blob of another account or another file id does not open). No crypto is written here.
//! - A blob's file name is a hash of the account's local id and the file id: it says nothing about the file. The
//!   file ids themselves are kept in one more sealed record (`index`), because the blob does not store its own id. The
//!   name of the file is sealed with its draft ([`stamp_name`]): with the file's row the name is gone (`drafts_home.rs`).
//! - A write goes to `<name>.new`, is synced, then renamed over `<name>`: the previous blob stays readable until
//!   the new one is complete. The index is written before the blob, so a crash leaves at worst an index line without
//!   a blob (skipped when listing), never a blob nobody can find from a first write that did land.
//! - [`Engine::put_office_snapshot_for`], [`Engine::office_snapshots_for`], [`Engine::take_office_snapshot_for`]
//!   (reads; the blob stays until [`Engine::discard_office_snapshot_for`], so a crash after a restore loses
//!   nothing), [`Engine::discard_office_snapshot_for`].
//! - Sign-out deletes every blob of the account ([`Engine::wipe_office_recovery_at_session_end`]). It is not a
//!   "waiting save" that the keep step keeps.
//! - A switch to another account keeps them: every account of this PC uses the one folder in turn, so the folder of the
//!   account that leaves is put aside under its user id ([`Engine::set_office_recovery_aside`]), and is taken in again
//!   by the first listing of its next session. Signing out of that account while it waits deletes it.
//!
//! BLOCKS: the disk (a blob is up to `MAX_SNAPSHOT_BYTES`). Must not: log a name, a path or a byte.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use beebeeb_core::kdf::MasterKey;
use beebeeb_core::local_seal::{
    MAX_SNAPSHOT_BYTES, SnapshotMeta, open_recovery_snapshot, peek_snapshot_meta, seal_recovery_snapshot,
};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;

const FOLDER: &str = "office-recovery";
const INDEX_NAME: &str = "index";
/// The id the index record is bound to (core takes canonical ids only); a put under it is refused.
const INDEX_ID: &str = "00000000-0000-4000-8000-0000000000a1";
const NEW_SUFFIX: &str = ".new";
/// The most file ids an index holds (open documents are few; this bounds a damaged record).
const MAX_ENTRIES: usize = 4096;
/// One writer at a time over the folder (index and blob move together).
static WRITE: Mutex<()> = Mutex::new(());

/// Why a call did nothing. Never carries a name or a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryRefused {
    /// No session, or the session moved on since the call was made.
    NotSignedIn,
    /// Larger than a snapshot may be, or not a package this knows the kind of.
    Refused,
    /// No blob for this file, or one that does not open (another account's, another file's, damaged).
    NotFound,
    /// The disk refused.
    Failed,
}

/// One document with a blob. `saved_at` and `base` are read from the blob's header for display; the blob is
/// authenticated when it is taken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryEntry {
    pub file_id: String,
    pub saved_at: i64,
    pub base: i64,
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn hashed(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for part in parts {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    hex(&h.finalize())
}

/// Marks a blob's plaintext as a text of the text editor, UTF-8 after the mark. A package starts with a zip signature,
/// so a blob of an Office document never carries it.
const TEXT_MARK: &[u8; 8] = b"BBRC-TXT";

/// The plaintext of a text's blob.
pub fn mark_text(text: &str) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(TEXT_MARK.len() + text.len()));
    out.extend_from_slice(TEXT_MARK);
    out.extend_from_slice(text.as_bytes());
    out
}

/// The text a blob's plaintext holds, with or without the marks before it. `None`: an Office document's blob.
pub fn text_of(plain: &[u8]) -> Option<&str> {
    let text = split_content_id(plain).1.strip_prefix(TEXT_MARK.as_slice())?;
    std::str::from_utf8(text).ok()
}

/// The kind a snapshot records (1 docx, 2 xlsx, 3 pptx), by the part names in the package's directory (the end of
/// the file). Core knows these three alone: a text is recorded as 1, and its mark says what it is.
pub(super) fn kind_of(plain: &[u8]) -> Option<u8> {
    if text_of(plain).is_some() {
        return Some(1);
    }
    let package = split_content_id(plain).1;
    let tail = &package[package.len().saturating_sub(8 * 1024 * 1024)..];
    let has = |needle: &[u8]| tail.windows(needle.len()).any(|w| w == needle);
    if has(b"word/document.xml") {
        Some(1)
    } else if has(b"xl/workbook.xml") {
        Some(2)
    } else if has(b"ppt/presentation.xml") {
        Some(3)
    } else {
        None
    }
}

/// Marks a blob's plaintext that starts with the name of its file, before every other mark: one byte (1: the file is in
/// something shared with this account), two bytes of length (big endian), then the name in UTF-8. A blob written before this
/// field never carries it.
const NAME_MARK: &[u8; 8] = b"BBRC-NAM";
/// A longer name is left out.
const MOST_OF_A_NAME: usize = 1024;

/// The file a draft was typed in, as the draft names it.
pub(crate) struct DraftOf<'a> {
    pub name: &'a str,
    pub shared: bool,
}

/// `plain` with the name of its file in front of it; as it is when the name is empty or too long.
fn stamp_name(name: &str, shared: bool, plain: &[u8]) -> Zeroizing<Vec<u8>> {
    let len = u16::try_from(name.len()).ok().filter(|len| (1..=MOST_OF_A_NAME).contains(&usize::from(*len)));
    let mut out = Zeroizing::new(Vec::with_capacity(NAME_MARK.len() + 3 + name.len() + plain.len()));
    if let Some(len) = len {
        out.extend_from_slice(NAME_MARK);
        out.push(u8::from(shared));
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(name.as_bytes());
    }
    out.extend_from_slice(plain);
    out
}

/// A blob's plaintext split into the file it names (`None`: it names none, or its mark is not whole) and the rest.
pub(crate) fn split_name(plain: &[u8]) -> (Option<DraftOf<'_>>, &[u8]) {
    let marked = || {
        let (shared, rest) = plain.strip_prefix(NAME_MARK.as_slice())?.split_first()?;
        let (len, rest) = rest.split_first_chunk::<2>()?;
        let len = usize::from(u16::from_be_bytes(*len));
        let (name, rest) = rest.split_at_checked(len).filter(|(name, _)| !name.is_empty())?;
        Some((DraftOf { name: std::str::from_utf8(name).ok()?, shared: *shared == 1 }, rest))
    };
    match marked() {
        Some((of, rest)) => (Some(of), rest),
        None => (None, plain),
    }
}

/// Marks a blob's plaintext that starts with the write it was typed after: one byte of length, then the write's id, before
/// the content id. A blob written before this field never carries it.
const AFTER_MARK: &[u8; 8] = b"BBRC-AFT";

/// Marks a blob's plaintext that starts with the editor's content id (8 bytes, big endian) before the package. A
/// package starts with a zip signature, so a blob written before this field never carries the mark.
const CONTENT_MARK: &[u8; 8] = b"BBRC-CID";

/// The draft's plaintext: the editor content id the package was taken at, then the package.
pub fn stamp_content_id(content: u64, package: &[u8]) -> Zeroizing<Vec<u8>> {
    stamp_draft(None, Some(content), package)
}

/// The draft's plaintext: the write it was typed after (left out when there is none, or its id is empty or longer than 255
/// bytes), the editor content id the package was taken at (left out when it is not known), then the package.
pub fn stamp_draft(after: Option<&str>, content: Option<u64>, package: &[u8]) -> Zeroizing<Vec<u8>> {
    let after = after.and_then(|write| Some((u8::try_from(write.len()).ok().filter(|len| *len > 0)?, write)));
    let marks = AFTER_MARK.len() + 1 + after.map_or(0, |(len, _)| usize::from(len)) + CONTENT_MARK.len() + 8;
    let mut out = Zeroizing::new(Vec::with_capacity(marks + package.len()));
    if let Some((len, write)) = after {
        out.extend_from_slice(AFTER_MARK);
        out.push(len);
        out.extend_from_slice(write.as_bytes());
    }
    if let Some(content) = content {
        out.extend_from_slice(CONTENT_MARK);
        out.extend_from_slice(&content.to_be_bytes());
    }
    out.extend_from_slice(package);
    out
}

/// A blob's plaintext split into the write it was typed after (`None`: it names none, or its mark is not whole) and the
/// rest, both without the name of its file.
pub fn split_after(plain: &[u8]) -> (Option<&str>, &[u8]) {
    let plain = split_name(plain).1;
    let marked = || {
        let (len, rest) = plain.strip_prefix(AFTER_MARK.as_slice())?.split_first()?;
        let (write, rest) = rest.split_at_checked(usize::from(*len)).filter(|(write, _)| !write.is_empty())?;
        Some((std::str::from_utf8(write).ok()?, rest))
    };
    match marked() {
        Some((write, rest)) => (Some(write), rest),
        None => (None, plain),
    }
}

/// A blob's plaintext split into its content id (`None`: an old blob, no field) and the package.
pub fn split_content_id(plain: &[u8]) -> (Option<u64>, &[u8]) {
    let plain = split_after(plain).1;
    match plain.strip_prefix(CONTENT_MARK.as_slice()).and_then(|rest| rest.split_first_chunk::<8>()) {
        Some((id, package)) => (Some(u64::from_be_bytes(*id)), package),
        None => (None, plain),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Where `data` goes at `path`: a new name, synced, then renamed over the old one. `before_rename` is the seam a
/// test uses to stop between the write and the rename.
fn replace_file(path: &Path, data: &[u8], before_rename: impl FnOnce() -> bool) -> std::io::Result<()> {
    let mut new = path.as_os_str().to_owned();
    new.push(NEW_SUFFIX);
    let new = PathBuf::from(new);
    {
        let mut file = OpenOptions::new().write(true).create(true).truncate(true).open(&new)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    if !before_rename() {
        return Ok(());
    }
    fs::rename(&new, path)?;
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// The folder of one account and its key. Everything the engine calls does its work here.
pub(crate) struct Store<'a> {
    dir: PathBuf,
    account: String,
    master: &'a MasterKey,
}

impl<'a> Store<'a> {
    pub(crate) fn new(state_dir: &Path, account_id: &str, master: &'a MasterKey) -> Self {
        Self { dir: account_dir(state_dir, account_id), account: account_id.to_string(), master }
    }

    fn blob_path(&self, file_id: &str) -> PathBuf {
        self.dir.join(hashed(&[&self.account, file_id]))
    }

    fn read_index(&self) -> Vec<String> {
        let Ok(sealed) = fs::read(self.dir.join(INDEX_NAME)) else { return Vec::new() };
        let Ok((_, plain)) = open_recovery_snapshot(self.master, INDEX_ID, &sealed) else { return Vec::new() };
        let mut ids = Vec::new();
        let mut rest: &[u8] = &plain;
        while let Some((len, tail)) = rest.split_first_chunk::<4>() {
            let len = u32::from_be_bytes(*len) as usize;
            let Some(id) = tail.get(..len).and_then(|b| std::str::from_utf8(b).ok()) else { break };
            ids.push(id.to_string());
            rest = &tail[len..];
            if ids.len() >= MAX_ENTRIES {
                break;
            }
        }
        ids
    }

    fn write_index(&self, ids: &[String]) -> Result<(), RecoveryRefused> {
        let mut plain = Zeroizing::new(Vec::new());
        for id in ids {
            plain.extend_from_slice(&(id.len() as u32).to_be_bytes());
            plain.extend_from_slice(id.as_bytes());
        }
        let meta = SnapshotMeta { base_version: 0, saved_at: now(), kind: 1 };
        let sealed = seal_recovery_snapshot(self.master, INDEX_ID, &meta, &plain).map_err(|_| RecoveryRefused::Failed)?;
        replace_file(&self.dir.join(INDEX_NAME), &sealed, || true).map_err(|_| RecoveryRefused::Failed)
    }

    pub(crate) fn put(&self, file_id: &str, base: i64, bytes: &[u8]) -> Result<(), RecoveryRefused> {
        self.put_stopping_at(file_id, base, bytes, || true)
    }

    fn put_stopping_at(
        &self,
        file_id: &str,
        base: i64,
        bytes: &[u8],
        before_rename: impl FnOnce() -> bool,
    ) -> Result<(), RecoveryRefused> {
        if file_id == INDEX_ID || bytes.len() > MAX_SNAPSHOT_BYTES || base < 0 {
            return Err(RecoveryRefused::Refused);
        }
        let kind = kind_of(bytes).ok_or(RecoveryRefused::Refused)?;
        let meta = SnapshotMeta { base_version: base, saved_at: now(), kind };
        let sealed = seal_recovery_snapshot(self.master, file_id, &meta, bytes).map_err(|_| RecoveryRefused::Failed)?;
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        fs::create_dir_all(&self.dir).map_err(|_| RecoveryRefused::Failed)?;
        let mut ids = self.read_index();
        if !ids.iter().any(|id| id == file_id) {
            if ids.len() >= MAX_ENTRIES {
                return Err(RecoveryRefused::Refused);
            }
            ids.push(file_id.to_string());
            self.write_index(&ids)?;
        }
        replace_file(&self.blob_path(file_id), &sealed, before_rename).map_err(|_| RecoveryRefused::Failed)
    }

    /// Take in the blobs put aside in `aside`, if any. A document that has a blob here keeps this one, the newer.
    /// Cut short, the rest stays aside for the next call.
    fn take_in(&self, aside: &Path) -> std::io::Result<()> {
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        if !aside.exists() {
            return Ok(());
        }
        let _ = fs::remove_dir(&self.dir); // Only when it is empty.
        if !self.dir.exists() {
            return fs::rename(aside, &self.dir);
        }
        let theirs = Store { dir: aside.to_path_buf(), account: self.account.clone(), master: self.master };
        let mut ids = self.read_index();
        for file_id in theirs.read_index() {
            let (from, to) = (theirs.blob_path(&file_id), self.blob_path(&file_id));
            if to.exists() || !from.exists() {
                continue;
            }
            if !ids.contains(&file_id) {
                ids.push(file_id);
                self.write_index(&ids).map_err(|_| std::io::Error::other("index"))?;
            }
            fs::rename(from, to)?;
        }
        fs::remove_dir_all(aside)
    }

    pub(crate) fn list(&self) -> Vec<RecoveryEntry> {
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        for file_id in self.read_index() {
            // Display only: the blob is authenticated when it is taken.
            let Ok(head) = read_head(&self.blob_path(&file_id)) else { continue };
            let Ok(meta) = peek_snapshot_meta(&head) else { continue };
            out.push(RecoveryEntry { file_id, saved_at: meta.saved_at, base: meta.base_version });
        }
        out
    }

    pub(crate) fn take(&self, file_id: &str) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        let sealed = fs::read(self.blob_path(file_id)).map_err(|_| RecoveryRefused::NotFound)?;
        open_recovery_snapshot(self.master, file_id, &sealed)
            .map(|(_, plain)| plain)
            .map_err(|_| RecoveryRefused::NotFound)
    }

    /// The draft of `file_id` was typed after the save `write`, which became `version`: it names that version from now on,
    /// with the time it had, and no write. `false`: another draft is here by now, and nothing is changed.
    pub(crate) fn follow(&self, file_id: &str, write: &str, version: i64) -> Result<bool, RecoveryRefused> {
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        let blob = self.blob_path(file_id);
        let sealed = fs::read(&blob).map_err(|_| RecoveryRefused::NotFound)?;
        let (meta, plain) =
            open_recovery_snapshot(self.master, file_id, &sealed).map_err(|_| RecoveryRefused::NotFound)?;
        let (of, unnamed) = split_name(&plain);
        let (after, rest) = split_after(unnamed);
        if after != Some(write) {
            return Ok(false);
        }
        let named = of.map(|of| stamp_name(of.name, of.shared, rest));
        let rest = named.as_ref().map_or(rest, |named| named.as_slice());
        let meta = SnapshotMeta { base_version: version, saved_at: meta.saved_at, kind: meta.kind };
        let sealed = seal_recovery_snapshot(self.master, file_id, &meta, rest).map_err(|_| RecoveryRefused::Failed)?;
        replace_file(&blob, &sealed, || true).map_err(|_| RecoveryRefused::Failed)?;
        Ok(true)
    }

    pub(crate) fn discard(&self, file_id: &str) -> Result<(), RecoveryRefused> {
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        self.remove(file_id)
    }

    /// [`Self::discard`], only while the blob still holds `plain`: a draft written meanwhile stays.
    pub(crate) fn discard_if_same(&self, file_id: &str, plain: &[u8]) -> Result<(), RecoveryRefused> {
        let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
        if self.take(file_id)?.as_slice() != plain {
            return Ok(());
        }
        self.remove(file_id)
    }

    /// The blob and its line in the index go. The caller holds [`WRITE`].
    fn remove(&self, file_id: &str) -> Result<(), RecoveryRefused> {
        let blob = self.blob_path(file_id);
        for path in [blob.clone(), PathBuf::from(format!("{}{NEW_SUFFIX}", blob.display()))] {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(RecoveryRefused::Failed),
            }
        }
        let mut ids = self.read_index();
        let before = ids.len();
        ids.retain(|id| id != file_id);
        if ids.len() != before {
            if ids.is_empty() {
                let _ = fs::remove_file(self.dir.join(INDEX_NAME));
            } else {
                self.write_index(&ids)?;
            }
        }
        Ok(())
    }
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut head = vec![0u8; 22];
    File::open(path)?.read_exact(&mut head)?;
    Ok(head)
}

fn account_dir(state_dir: &Path, account_id: &str) -> PathBuf {
    state_dir.join(FOLDER).join(hashed(&["account", account_id]))
}

/// Where the blobs of the account `user_id` wait while another account is the current one.
fn aside_dir(state_dir: &Path, user_id: &str) -> PathBuf {
    state_dir.join(FOLDER).join(hashed(&["aside", &user_id.trim().to_ascii_lowercase()]))
}

/// Move the account's folder aside for `user_id`. Fails, and moves nothing, over blobs that already wait there.
fn set_aside(state_dir: &Path, account_id: &str, user_id: &str) -> std::io::Result<()> {
    let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    match fs::rename(account_dir(state_dir, account_id), aside_dir(state_dir, user_id)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Delete every blob of the account (and the folder). Nothing there is kept.
pub(crate) fn wipe_account(state_dir: &Path, account_id: &str) -> std::io::Result<()> {
    wipe_dir(&account_dir(state_dir, account_id))
}

fn wipe_dir(dir: &Path) -> std::io::Result<()> {
    let _one = WRITE.lock().unwrap_or_else(|p| p.into_inner());
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Something waits aside for `user_id`. Only the folder is looked at: no blob is opened, and none goes. A folder that
/// is there and cannot be read counts as one that holds something.
fn holds_aside(state_dir: &Path, user_id: &str) -> bool {
    if user_id.trim().is_empty() {
        return false;
    }
    match fs::read_dir(aside_dir(state_dir, user_id)) {
        Ok(mut entries) => entries.next().is_some(),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    }
}

impl<C: CredentialStores> Engine<C> {
    fn recovery_store<T>(
        &self,
        session: SessionGeneration,
        with: impl FnOnce(&Store<'_>) -> Result<T, RecoveryRefused>,
    ) -> Result<T, RecoveryRefused> {
        self.recovery_store_as(session, false, with)
    }

    /// `after_screen_lock`: a put may also use a screen lock's short grant (office_session_end), so the work typed
    /// before the lock is still sealed. Only a put: a read or a delete under a locked screen stays refused.
    fn recovery_store_as<T>(
        &self,
        session: SessionGeneration,
        after_screen_lock: bool,
        with: impl FnOnce(&Store<'_>) -> Result<T, RecoveryRefused>,
    ) -> Result<T, RecoveryRefused> {
        let key = match self.edit_credentials(session) {
            Ok((_token, key)) => key,
            Err(_) if after_screen_lock => self.screen_flush_key(session).ok_or(RecoveryRefused::NotSignedIn)?,
            Err(_) => return Err(RecoveryRefused::NotSignedIn),
        };
        let master = MasterKey::from_bytes(*key);
        with(&Store::new(&self.config.state_dir, &self.config.account_id, &master))
    }

    /// WRITES (the disk): the working copy `bytes` of the document `file_id`, edited from version `base`, as this
    /// document's one blob (the previous blob stays until this one is complete). The file's name is sealed with it: the one
    /// its row has, else the one the previous blob has.
    pub fn put_office_snapshot_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        base: i64,
        bytes: &Zeroizing<Vec<u8>>,
    ) -> Result<(), RecoveryRefused> {
        let row = self.name_of_draft(session, file_id);
        self.recovery_store_as(session, true, |s| {
            let before = if row.is_none() { s.take(file_id).ok() } else { None };
            let of = match &row {
                Some((name, shared)) => Some(DraftOf { name, shared: *shared }),
                None => before.as_ref().and_then(|plain| split_name(plain).0),
            };
            let named = of.map(|of| stamp_name(of.name, of.shared, bytes));
            // The name never makes a document too large to be kept.
            match named.filter(|named| named.len() <= MAX_SNAPSHOT_BYTES) {
                Some(named) => s.put(file_id, base, &named),
                None => s.put(file_id, base, bytes),
            }
        })
    }

    /// The name of `file_id` and whether it is in something shared with this account, by its row. `None`: it has none, or
    /// it can not be asked now (a lock of the screen is closing the local state).
    fn name_of_draft(&self, session: SessionGeneration, file_id: &str) -> Option<(String, bool)> {
        let state = self.local_state().ok().filter(|state| state.session() == session)?;
        let read = state.with(|db| {
            let row = db.get_file(file_id).ok()??;
            let shared = db.get_file_contract_state(file_id).ok()?.is_some_and(|contract| contract.is_shared());
            let name = row.path.trim_matches('/').rsplit('/').next().unwrap_or_default().to_string();
            Some((name, shared))
        });
        read.ok()?.filter(|(name, _)| !name.is_empty())
    }

    /// The documents of this account that have a blob, those put aside at a switch of account included.
    pub fn office_snapshots_for(&self, session: SessionGeneration) -> Result<Vec<RecoveryEntry>, RecoveryRefused> {
        let aside = self.own_account_id().map(|id| aside_dir(&self.config.state_dir, &id));
        self.recovery_store(session, |s| {
            if aside.is_some_and(|aside| s.take_in(&aside).is_err()) {
                tracing::warn!("office recovery blobs put aside at a switch were not taken in");
            }
            Ok(s.list())
        })
    }

    /// The document's blob, opened. It stays until [`Self::discard_office_snapshot_for`].
    pub fn take_office_snapshot_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
    ) -> Result<Zeroizing<Vec<u8>>, RecoveryRefused> {
        self.recovery_store(session, |s| s.take(file_id))
    }

    /// WRITES (the disk), a worker's, as a file is opened: a draft that was typed after a save whose upload has landed since
    /// names the version that save became. A draft that names no save, one whose save still waits or is not known any
    /// more, and one written again meanwhile stay as they are.
    pub fn follow_landed_snapshot_for(&self, session: SessionGeneration, file_id: &str) -> Result<(), RecoveryRefused> {
        let entries = self.office_snapshots_for(session)?;
        let Some(entry) = entries.into_iter().find(|entry| entry.file_id == file_id) else {
            return Ok(());
        };
        let plain = self.take_office_snapshot_for(session, file_id)?;
        let Some(write) = split_after(&plain).0 else {
            return Ok(());
        };
        // The local state is let go before the store is written.
        let landed = {
            let state = self.local_state().map_err(|_| RecoveryRefused::NotSignedIn)?;
            if state.session() != session {
                return Err(RecoveryRefused::NotSignedIn);
            }
            state
                .with(|db| db.landed_write_version(write))
                .map_err(|_| RecoveryRefused::NotSignedIn)?
                .map_err(|_| RecoveryRefused::Failed)?
        };
        match landed.filter(|version| *version > entry.base) {
            Some(version) => self.recovery_store(session, |s| s.follow(file_id, write, version)).map(|_| ()),
            None => Ok(()),
        }
    }

    /// WRITES (the disk): delete the document's blob.
    pub fn discard_office_snapshot_for(&self, session: SessionGeneration, file_id: &str) -> Result<(), RecoveryRefused> {
        self.recovery_store(session, |s| s.discard(file_id))
    }

    /// WRITES (the disk): delete the document's blob, only while it still holds `plain`.
    pub(super) fn discard_office_snapshot_if_same(
        &self,
        session: SessionGeneration,
        file_id: &str,
        plain: &[u8],
    ) -> Result<(), RecoveryRefused> {
        self.recovery_store(session, |s| s.discard_if_same(file_id, plain))
    }

    /// WRITES (the disk), before the session of `user_id` leaves for another account's: its blobs wait for it. `Err`:
    /// nothing was moved, and the next account would write over them.
    pub(super) fn set_office_recovery_aside(&self, user_id: &str) -> std::io::Result<()> {
        // What an earlier switch put aside comes in first, or there is no place for these.
        let _ = self.office_snapshots_for(self.acct.session_generation());
        set_aside(&self.config.state_dir, &self.config.account_id, user_id)
    }

    /// Whether unsaved changes of `user_id`, an account that is not the current one, wait on this computer: its
    /// sign-out deletes them ([`Self::sign_out_parked_account`]), so it is asked first. Opens and deletes nothing.
    pub fn keeps_unsaved_aside(&self, user_id: &str) -> bool {
        holds_aside(&self.config.state_dir, user_id)
    }

    /// WRITES (the disk): the blobs that wait for `user_id` go, at its sign-out. A failure is logged.
    pub(super) fn wipe_office_recovery_aside(&self, user_id: &str) {
        if wipe_dir(&aside_dir(&self.config.state_dir, user_id)).is_err() {
            tracing::warn!("office recovery blobs put aside not deleted at sign-out");
        }
    }

    /// WRITES (the disk), inside the sign-out past its stop gate: every blob of this account goes. A failure is
    /// logged (no name, no path) and does not stop the sign-out.
    pub(super) fn wipe_office_recovery_at_session_end(&self) {
        if wipe_account(&self.config.state_dir, &self.config.account_id).is_err() {
            tracing::warn!("office recovery blobs not deleted at sign-out");
        }
    }
}

#[cfg(test)]
mod office_recovery_tests {
    use super::*;

    const F1: &str = "11111111-1111-4111-8111-111111111111";
    const F2: &str = "22222222-2222-4222-8222-222222222222";
    const MARKER: &str = "TOP-SECRET-MARKER-9f3a";

    fn key(n: u8) -> MasterKey {
        MasterKey::from_bytes([n; 32])
    }

    /// A package the kind check accepts, with a marker inside.
    fn package(marker: &str) -> Vec<u8> {
        let mut v = marker.as_bytes().to_vec();
        v.extend_from_slice(b"word/document.xml");
        v
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        fn walk(d: &Path, out: &mut Vec<PathBuf>) {
            let Ok(rd) = fs::read_dir(d) else { return };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() { walk(&p, out) } else { out.push(p) }
            }
        }
        let mut out = Vec::new();
        walk(dir, &mut out);
        out
    }

    #[test]
    fn office_recovery_content_id_round_trips_and_old_blobs_have_none() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 3, &stamp_content_id(42, &package(MARKER))).unwrap();
        let plain = s.take(F1).unwrap();
        assert_eq!(split_content_id(&plain), (Some(42), package(MARKER).as_slice()));
        s.put(F2, 3, &package(MARKER)).unwrap();
        let old = s.take(F2).unwrap();
        assert_eq!(split_content_id(&old), (None, package(MARKER).as_slice()));
        assert_eq!(split_content_id(b"BBRC-CID\x01"), (None, b"BBRC-CID\x01".as_slice()));
    }

    #[test]
    fn office_recovery_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 7, &package(MARKER)).unwrap();
        let list = s.list();
        assert_eq!(list.len(), 1);
        assert_eq!((list[0].file_id.as_str(), list[0].base), (F1, 7));
        assert_eq!(&**s.take(F1).unwrap(), package(MARKER).as_slice());
        s.discard(F1).unwrap();
        assert!(s.list().is_empty());
        assert_eq!(s.take(F1).unwrap_err(), RecoveryRefused::NotFound);
    }

    #[test]
    fn office_recovery_other_account_or_file_does_not_open() {
        let tmp = tempfile::tempdir().unwrap();
        let (k1, k2) = (key(1), key(2));
        let s1 = Store::new(tmp.path(), "acct", &k1);
        s1.put(F1, 1, &package(MARKER)).unwrap();
        // Same folder, another key: does not open.
        let s2 = Store::new(tmp.path(), "acct", &k2);
        assert_eq!(s2.take(F1).unwrap_err(), RecoveryRefused::NotFound);
        // The blob moved to another file's slot: does not open.
        let from = s1.blob_path(F1);
        fs::copy(&from, s1.blob_path(F2)).unwrap();
        assert_eq!(s1.take(F2).unwrap_err(), RecoveryRefused::NotFound);
        // Another account's folder holds nothing of this one's.
        let other = Store::new(tmp.path(), "acct-b", &k1);
        assert!(other.list().is_empty());
        assert_eq!(other.take(F1).unwrap_err(), RecoveryRefused::NotFound);
    }

    #[test]
    fn office_recovery_crash_between_write_and_rename_keeps_old_blob() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 1, &package("old")).unwrap();
        s.put_stopping_at(F1, 2, &package("new"), || false).unwrap();
        assert_eq!(&**s.take(F1).unwrap(), package("old").as_slice());
        assert_eq!(s.list()[0].base, 1);
        // The next put goes over the leftover new name.
        s.put(F1, 3, &package("newer")).unwrap();
        assert_eq!(&**s.take(F1).unwrap(), package("newer").as_slice());
    }

    #[test]
    fn office_recovery_sign_out_leaves_no_blob() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 1, &package(MARKER)).unwrap();
        s.put(F2, 1, &package(MARKER)).unwrap();
        s.put_stopping_at(F1, 2, &package(MARKER), || false).unwrap();
        wipe_account(tmp.path(), "acct").unwrap();
        assert!(files(tmp.path()).is_empty());
        assert!(s.list().is_empty());
        wipe_account(tmp.path(), "acct").unwrap();
    }

    #[test]
    fn office_recovery_put_aside_comes_back_and_the_newer_blob_wins() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        let aside = aside_dir(tmp.path(), "user-a");
        set_aside(tmp.path(), "acct", "user-a").unwrap(); // Nothing to put aside.
        s.put(F1, 1, &package("old")).unwrap();
        s.put(F2, 1, &package("other")).unwrap();
        set_aside(tmp.path(), "acct", "user-a").unwrap();
        assert!(s.list().is_empty());
        // One was written before they came back: it is the newer one of its document.
        s.put(F1, 2, &package("new")).unwrap();
        assert!(set_aside(tmp.path(), "acct", "user-a").is_err(), "never over blobs that wait");
        s.take_in(&aside).unwrap();
        assert_eq!(&**s.take(F1).unwrap(), package("new").as_slice());
        assert_eq!(&**s.take(F2).unwrap(), package("other").as_slice());
        assert_eq!(s.list().len(), 2);
        assert!(!aside.exists());
        // With nothing here the folder comes back whole.
        set_aside(tmp.path(), "acct", "user-a").unwrap();
        s.take_in(&aside).unwrap();
        assert_eq!(s.list().len(), 2);
    }

    #[test]
    fn changes_put_aside_are_seen_and_not_opened() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        assert!(!holds_aside(tmp.path(), "user-a"), "no folder");
        s.put(F1, 1, &package(MARKER)).unwrap();
        assert!(!holds_aside(tmp.path(), "user-a"), "the current account's own are not aside");
        set_aside(tmp.path(), "acct", "user-a").unwrap();
        let read = || files(tmp.path()).into_iter().map(|p| (fs::read(&p).unwrap(), p)).collect::<Vec<_>>();
        let before = read();
        assert!(holds_aside(tmp.path(), "user-a"));
        assert!(holds_aside(tmp.path(), " USER-A "), "the id as the folder's name takes it");
        assert!(!holds_aside(tmp.path(), "user-b"), "another account's are not this one's");
        assert!(!holds_aside(tmp.path(), "") && !holds_aside(tmp.path(), "  "), "no account");
        assert!(read() == before, "every blob is as it was");
        s.take_in(&aside_dir(tmp.path(), "user-a")).unwrap();
        assert!(!holds_aside(tmp.path(), "user-a"), "they came back");
        fs::create_dir_all(aside_dir(tmp.path(), "user-a")).unwrap();
        assert!(!holds_aside(tmp.path(), "user-a"), "an empty folder");
        // What cannot be read as a folder is asked about.
        fs::write(aside_dir(tmp.path(), "user-c"), b"x").unwrap();
        assert!(holds_aside(tmp.path(), "user-c"));
    }

    #[test]
    fn office_recovery_folder_holds_no_plaintext() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 1, &package(MARKER)).unwrap();
        s.put_stopping_at(F1, 2, &package(MARKER), || false).unwrap();
        let all = files(tmp.path());
        assert!(all.len() >= 2);
        for p in all {
            let name = p.to_string_lossy().into_owned();
            assert!(!name.contains(&F1[..8]) && !name.contains("acct"));
            let data = fs::read(&p).unwrap();
            assert!(!data.windows(MARKER.len()).any(|w| w == MARKER.as_bytes()));
            assert!(!data.windows(F1.len()).any(|w| w == F1.as_bytes()));
        }
    }

    #[test]
    fn a_texts_blob_is_told_from_a_documents() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        // Also when the text names a part of a package.
        let typed = "notes on word/document.xml\n";
        s.put(F1, 3, &stamp_content_id(7, &mark_text(typed))).unwrap();
        s.put(F2, 3, &stamp_content_id(7, &package(MARKER))).unwrap();
        assert_eq!(text_of(&s.take(F1).unwrap()), Some(typed));
        assert_eq!(text_of(&s.take(F2).unwrap()), None);
        // An empty text is a text.
        s.put(F1, 3, &mark_text("")).unwrap();
        assert_eq!(text_of(&s.take(F1).unwrap()), Some(""));
        for file in files(tmp.path()) {
            let data = fs::read(&file).unwrap();
            assert!(!data.windows(8).any(|w| w == TEXT_MARK), "sealed, the mark with it");
        }
    }

    #[test]
    fn a_draft_names_the_write_it_was_typed_after() {
        let packages = [Zeroizing::new(package(MARKER)), mark_text("typed")];
        for inner in &packages {
            let both = stamp_draft(Some("w1"), Some(7), inner);
            assert_eq!(split_after(&both).0, Some("w1"));
            assert_eq!(split_content_id(&both), (Some(7), inner.as_slice()));
            let write = stamp_draft(Some("w1"), None, inner);
            assert_eq!(split_after(&write), (Some("w1"), inner.as_slice()));
            assert_eq!(split_content_id(&write), (None, inner.as_slice()));
            let content = stamp_draft(None, Some(7), inner);
            assert_eq!(split_after(&content), (None, content.as_slice()));
            assert_eq!(split_content_id(&content), (Some(7), inner.as_slice()));
            assert_eq!(stamp_draft(None, None, inner).as_slice(), inner.as_slice());
            for plain in [&both, &write, &content] {
                assert_eq!(text_of(plain), text_of(inner));
                assert_eq!(kind_of(plain), Some(1));
            }
            // An id that does not fit its length byte, and an empty one, are left out.
            for write in ["", &"w".repeat(256)] {
                assert_eq!(stamp_draft(Some(write), None, inner).as_slice(), inner.as_slice());
            }
        }
        let whole = stamp_draft(Some("w1"), None, b"");
        for cut in 0..whole.len() {
            assert_eq!(split_after(&whole[..cut]), (None, &whole[..cut]), "cut short: no mark");
        }
        assert_eq!(split_after(b"BBRC-AFT\x00rest").0, None);
        assert_eq!(split_after(b"BBRC-AFT\x01\xffrest").0, None);
    }

    #[test]
    fn a_draft_carries_the_name_of_its_file() {
        let (name, long) = ("Plan \u{00E9}.docx", "n".repeat(MOST_OF_A_NAME + 1));
        for inner in [Zeroizing::new(package(MARKER)), mark_text("typed")] {
            for (after, content) in [(None, None), (Some("w1"), None), (None, Some(7)), (Some("w1"), Some(7))] {
                let plain = stamp_draft(after, content, &inner);
                for shared in [true, false] {
                    let named = stamp_name(name, shared, &plain);
                    let (of, rest) = split_name(&named);
                    assert!(of.is_some_and(|of| of.name == name && of.shared == shared));
                    assert_eq!(rest, plain.as_slice());
                    assert_eq!(split_after(&named), split_after(&plain));
                    assert_eq!(split_content_id(&named), (content, inner.as_slice()));
                    assert_eq!(text_of(&named), text_of(&inner));
                    assert_eq!(kind_of(&named), Some(1));
                }
                assert!(split_name(&plain).0.is_none(), "an older draft names none");
                assert_eq!(split_name(&plain).1, plain.as_slice());
                for left_out in ["", long.as_str()] {
                    assert_eq!(stamp_name(left_out, true, &plain).as_slice(), plain.as_slice());
                }
            }
        }
        let whole = stamp_name(name, true, b"");
        for cut in 0..whole.len() {
            let (of, rest) = split_name(&whole[..cut]);
            assert!(of.is_none() && rest == &whole[..cut], "cut short: no mark");
        }
        assert!(split_name(b"BBRC-NAM\x01\x00\x00rest").0.is_none(), "no name");
        assert!(split_name(b"BBRC-NAM\x01\x00\x01\xffrest").0.is_none(), "no text");
    }

    #[test]
    fn follow_keeps_the_name() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        let typed = stamp_draft(Some("w1"), Some(7), &package(MARKER));
        s.put(F1, 4, &stamp_name("Plan.docx", true, &typed)).unwrap();
        assert_eq!(s.follow(F1, "w1", 5), Ok(true));
        let plain = s.take(F1).unwrap();
        let (of, rest) = split_name(&plain);
        assert!(of.is_some_and(|of| of.name == "Plan.docx" && of.shared));
        assert_eq!(split_after(rest).0, None);
        assert_eq!(split_content_id(&plain), (Some(7), package(MARKER).as_slice()));
    }

    #[test]
    fn follow_leaves_a_draft_that_was_written_again() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        s.put(F1, 4, &stamp_draft(Some("w2"), None, &package(MARKER))).unwrap();
        let before = fs::read(s.blob_path(F1)).unwrap();
        assert_eq!(s.follow(F1, "w1", 5), Ok(false));
        assert_eq!(fs::read(s.blob_path(F1)).unwrap(), before);
        assert_eq!(s.follow(F1, "w2", 5), Ok(true));
        assert_eq!(s.list()[0].base, 5);
        assert_eq!(&**s.take(F1).unwrap(), package(MARKER).as_slice());
        assert_eq!(s.follow(F2, "w1", 5), Err(RecoveryRefused::NotFound));
    }

    #[test]
    fn office_recovery_refuses_non_packages() {
        let tmp = tempfile::tempdir().unwrap();
        let k = key(1);
        let s = Store::new(tmp.path(), "acct", &k);
        assert_eq!(s.put("f", 1, b"not a package").unwrap_err(), RecoveryRefused::Refused);
        assert!(files(tmp.path()).is_empty());
    }
}
