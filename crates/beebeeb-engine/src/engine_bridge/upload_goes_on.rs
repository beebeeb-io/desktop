//! A large upload that goes on where it was after a quit, an update or a restart: core's `BackgroundUploadPlanner`, with
//! the lanes of this app as the ones who send.
//!
//! Owns: the folder of one upload under `going-out/` in the state folder: at most the sealed pieces that are on their
//! way, and `plan.json`. No key, no plaintext and no name is in it. Must not: decide when an upload starts over
//! (`upload`), nor send anything.
//!
//! The order is core's: a piece is sealed, its plaintext is hashed, the plan is on disk, and only then it is sent.
//! Tests: `engine_bridge/tests/upload_goes_on.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use beebeeb_core::chunk_stream::ChunkEncryptor;
use beebeeb_core::kdf::FileKey;
use beebeeb_transfer::background::{
    BackgroundGrant, BackgroundRestore, BackgroundUploadPlanner, TransferRequest, UploadSourceIdentity,
};

use super::EngineError;
use super::chunk_lanes::UPLOAD_LANES;
use crate::state_db::UploadResume;

/// From this size on an upload keeps what it needs to go on. A smaller one is sent again in a minute or two.
const FROM: i64 = 256 * 1024 * 1024;
/// What stays free on the disk beside the pieces that are on their way.
const LEFT_FREE: u64 = 2 * 1024 * 1024 * 1024;
const PLAN: &str = "plan.json";
/// The folder in the state folder that holds one folder for each upload.
const GOING_OUT: &str = "going-out";
const NOT_WRITTEN: &str = "an upload that goes on could not be written";
const NOT_READ: &str = "an upload that goes on could not be read";

/// One upload's plan on disk, and the sealed pieces that are on their way.
pub(super) struct GoesOn {
    planner: BackgroundUploadPlanner,
    dir: PathBuf,
    /// The staged copy the pieces are sealed from.
    payload: PathBuf,
    /// The pieces that are in the plan on disk and not at the server yet, by their number.
    out: BTreeMap<u64, TransferRequest>,
}

/// The folder of the upload `op_id`. `None` for an id that is no plain name, and without a state folder.
pub(super) fn folder(identity: &'static crate::identity::EngineIdentity, op_id: &str) -> Option<PathBuf> {
    let plain = !op_id.is_empty() && op_id.len() <= 64 && op_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !plain {
        return None;
    }
    let state = crate::state_paths::beebeeb_state_dir_for(identity).ok()?;
    Some(state.join(GOING_OUT).join(op_id))
}

/// The plan of an upload that begins. `None`: it is a small one, or its folder cannot be made; it is sent without a plan.
pub(super) fn start(dir: PathBuf, session: &UploadResume, payload: &Path, staged_hash: Option<&str>) -> Option<GoesOn> {
    if session.payload_size < FROM {
        return None;
    }
    start_in(dir, session, payload, staged_hash)
}

/// [`start`] for an upload of any size.
pub(super) fn start_in(
    dir: PathBuf,
    session: &UploadResume,
    payload: &Path,
    staged_hash: Option<&str>,
) -> Option<GoesOn> {
    forget(&dir);
    let begun = begin(&dir, session, payload, staged_hash);
    if begun.is_none() {
        forget(&dir);
    }
    begun
}

fn begin(dir: &Path, session: &UploadResume, payload: &Path, staged_hash: Option<&str>) -> Option<GoesOn> {
    std::fs::create_dir_all(dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).ok()?;
    }
    if !has_room(dir, session) {
        return None;
    }
    let planner = BackgroundUploadPlanner::new(
        session.op_id.as_str(),
        session.upload_session_id.as_str(),
        session.server_file_id.as_str(),
        dir.to_path_buf(),
        room(session),
        session.chunk_size_bytes as u64,
        u32::try_from(session.chunk_count).ok()?,
        source(session, staged_hash),
    )
    .ok()?;
    let mut goes_on = GoesOn {
        planner,
        dir: dir.to_path_buf(),
        payload: payload.to_path_buf(),
        out: BTreeMap::new(),
    };
    // A folder that takes no plan is found here, before a piece depends on it.
    goes_on.write_down().ok()?;
    Some(goes_on)
}

/// The plan `dir` holds for `session`, ready to go on; `None`: the upload starts over. It reads the whole copy, so it
/// runs on a blocking thread only.
pub(super) fn restore(
    dir: PathBuf,
    session: &UploadResume,
    payload: &Path,
    staged_hash: Option<&str>,
) -> Option<GoesOn> {
    let bytes = std::fs::read(dir.join(PLAN)).ok()?;
    let current = source(session, staged_hash);
    let BackgroundRestore::Resumed(mut planner) = BackgroundUploadPlanner::from_bytes(&bytes, &dir, &current).ok()?
    else {
        return None;
    };
    let of = planner.restart_plan();
    if of.upload_session_id != session.upload_session_id || of.file_id != session.server_file_id {
        return None;
    }
    if planner.committed_chunks() as usize + planner.remaining_chunks() == 0 || !has_room(&dir, session) {
        return None;
    }
    // The copy is the one its pieces were sealed from, and it is whole.
    if !planner.staged_plaintext_matches(std::fs::File::open(payload).ok()?).ok()? {
        return None;
    }
    if let Some(expected) = staged_hash
        && !is_whole(payload, expected)
    {
        return None;
    }
    // Whoever was sending is gone with the program that asked: the same sealed pieces go out again.
    planner.sender_gone(|_, _| false);
    let mut goes_on = GoesOn {
        planner,
        dir,
        payload: payload.to_path_buf(),
        out: BTreeMap::new(),
    };
    goes_on.write_down().ok()?;
    goes_on.take_out();
    Some(goes_on)
}

impl GoesOn {
    /// The pieces the server has.
    pub(super) fn held(&self) -> BTreeSet<u64> {
        let sealed = u64::from(self.planner.committed_chunks()) + self.planner.remaining_chunks() as u64;
        (0..sealed).filter(|index| !self.out.contains_key(index)).collect()
    }

    /// The writer that goes on with the same version, at the first piece that was not sealed yet.
    pub(super) fn writer(&self, key: FileKey) -> Result<ChunkEncryptor, EngineError> {
        Ok(self
            .planner
            .resume_encryptor_with_file_key(key, self.open_payload()?)
            .map_err(anyhow::Error::new)?)
    }

    /// The sealed frame of piece `index`: the one on disk when it was sealed before, else the next one of `writer`, once
    /// the plan that names it is on disk.
    pub(super) fn frame(
        &mut self,
        index: u64,
        writer: &mut ChunkEncryptor,
        previous_counter: Option<u64>,
    ) -> Result<Vec<u8>, EngineError> {
        if !self.out.contains_key(&index) {
            let grant = BackgroundGrant {
                index: u32::try_from(index).map_err(anyhow::Error::new)?,
                url: index.to_string(),
                headers: Vec::new(),
                commit_path: None,
                requires_upload_token: false,
            };
            let staged = self
                .planner
                .stage_available(writer, &[grant], previous_counter)
                .map_err(anyhow::Error::new)?;
            if staged.staged != 1 {
                return Err(anyhow::anyhow!("an upload that goes on had no room for its next piece").into());
            }
            let payload = self.open_payload()?;
            self.planner
                .record_staged_plaintext_hash(payload)
                .map_err(anyhow::Error::new)?;
            self.write_down()?;
            self.take_out();
        }
        let request = self
            .out
            .get(&index)
            .ok_or_else(|| anyhow::anyhow!("an upload that goes on lost its next piece"))?;
        std::fs::read(&request.body_path).map_err(|error| told(error, NOT_READ))
    }

    /// The server has piece `index`. Its file goes only after the plan without it is on disk. A plan that cannot be
    /// written now ends nothing: it still names the piece, which is sent once more after a restart, as the same sealed
    /// bytes, and the next plan that is written puts it right.
    pub(super) fn landed(&mut self, index: u64) {
        let Some(request) = self.out.remove(&index) else {
            return;
        };
        self.planner.transfer_finished(&request.ticket, 200, None, None, b"", 0);
        if self.write_down().is_ok() {
            self.planner.delete_committed();
        }
    }

    /// Every piece the plan on disk names and that nobody sends yet. The word given as the token is none: `ApiClient`
    /// sends the pieces, and the `url` is only the piece's number.
    fn take_out(&mut self) {
        for request in self.planner.next_transfers(usize::MAX, "-", 0) {
            if let Ok(index) = request.url.parse::<u64>() {
                self.out.insert(index, request);
            }
        }
    }

    /// The plan as it is now, on disk: written beside the old one and put in its place whole.
    fn write_down(&mut self) -> Result<(), EngineError> {
        let bytes = self.planner.to_bytes().map_err(anyhow::Error::new)?;
        self.put_plan(&bytes).map_err(|error| told(error, NOT_WRITTEN))
    }

    fn put_plan(&self, bytes: &[u8]) -> std::io::Result<()> {
        let beside = self.dir.join("plan.json.new");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&beside)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&beside, self.dir.join(PLAN))?;
        #[cfg(unix)]
        std::fs::File::open(&self.dir)?.sync_all()?;
        Ok(())
    }

    fn open_payload(&self) -> Result<std::fs::File, EngineError> {
        std::fs::File::open(&self.payload).map_err(|error| told(error, NOT_READ))
    }
}

/// The upload of `dir` is over, or starts over: its sealed pieces and its plan go.
pub(super) fn forget(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => tracing::debug!(
            reason = super::error_category(&error),
            "upload: the folder of an upload was not removed"
        ),
    }
}

/// Once in a run of the program: the folders whose upload has no row any more go (one that was cancelled, or an account
/// that signed out). What is in them is sealed, and its key is not there.
pub(super) fn forget_ended(identity: &'static crate::identity::EngineIdentity, db: &crate::state_db::StateDb) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Ok(state) = crate::state_paths::beebeeb_state_dir_for(identity) else {
            return;
        };
        let Ok(folders) = std::fs::read_dir(state.join(GOING_OUT)) else {
            return;
        };
        for folder in folders.flatten() {
            if let Some(op_id) = folder.file_name().to_str()
                && matches!(db.get_upload_resume(op_id), Ok(None))
            {
                forget(&folder.path());
            }
        }
    });
}

/// The most the sealed pieces of one upload take on the disk: one for each lane, and two more.
fn room(session: &UploadResume) -> u64 {
    (UPLOAD_LANES as u64 + 2) * (session.chunk_size_bytes as u64 + 28)
}

/// Whether the disk of `dir`, which is there, has room for the pieces. A disk that does not say is taken to have it.
fn has_room(dir: &Path, session: &UploadResume) -> bool {
    crate::preview_store::disk_space(dir).is_none_or(|(_, free)| free >= LEFT_FREE + room(session))
}

/// What the plan knows the staged copy by.
fn source(session: &UploadResume, staged_hash: Option<&str>) -> UploadSourceIdentity {
    UploadSourceIdentity {
        size_bytes: session.payload_size as u64,
        modified_unix_ms: session.payload_mtime_ns / 1_000_000,
        content_hash: staged_hash.and_then(hash_bytes),
    }
}

/// 64 hex characters as their 32 bytes.
fn hash_bytes(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (at, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

/// Whether the copy at `payload` has the hash it was staged with.
fn is_whole(payload: &Path, expected: &str) -> bool {
    let Ok(file) = std::fs::File::open(payload) else {
        return false;
    };
    let check = crate::staged_payload::CopyCheck::new(expected.to_string());
    let mut copy = check.read(file);
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        match copy.read(&mut buffer) {
            Ok(0) => return check.verify().is_ok(),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// `error` under a fixed text, which names no path.
fn told(error: std::io::Error, text: &'static str) -> EngineError {
    anyhow::Error::new(error).context(text).into()
}
