//! Keep a file on this PC and save a text edit, for the native viewer window: the pieces the viewer's switch and
//! its editor ask of the engine, each for the session of the press (nothing changes unless the session in memory
//! is still that one).
//!
//! - [`Engine::edit_facts_for`]: the version the local state holds, whether the file is kept on this PC and
//!   whether the account may write it. Local state only, no network.
//! - [`Engine::save_text_for`]: the text as the file's next version, bound to the version it was edited from. It
//!   goes through the one write path every local edit takes (`EngineBridge::queue_file_provider_modify_from`: the staged
//!   copy, the queued upload, the sync's own conflict handling). A file whose version here is already past the
//!   base is [`SaveEnd::Conflict`] and nothing is written. A save that would be queued after an unsent write of the
//!   file that is not its own opening's is [`EditRefused::EarlierChangeNotSent`] ([`EditRefused::EarlierChangeHeld`]
//!   when that write is held back), and nothing is written.
//! - [`Engine::save_text_copy_for`]: Keep both: the text as a new file next to the first, under the
//!   Keep-both name every conflict copy takes; at the account's own top level when it can not add to that folder.
//! - A new file can be sent under another id than the one the window opened (it was in a folder of somebody else whose share
//!   ended): the window keeps its id, and everything here asks for the row under the id it has now (`row_id_of`).
//! - [`Engine::not_here_any_more`] and [`Engine::save_text_at_the_top_for`]: a file without a row (its share ended, or it
//!   was deleted for good): what its last change became, and the text as a new file at the account's own top level.
//!
//! BLOCKS: the state database and, for a save, up to [`LAND_WAIT`] for the upload to land (an Office save, mac-254,
//! answers as soon as it is durable on this PC: [`SaveEnd::Uploading`]): a worker's. Must not:
//! log a name, a path or a byte of the text. The text is held in an anonymous file the queue copies from, never
//! under a name of its own.

use std::collections::{BTreeMap, HashMap};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::{CredentialStores, Engine};
use crate::account::SessionGeneration;
use crate::api_client::ApiClient;
use crate::engine_bridge::{
    BehindAnotherWrite, CopyPlace, EngineBridge, FinderWriteItemKind, FinderWriteOutcome, FinderWriteTarget, home_name,
    keep_both_name, place_of_a_copy, remember_went, went_home, went_home_by,
};
use crate::state_db::{FileContractState, FileEntry, FileStatus, PinState, StagedSaveSource, StateDb};
use crate::write_token::ChainAfter;

/// How long a save waits for the upload to land before it says "stored here, sent later".
pub const LAND_WAIT: Duration = Duration::from_secs(20);
const LAND_POLL: Duration = Duration::from_millis(20);
/// mac-254: how long, and how often, the engine itself watches a background upload land (the host's own watch and the
/// queue outlive it: a landing after this is still a landing, only its timing line and local copy are not made).
const WATCH_LANDING: Duration = Duration::from_secs(600);
const WATCH_POLL: Duration = Duration::from_millis(100);

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
/// How long a save whose op left the queue without a landing is waited for before it is called not saved.
const GONE_GRACE: Duration = Duration::from_secs(2);

/// Where the last viewer save's time went, in ms: (encrypt + stage + queue, upload until it landed). Numbers only;
/// saves of the viewer run one at a time, and the Office save line (`office save: ...`) reads it.
static LAST_SAVE_MS: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((0, 0));

#[cfg(test)]
thread_local! {
    /// Runs once, on the saving thread, right after a save was stored and noted.
    static AFTER_ACCEPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// mac-247: the bytes of the last save that landed, kept in memory only (never written anywhere): the next open of the
/// file reads them when the row is still at that version, instead of a copy Finder may not hold yet.
struct SavedCopy {
    session: SessionGeneration,
    file_id: String,
    version: i64,
    bytes: Zeroizing<Vec<u8>>,
}

static SAVED_COPY: Mutex<Option<SavedCopy>> = Mutex::new(None);
/// A bigger document is not kept (the open reads it as before).
const SAVED_COPY_MAX: usize = 64 * 1024 * 1024;

/// The bytes saved as `version` of `file_id` in `session`, if they are the last save's.
pub(super) fn saved_copy(session: SessionGeneration, file_id: &str, version: i64) -> Option<Zeroizing<Vec<u8>>> {
    let held = SAVED_COPY.lock().ok()?;
    let copy = held.as_ref()?;
    (copy.session == session && copy.file_id == file_id && copy.version == version).then(|| copy.bytes.clone())
}

fn keep_saved_copy(session: SessionGeneration, file_id: &str, version: i64, bytes: &[u8]) {
    if bytes.len() > SAVED_COPY_MAX {
        return;
    }
    if let Ok(mut held) = SAVED_COPY.lock() {
        *held = Some(SavedCopy {
            session,
            file_id: file_id.to_string(),
            version,
            bytes: Zeroizing::new(bytes.to_vec()),
        });
    }
}

/// Drop the kept copy; its bytes are zeroized on drop.
fn clear_saved_copy() {
    if let Ok(mut held) = SAVED_COPY.lock() {
        *held = None;
    }
}

/// `(encrypt_ms, upload_ms)` of the last viewer save that landed (0, 0 before one did).
pub fn last_save_timing() -> (u64, u64) {
    LAST_SAVE_MS.lock().map_or((0, 0), |last| *last)
}

/// A save that ended as [`SaveEnd::Queued`]: which upload carries it, from which base, for which session and which
/// opening (`epoch`), under which write. Once that upload has landed, the version it became (the landing records it
/// for that write) is that opening's own: see [`ViewerSaves`].
#[derive(Clone)]
struct QueuedSave {
    session: SessionGeneration,
    /// The opening the save began under ([`Engine::viewer_opening`]).
    epoch: u64,
    base: i64,
    op_id: String,
    /// The write's token (`FpWrite::token`): the landing records the version it became under this write only.
    token: Option<String>,
    /// Another program made it: the opening took it over from the queue.
    elsewhere: bool,
}

/// A save as it outlives a lock: ids and the version it was made from. No key, no byte.
#[derive(Clone)]
struct OwnSave {
    op_id: String,
    base: i64,
    token: Option<String>,
    /// Another program made it: the opening took it over from the queue.
    elsewhere: bool,
}

/// What one opening of a file in the viewer saved of it: every save answered [`SaveEnd::Queued`] or
/// [`SaveEnd::Uploading`] whose end is not known yet, and every version its saves became, with the base each was
/// saved from. Each version is one write's own landing (the landing records it for that write, `landed_writes`), so
/// keeping them is safe: a version another device made is never one of them. Every unsettled save is kept, not
/// only the latest (drive-complete win-04): a save pressed while the one before it was still uploading left that
/// earlier save with no record, so the version it became read as another device's.
///
/// The record belongs to ONE opening (`epoch`): a new opening of the file
/// ([`Engine::viewer_opening`]) replaces it with an empty one of a new epoch, and every write to it
/// ([`remember_queued`], [`note_landed`], the read in [`own_versions`]) is refused unless it carries the record's own
/// session and epoch. A save or a read of an earlier opening, however late it runs, can never create, extend or change
/// the record of a later one: the check and the write are under one lock, and an epoch is never handed out twice.
pub(crate) struct ViewerSaves {
    session: SessionGeneration,
    epoch: u64,
    /// The saves whose end is not known yet, oldest first. Each leaves by its own end alone.
    queued: Vec<QueuedSave>,
    /// The version a save became → the base it was saved from.
    became: BTreeMap<i64, i64>,
    /// The latest save of this opening that was answered queued or uploading, and the version ITS upload became once
    /// it has landed: told by that save's own write, never by the version the file is at (which may be an earlier
    /// save's of this opening: `became` holds those too).
    latest: Option<LatestSave>,
    /// The saves of the opening before a lock, oldest first, until the local state was asked what became of them.
    carried: Vec<QueuedSave>,
}

/// The latest queued save of an opening, by its op: what the window asks to say "saved as version N".
#[derive(Clone)]
struct LatestSave {
    op_id: String,
    /// The version its landing recorded for its write (`None`: not landed, as far as is known).
    landed: Option<i64>,
}

/// The viewer's records of one account's runtime (`AccountRuntime::viewer_saves`), by file id. Emptied whenever its
/// session moves (a lock, a sign-out, a sign-in: `advance_session_generation_holding_session_write_lock`).
#[derive(Default)]
pub(crate) struct ViewerSavesStore(
    Mutex<HashMap<String, ViewerSaves>>,
    Mutex<Vec<tokio::task::AbortHandle>>,
    /// By opening epoch: the file and the opening's queued saves, oldest first ([`OwnSave`]: ids and the version each was
    /// made from, no byte and no key), so it outlives [`Self::clear`] and every `forget_save`: an answer given after a
    /// lock still names the save it replaces, and what became of a save is looked up after it ([`settle_carried`]). An
    /// epoch is never handed out twice, so another account's ids are never asked for.
    Mutex<HashMap<u64, (String, Vec<OwnSave>)>>,
    /// By opening epoch: the opening that goes on from it with the same window. Written before that opening copies the
    /// saves, so a save noted under the old one at the same moment is seen by one of the two.
    Mutex<HashMap<u64, u64>>,
);

impl ViewerSavesStore {
    /// Every record goes, every landing watch is stopped (its task drops the old session's token and key), and the
    /// kept plaintext copy is zeroized: a lock or sign-out leaves nothing of the old session running or in memory.
    pub(crate) fn clear(&self) {
        if let Ok(mut all) = self.0.lock() {
            all.clear();
        }
        if let Ok(mut watchers) = self.1.lock() {
            for watcher in watchers.drain(..) {
                watcher.abort();
            }
        }
        clear_saved_copy();
    }

    /// The opening `epoch` of `file_id` queued `save` (or carries it on).
    fn note_op(&self, file_id: &str, epoch: u64, save: &QueuedSave) {
        if let Ok(mut all) = self.2.lock() {
            let (file, saves) = all.entry(epoch).or_insert_with(|| (file_id.to_string(), Vec::new()));
            if file == file_id && !saves.iter().any(|own| own.op_id == save.op_id) {
                saves.push(OwnSave {
                    op_id: save.op_id.clone(),
                    base: save.base,
                    token: save.token.clone(),
                    elsewhere: save.elsewhere,
                });
            }
        }
    }

    /// The saves the opening `epoch` of `file_id` queued, oldest first.
    fn saves_of(&self, file_id: &str, epoch: u64) -> Vec<OwnSave> {
        self.2
            .lock()
            .ok()
            .and_then(|all| all.get(&epoch).filter(|(file, _)| file == file_id).map(|(_, saves)| saves.clone()))
            .unwrap_or_default()
    }

    /// The write of the last save of `file_id` this app queued or took on, of its latest opening that has one.
    fn last_write_of(&self, file_id: &str) -> Option<String> {
        let all = self.2.lock().ok()?;
        let of_the_file = all.iter().filter(|(_, (file, saves))| file == file_id && !saves.is_empty());
        let (_, (_, saves)) = of_the_file.max_by_key(|(epoch, _)| **epoch)?;
        // Another program's write that an opening took on is not this app's own.
        let last = saves.last().filter(|save| !save.elsewhere)?;
        crate::write_token::parse_token(last.token.as_deref()?).map(|token| token.write_id)
    }

    /// The ops the opening `epoch` of `file_id` queued, oldest first.
    fn ops_of(&self, file_id: &str, epoch: u64) -> Vec<String> {
        self.saves_of(file_id, epoch).into_iter().map(|save| save.op_id).collect()
    }

    /// Every save this app queued, of any opening.
    fn all_ops(&self) -> std::collections::HashSet<String> {
        let all = self.2.lock();
        all.map(|all| all.values().flat_map(|(_, saves)| saves.iter().map(|save| save.op_id.clone())).collect()).unwrap_or_default()
    }

    /// The ops of the opening `epoch` queued before `op_id`.
    fn ops_before(&self, file_id: &str, epoch: u64, op_id: &str) -> Vec<String> {
        let mut ops = self.ops_of(file_id, epoch);
        let at = ops.iter().position(|op| op == op_id).unwrap_or(0);
        ops.truncate(at);
        ops
    }

    /// The opening `to` continues `from` with what was typed still in the window: `from`'s saves are its own too, the
    /// earlier ones first and none twice.
    fn carry_ops(&self, file_id: &str, from: u64, to: u64) {
        let Ok(mut all) = self.2.lock() else {
            return;
        };
        let of = |epoch: u64| all.get(&epoch).filter(|(file, _)| file == file_id).map(|(_, saves)| saves.clone());
        let Some(mut saves) = of(from).filter(|saves| !saves.is_empty()) else {
            return;
        };
        for save in of(to).unwrap_or_default() {
            if !saves.iter().any(|own| own.op_id == save.op_id) {
                saves.push(save);
            }
        }
        all.insert(to, (file_id.to_string(), saves));
    }

    /// The opening `to` goes on from `from` with the same window.
    fn goes_on(&self, from: u64, to: u64) {
        if let Ok(mut all) = self.3.lock() {
            all.insert(from, to);
        }
    }

    /// The opening that goes on from `from`, when there is one.
    fn goes_on_as(&self, from: u64) -> Option<u64> {
        self.3.lock().ok().and_then(|all| all.get(&from).copied())
    }

    /// The opening `opening` goes on from no earlier one any more: it gets no save of theirs.
    fn stands_alone(&self, opening: u64) {
        if let Ok(mut all) = self.3.lock() {
            all.retain(|_, to| *to != opening);
        }
    }

    /// The opening `epoch` of `file_id` holds nothing any more of the saves it queued.
    fn forget_ops(&self, file_id: &str, epoch: u64) {
        if let Ok(mut all) = self.2.lock()
            && all.get(&epoch).is_some_and(|(file, _)| file == file_id)
        {
            all.remove(&epoch);
        }
    }

    /// A landing watch started for this store: [`Self::clear`] stops it.
    fn track_watcher(&self, handle: tokio::task::AbortHandle) {
        if let Ok(mut watchers) = self.1.lock() {
            watchers.retain(|w| !w.is_finished());
            watchers.push(handle);
        }
    }
}

/// The last epoch handed out, process-wide: never moved back, so an epoch is never used twice.
static EPOCHS: AtomicU64 = AtomicU64::new(0);

/// A new opening of `file_id` for `session`: the next epoch, and an empty record only that epoch writes. The records
/// of other sessions go (they can never be written again).
fn open_saves(store: &ViewerSavesStore, file_id: &str, session: SessionGeneration) -> u64 {
    let epoch = EPOCHS.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut all) = store.0.lock() {
        all.retain(|_, saves| saves.session == session);
        all.insert(
            file_id.to_string(),
            ViewerSaves {
                session,
                epoch,
                queued: Vec::new(),
                became: BTreeMap::new(),
                latest: None,
                carried: Vec::new(),
            },
        );
    }
    epoch
}

/// `change` on the record of `file_id`, only while it is the record of `session` and `epoch`: never one created
/// here, never another opening's. `false`: refused.
fn with_saves(
    store: &ViewerSavesStore,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
    change: impl FnOnce(&mut ViewerSaves),
) -> bool {
    let Ok(mut all) = store.0.lock() else {
        return false;
    };
    match all
        .get_mut(file_id)
        .filter(|saves| saves.session == session && saves.epoch == epoch)
    {
        Some(saves) => {
            change(saves);
            true
        }
        None => false,
    }
}

/// A save of its opening that is on its way: the opening's latest from now on. The earlier ones that have not
/// ended stay, each with its own write.
fn remember_queued(store: &ViewerSavesStore, file_id: &str, record: QueuedSave) -> bool {
    let (session, epoch) = (record.session, record.epoch);
    // Kept apart from the record below, which a lock or a later opening drops.
    store.note_op(file_id, epoch, &record);
    let noted = with_saves(store, file_id, session, epoch, |saves| {
        // This save is the opening's latest from now on: an earlier one's landing is not what the window waits for.
        saves.latest = Some(LatestSave {
            op_id: record.op_id.clone(),
            landed: None,
        });
        saves.queued.retain(|queued| queued.op_id != record.op_id);
        saves.queued.push(record.clone());
    });
    // The window went on under a later opening meanwhile (a lock came while this was stored): the save is that one's too.
    let mut at = epoch;
    while let Some(next) = store.goes_on_as(at).filter(|next| *next > at) {
        store.note_op(file_id, next, &record);
        if let Ok(mut all) = store.0.lock()
            && let Some(saves) = all.get_mut(file_id).filter(|saves| saves.epoch == next)
            && !saves.queued.iter().chain(&saves.carried).any(|known| known.op_id == record.op_id)
        {
            saves.carried.push(QueuedSave {
                session: saves.session,
                epoch: next,
                ..record.clone()
            });
        }
        at = next;
    }
    noted
}

/// The save `op_id` is not saved: it leaves no claim on the file, and nothing to wait for. Only that save: a
/// later save of the opening keeps its own record (drive-complete win-04: the end of one save wiped the next one's,
/// and the window then took its own version for another device's).
fn forget_save(saves: &mut ViewerSaves, op_id: &str) {
    saves.queued.retain(|queued| queued.op_id != op_id);
    if saves.latest.as_ref().is_some_and(|latest| latest.op_id == op_id) {
        saves.latest = None;
    }
}

/// `queued` landed as `version`: from now on `version` is its opening's own (noted before the record is let go, so
/// no read finds neither). Refused for any other opening.
fn note_landed(store: &ViewerSavesStore, file_id: &str, queued: &QueuedSave, version: i64) -> bool {
    with_saves(store, file_id, queued.session, queued.epoch, |saves| {
        saves.became.insert(version, queued.base);
        saves.queued.retain(|q| q.op_id != queued.op_id);
        // Only the latest save's landing is kept for the window: an earlier save that lands after a later one was
        // queued (it chained behind it) must not be taken for the later one's.
        if let Some(latest) = saves.latest.as_mut().filter(|latest| latest.op_id == queued.op_id) {
            latest.landed = Some(version);
        }
    })
}

/// `what` of the record of `file_id`, copied out, while it is the record of `session` and `epoch`.
fn record_of<T>(
    store: &ViewerSavesStore,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
    what: impl FnOnce(&ViewerSaves) -> T,
) -> Option<T> {
    let all = store.0.lock().ok()?;
    let saves = all.get(file_id)?;
    (saves.session == session && saves.epoch == epoch).then(|| what(saves))
}

/// What became of the saves an opening took over from the one before a lock: a landed one makes its version this
/// opening's own, a waiting one is queued again before the opening's own saves. Asked inside a read that is made
/// anyway; nothing carried: one look in memory.
fn settle_carried(
    store: &ViewerSavesStore,
    db: &crate::state_db::StateDb,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
) {
    use viewer_edit_landing::{look, Fate};
    let carried = record_of(store, file_id, session, epoch, |saves| saves.carried.clone()).unwrap_or_default();
    let Some(last) = carried.last().map(|save| save.op_id.clone()) else {
        return;
    };
    // The local state is read with no lock of the store held.
    let looked: Vec<_> = carried
        .into_iter()
        .map(|save| {
            // A landing between the two reads of one look gives Gone: asked once more.
            let fate = match look(db, file_id, &save, save.base) {
                Ok(Fate::Gone) => look(db, file_id, &save, save.base),
                fate => fate,
            };
            (save, fate)
        })
        .collect();
    // In the order they were stored, also one that was noted after the others were asked about.
    let order = store.ops_of(file_id, epoch);
    let place = |op_id: &str| order.iter().position(|op| op == op_id).unwrap_or(usize::MAX);
    with_saves(store, file_id, session, epoch, |saves| {
        let mut waiting = Vec::new();
        for (save, fate) in looked {
            // A look that failed leaves the save for the next read; one another read settled meanwhile is done.
            let Ok(fate) = fate else { continue };
            let Some(at) = saves.carried.iter().position(|carried| carried.op_id == save.op_id) else {
                continue;
            };
            saves.carried.remove(at);
            let landed = match fate {
                Fate::Landed(version) => {
                    saves.became.insert(version, save.base);
                    Some(version)
                }
                Fate::Waiting => None,
                // Refused, or gone without a landing: no claim on the file. Its id stays in the store, so the next save
                // replaces it.
                _ => continue,
            };
            // The window waits for the last save made before the lock, unless this opening has made one since.
            if save.op_id == last
                && saves.latest.as_ref().is_none_or(|latest| place(&latest.op_id) < place(&save.op_id))
            {
                saves.latest = Some(LatestSave {
                    op_id: save.op_id.clone(),
                    landed,
                });
            }
            if landed.is_none() && !saves.queued.iter().any(|queued| queued.op_id == save.op_id) {
                waiting.push(save);
            }
        }
        saves.queued.extend(waiting);
        saves.queued.sort_by_key(|queued| place(&queued.op_id));
    });
}

/// The versions the saves of the opening `epoch` made of `file_id` became, each with its base. Each of its queued
/// saves whose landing is known now (`landed_as`, asked with the records copied out: no lock is held while the local
/// state is read) is noted first, under that same opening only.
fn own_versions(
    store: &ViewerSavesStore,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
    landed_as: impl Fn(&QueuedSave) -> Option<i64>,
) -> BTreeMap<i64, i64> {
    for record in record_of(store, file_id, session, epoch, |saves| saves.queued.clone()).unwrap_or_default() {
        if let Some(version) = landed_as(&record).filter(|version| *version > record.base) {
            note_landed(store, file_id, &record, version);
        }
    }
    record_of(store, file_id, session, epoch, |saves| saves.became.clone()).unwrap_or_default()
}

/// The version the LATEST queued save of the opening `epoch` of `file_id` became, once its own upload has landed
/// (`landed_as` is asked for it with the record copied out, as for [`own_versions`]); `None` while it is on its way,
/// or when there is no such save. Never the version the file is at: that is also the version of an earlier save of
/// the opening, which is true of the file and not yet of the save the window is waiting for.
fn latest_landing(
    store: &ViewerSavesStore,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
    landed_as: impl Fn(&QueuedSave) -> Option<i64>,
) -> Option<i64> {
    // The queued save's landing is noted first when it is known now (the same read `own_versions` makes).
    own_versions(store, file_id, session, epoch, landed_as);
    record_of(store, file_id, session, epoch, |saves| {
        saves.latest.as_ref().and_then(|latest| latest.landed)
    })
    .flatten()
}

/// The version the landing recorded for `queued`'s own write (`landed_writes`, written in the landing's transaction
/// with the op's removal). `None`: still queued, or an op that left the queue without landing. Asked per write, never
/// of the file's held write: that names the file's NEWEST save, so an earlier save of the same opening, landing
/// while a later one was queued, had no answer here (drive-complete win-04).
fn landed_version(db: &crate::state_db::StateDb, _file_id: &str, queued: &QueuedSave) -> Option<i64> {
    let write = crate::write_token::parse_token(queued.token.as_deref()?)?;
    db.landed_write_version(&write.write_id).ok().flatten()
}

/// The base a save from `base` continues from: `base`, or `current` (read by the caller from the local state) when
/// every version after `base` up to `current` is one a save of this same opening (`epoch`) became: nobody else wrote
/// in between. Anything else stays `base`, so the save answers Conflict: another device's version, before or after
/// an own one, an op that left the queue without landing, a save of an earlier opening. The same question
/// [`EditFacts::own`] asks of the head (drive-complete win-04: this one used to want the head saved from exactly
/// `base`, which a second save pressed before the first one landed is not, so the person's own version read as a
/// conflict).
fn base_after_own_landed_save(
    store: &ViewerSavesStore,
    file_id: &str,
    session: SessionGeneration,
    epoch: u64,
    base: i64,
    current: i64,
    landed_as: impl Fn(&QueuedSave) -> Option<i64>,
) -> i64 {
    if current <= base {
        return base;
    }
    let own = own_versions(store, file_id, session, epoch, landed_as);
    if (base + 1..=current).all(|version| own.contains_key(&version)) {
        current
    } else {
        base
    }
}

/// What the local state says about a file the viewer has open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditFacts {
    /// The version the local state holds now (0: none recorded).
    pub version: i64,
    /// Kept on this PC (pinned, or inside a kept folder).
    pub kept: bool,
    /// The account may change the file.
    pub can_write: bool,
    /// The account may delete the file: it may change it, and it is not what somebody shared itself.
    pub can_trash: bool,
    /// The version the local state holds is one the saves of the asking opening became (a save answered
    /// [`SaveEnd::Queued`] included, once it landed): not another device's, and not another opening's.
    pub own: bool,
    /// A new file in a folder somebody else shared, whose newest bytes are staged on this PC: this version does not send
    /// it, so it has no version, and a save of it is answered [`SaveEnd::OnlyHere`].
    pub only_here: bool,
    /// A new file of the account's own whose create still waits in the queue on this PC: it has no version yet, and a
    /// save of it is stored behind that create and answered [`SaveEnd::Queued`].
    pub not_made_yet: bool,
}

/// Why nothing was done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditRefused {
    /// No session, or the session moved on since the press.
    NotSignedIn,
    /// The local state is not this account's, or cannot be read.
    Unavailable,
    /// The account may not change this file.
    ReadOnly,
    /// The file has no row here any more (its share ended, or it was deleted for good), or it is in the Trash.
    Gone,
    /// The write was refused or failed; nothing is stored.
    Failed,
    /// An earlier change to this file on this PC that is not this opening's own (an earlier opening's save, a File
    /// Provider save) has not been sent yet. Queued after it, this save would replace it unasked once both land
    /// . Nothing is stored; the edit stays with the viewer.
    EarlierChangeNotSent,
    /// As [`Self::EarlierChangeNotSent`], but the earlier change to this file on this PC is held back (parked: its
    /// write used up its tries; or a held edit of task 2524): it is not sent until it is settled in Sync history.
    /// Nothing is stored; the edit stays with the viewer.
    EarlierChangeHeld,
    /// The name is already taken in the folder.
    NameTaken,
    /// There is no room left for the new file.
    NoRoom,
    /// The new file is too large to make.
    TooLarge,
}

/// What a save came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveEnd {
    /// Stored and sent: the file's new version.
    Saved { version: i64 },
    /// Stored on this PC; the upload is not done yet (it is sent as soon as Beebeeb can be reached). `base`: the
    /// version it was saved from (the one this save continued from, which the view's text is then based on).
    Queued { base: i64 },
    /// Stored on this PC with the file, which is a new one in a folder somebody else shared: this version sends neither.
    /// `base`: as for [`Self::Queued`].
    OnlyHere { base: i64 },
    /// mac-254: stored on this PC for good (the sealed blob staged, the op queued) and on its way to Beebeeb in the
    /// background; the answer does not wait for the server. Its landing (or its refusal as stale) is told by the
    /// version the file is at, as an offline save's is. `base`: as for [`Self::Queued`].
    Uploading { base: i64 },
    /// The file is already past the version the edit began from. `refused`: the save the server refused, which stays
    /// stored on this PC until the person's answer or Sync history settles it. `None`: nothing was written.
    Conflict { theirs: i64, refused: Option<String> },
}

#[path = "viewer_edit_held.rs"]
mod viewer_edit_held;
#[path = "viewer_edit_landing.rs"]
mod viewer_edit_landing;
#[cfg(test)]
#[path = "viewer_edit_landing_tests.rs"]
mod viewer_edit_landing_tests;
#[cfg(test)]
#[path = "viewer_edit_superseded_tests.rs"]
mod viewer_edit_superseded_tests;

/// The file Keep both made.
#[derive(Clone, PartialEq, Eq)]
pub struct NewCopy {
    pub id: String,
    pub name: String,
    /// It is a new file in a folder somebody else shared: this version does not send it.
    pub only_here: bool,
    /// It is in the account's own top level, not next to the file it was made from.
    pub elsewhere: bool,
}

/// What the last change of a file that is not here any more became: a new own file, when this run of the app made one.
/// Its id and its name.
#[derive(Clone, PartialEq, Eq)]
pub struct NotHere {
    pub copy: Option<(String, String)>,
}

/// The contract and the row of a file a save or a copy is made of. `None`: it has none any more, or it is in the Trash,
/// where no save is taken.
fn changeable(db: &StateDb, file_id: &str) -> rusqlite::Result<Option<(FileContractState, FileEntry)>> {
    let (Some(contract), Some(row)) = (db.get_file_contract_state(file_id)?, db.get_file(file_id)?) else {
        return Ok(None);
    };
    Ok((row.status != FileStatus::Trashing).then_some((contract, row)))
}

/// The id the row of `file_id` has now: the one its create landed as, when that is another than it was made under.
pub(super) fn row_id_of(db: &StateDb, file_id: &str) -> rusqlite::Result<String> {
    Ok(db.resolve_alias(file_id)?.unwrap_or_else(|| file_id.to_string()))
}

/// The queued writes of `file_id`'s content, oldest first: each op's id and whether it makes the file.
fn content_writes(db: &StateDb, file_id: &str) -> rusqlite::Result<Vec<(String, bool)>> {
    use crate::state_db::OperationKind;
    Ok(db
        .list_operations_for_file(file_id)?
        .into_iter()
        .filter(|op| matches!(op.kind, OperationKind::UploadFile | OperationKind::UploadVersion))
        .map(|op| {
            let raw = op.metadata_json.as_deref().unwrap_or_default();
            let metadata = serde_json::from_str::<serde_json::Value>(raw).unwrap_or_default();
            let makes = metadata["operation"] == "create_file";
            (op.op_id, makes)
        })
        .collect())
}

/// The newest write of `file_id`, a file of the account's own whose create still waits in the queue on this PC (also one
/// that is held back). `None`: it is made, or its create carries no write of this code. The caller read that the file has
/// no version, and that it is not in a folder somebody else shared.
fn waits_for_its_create(db: &StateDb, file_id: &str) -> rusqlite::Result<Option<StagedSaveSource>> {
    let Some(save) = db.staged_save_source(file_id)? else {
        return Ok(None);
    };
    Ok(content_writes(db, file_id)?.iter().any(|(_, makes)| *makes).then_some(save))
}

/// `save` is a file's create with the bytes it was made with: every text of that file began from it. A later save that
/// took a create's role says whether it changed the name, which a create never does.
fn is_the_create(save: &StagedSaveSource) -> bool {
    save.metadata
        .as_ref()
        .is_some_and(|metadata| metadata["operation"] == "create_file" && metadata["name_changed"].is_null())
}

/// How a save goes on in the own file its words went to before.
enum GoesOn {
    /// What went there is the newest of that file: the save goes after it while it waits, else on the version it became.
    After {
        base: i64,
        waiting: Option<StagedSaveSource>,
    },
    /// Something else is in it by now, or what went there will not be sent by itself (`held_back`): nothing is written
    /// over it.
    Beside { held_back: Option<StagedSaveSource> },
}

/// How a save goes on in the file `file_id`, into which the write `write` put its earlier words, and the name of that
/// file. `None`: the file is gone, in the Trash, or not the account's own to change.
fn goes_on_in(db: &StateDb, file_id: &str, write: Option<&str>) -> rusqlite::Result<Option<(String, GoesOn)>> {
    let Some((contract, row)) = changeable(db, file_id)? else {
        return Ok(None);
    };
    if contract.is_shared() || !contract.can_write() {
        return Ok(None);
    }
    // The queue first: a landing between the two reads is then found by the save itself.
    let waiting = db.staged_save_source(file_id)?;
    let newest = db.held_write(file_id)?.filter(|held| write == Some(held.write_id.as_str()));
    let goes_on = match (newest, waiting) {
        (Some(held), Some(save)) if held.write_id == save.write_id && !save.parked => GoesOn::After {
            base: save.base,
            waiting: Some(save),
        },
        (Some(held), Some(save)) if held.write_id == save.write_id => GoesOn::Beside { held_back: Some(save) },
        (Some(held), None) if held.version == Some(contract.current_version) => GoesOn::After {
            base: contract.current_version,
            waiting: None,
        },
        _ => GoesOn::Beside { held_back: None },
    };
    Ok(Some((leaf_of(&row.path).to_string(), goes_on)))
}

impl<C: CredentialStores> Engine<C> {
    /// See the module's doc. `opening`: the epoch of the viewer's opening that asks ([`Self::viewer_opening`]).
    pub fn edit_facts_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
    ) -> Result<EditFacts, EditRefused> {
        let state = self.local_state().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        // The version first, then whether it is one the view's own saves became: a landing between the two reads
        // makes the version older than the landing, never another device's.
        let read = state
            .with(|db| {
                settle_carried(&self.acct.viewer_saves, db, file_id, session, opening);
                let at = row_id_of(db, file_id)?;
                let mut contract = db.get_file_contract_state(&at)?;
                let new = contract.as_ref().is_some_and(|contract| contract.current_version <= 0);
                let in_share = new && db.is_new_in_share(&at)?;
                let mut not_made_yet = false;
                if new && !in_share {
                    match waits_for_its_create(db, &at)? {
                        Some(save) => {
                            not_made_yet = true;
                            self.begins_from_its_create(db, session, file_id, opening, &save)?;
                        }
                        // Its create may have landed since the version was read.
                        None => contract = db.get_file_contract_state(&row_id_of(db, file_id)?)?,
                    }
                } else if in_share && let Some(save) = db.staged_save_source(&at)?.filter(|save| !save.parked) {
                    // The share can end, and the file is sent as an own one then: the version its create becomes is what
                    // the window shows.
                    self.begins_from_its_create(db, session, file_id, opening, &save)?;
                }
                let own = contract.as_ref().is_some_and(|contract| {
                    own_versions(&self.acct.viewer_saves, file_id, session, opening, |queued| {
                        landed_version(db, file_id, queued)
                    })
                    .contains_key(&contract.current_version)
                });
                let only_here = in_share && db.staged_save_source(&at)?.is_some_and(|save| !save.parked);
                Ok::<_, rusqlite::Error>((contract, own, only_here, not_made_yet))
            })
            .map_err(|_| EditRefused::NotSignedIn)?
            .map_err(|_| EditRefused::Unavailable)?;
        let (contract, own, only_here, not_made_yet) = read;
        let contract = contract.ok_or(EditRefused::Unavailable)?;
        Ok(EditFacts {
            version: contract.current_version,
            kept: contract.effective_pin_state() == PinState::Pinned,
            can_write: contract.can_write(),
            can_trash: contract.can_write() && !contract.is_share_root(),
            own,
            only_here,
            not_made_yet,
        })
    }

    /// The first look of the opening `opening` at a file that is not made yet, or that is new in a folder somebody else
    /// shared: what it shows began from the create that waits, so the opening carries that write on, and the version it
    /// lands as is the opening's own. Its saves go after it while nothing else is queued; a save that waits behind it too
    /// is carried on by the open that reads its bytes ([`Self::continue_unsent_save`]). Nothing when the opening knows a save already. `save`: the file's newest write.
    fn begins_from_its_create(
        &self,
        db: &StateDb,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
        save: &StagedSaveSource,
    ) -> rusqlite::Result<()> {
        let store = &self.acct.viewer_saves;
        let fresh = record_of(store, file_id, session, opening, |saves| {
            saves.queued.is_empty() && saves.carried.is_empty()
        });
        if fresh != Some(true) || !store.ops_of(file_id, opening).is_empty() {
            return Ok(());
        }
        let writes = content_writes(db, &row_id_of(db, file_id)?)?;
        let Some((create, _)) = writes.into_iter().find(|(_, makes)| *makes) else {
            return Ok(());
        };
        if create == save.op_id {
            // The create itself, or a save made in the app that took its role. One of another program that did is not
            // what an older text of the window was typed after.
            let made_in_app = save.metadata.as_ref().is_some_and(|metadata| metadata["made_in_app"] == true);
            if made_in_app || is_the_create(save) {
                self.continue_unsent_save(session, file_id, opening, save);
            }
        } else if let Some(write) = db.finder_write(&create)? {
            let token = crate::write_token::WriteToken {
                base: 0,
                write_id: write.write_id,
            };
            remember_queued(
                store,
                file_id,
                QueuedSave {
                    session,
                    epoch: opening,
                    base: 0,
                    op_id: create,
                    token: Some(token.render()),
                    elsewhere: false,
                },
            );
        }
        Ok(())
    }

    /// The file came in through a file request: nothing is written over it. Local state only. A worker's.
    pub fn came_through_a_request(&self, session: SessionGeneration, file_id: &str) -> bool {
        let Ok(state) = self.local_state() else {
            return false;
        };
        if state.session() != session {
            return false;
        }
        let record = state.with(|db| db.get_owned_key_record(file_id));
        matches!(record, Ok(Ok(Some(record))) if record.request_row)
    }

    /// The version the latest save of the opening `opening` of `file_id` that was answered [`SaveEnd::Queued`] or
    /// [`SaveEnd::Uploading`] became, once its upload has landed: the version the server gave THAT save. `Ok(None)`:
    /// it has not landed (or is not known to have), or there is no such save. Local state only, no network. The window
    /// says "saved as version N" from this and from nothing else: [`EditFacts::version`] is the version the file is
    /// at, which after an earlier save of the same opening is that save's, not the one being waited for.
    pub fn viewer_save_landed(
        &self,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
    ) -> Result<Option<i64>, EditRefused> {
        let state = self.local_state().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        state
            .with(|db| {
                settle_carried(&self.acct.viewer_saves, db, file_id, session, opening);
                latest_landing(&self.acct.viewer_saves, file_id, session, opening, |queued| {
                    landed_version(db, file_id, queued)
                })
            })
            .map_err(|_| EditRefused::NotSignedIn)
    }

    /// A new opening of `file_id` in the viewer (open, Try again, Show it), for `session`: its epoch, which it passes
    /// with every save and every read of the version. It holds none of the earlier openings' saves, so none of them is
    /// its own. While an earlier opening's save is still unsent (queued, or held back),
    /// a save of the new opening is refused ([`EditRefused::EarlierChangeNotSent`]), never queued after it. Once that
    /// save has landed, the version it became is announced as a newer version, and a save from the new opening's
    /// version answers Conflict, never continued from it. No write of an earlier opening reaches its record, whenever
    /// it runs.
    pub fn viewer_opening(&self, session: SessionGeneration, file_id: &str) -> u64 {
        open_saves(&self.acct.viewer_saves, file_id, session)
    }

    /// The opening `opening` read the staged copy of `save`, a write of the file that is queued and not sent
    /// (`viewer_staged`): the text on its screen is that save's. The opening's record takes the save as its own latest
    /// queued one, so a save of the opening goes after it ([`ChainAfter::Only`]) instead of being refused behind an
    /// earlier opening's change, and the version it lands as is the opening's own ([`EditFacts::own`]). `false`: the
    /// record is not this opening's (a later opening replaced it, or the session moved on): nothing is taken.
    pub(in crate::app) fn continue_unsent_save(
        &self,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
        save: &crate::state_db::StagedSaveSource,
    ) -> bool {
        let token = crate::write_token::WriteToken {
            base: save.token_base,
            write_id: save.write_id.clone(),
        }
        .render();
        remember_queued(
            &self.acct.viewer_saves,
            file_id,
            QueuedSave {
                session,
                epoch: opening,
                base: save.base,
                op_id: save.op_id.clone(),
                token: Some(token),
                // Nothing of the file is older than its create, whoever made it: no text of the file can have missed it.
                elsewhere: !is_the_create(save)
                    && !save.metadata.as_ref().is_some_and(|metadata| metadata["made_in_app"] == true),
            },
        )
    }

    /// The write a save of the opening `opening` goes after when the opening has no queued save of its own, for a file the
    /// server does not have: its own create while nothing else is queued for its content, or a save the window made before
    /// a lock. In a folder somebody else shared those writes stay in the queue; in the account's own they wait for the
    /// create, and one that is held back counts too (the save takes its role, `state_db/ops.rs`). The opening carries it
    /// on. `None`: any other file, or the newest write is somebody else's. `at`: the id of the file's row.
    fn write_not_made_yet(
        &self,
        state: &super::owned_state::OwnedState<'_>,
        session: SessionGeneration,
        file_id: &str,
        at: &str,
        opening: u64,
    ) -> Option<String> {
        let own = self.acct.viewer_saves.ops_of(file_id, opening);
        let read = state.with(|db| {
            let in_share = db.is_new_in_share(at)?;
            let waits = if in_share {
                db.staged_save_source(at)?.filter(|save| !save.parked)
            } else if db.get_file_contract_state(at)?.is_some_and(|contract| contract.current_version <= 0) {
                waits_for_its_create(db, at)?
            } else {
                None
            };
            let Some(save) = waits else {
                return Ok(None);
            };
            let writes = content_writes(db, at)?;
            let alone = matches!(writes.as_slice(), [(only, _)] if *only == save.op_id);
            let follows =
                own.contains(&save.op_id) || (alone && (in_share || (own.is_empty() && is_the_create(&save))));
            Ok::<_, rusqlite::Error>(follows.then_some(save))
        });
        let save = read.ok()?.ok()??;
        self.continue_unsent_save(session, file_id, opening, &save).then_some(save.write_id)
    }

    /// The opening `opening` of `file_id` goes on from `earlier` with the person's edit still in the window (the same
    /// open document after a lock of the screen): the saves `earlier` queued are its own to replace, and the versions they
    /// became are its own ([`settle_carried`], at the next read). Memory only. Never for a fresh open, Try again or Show
    /// theirs, whose window holds nothing of those saves.
    pub fn viewer_opening_continues(&self, file_id: &str, earlier: u64, opening: u64) {
        let store = &self.acct.viewer_saves;
        // First, so that a save noted under `earlier` from here on finds its way to this opening by itself.
        store.goes_on(earlier, opening);
        let before = store.saves_of(file_id, earlier);
        store.carry_ops(file_id, earlier, opening);
        let Ok(mut all) = store.0.lock() else {
            return;
        };
        let Some(saves) = all.get_mut(file_id).filter(|saves| saves.epoch == opening) else {
            return;
        };
        let session = saves.session;
        let earlier_ones: Vec<QueuedSave> = before
            .into_iter()
            .filter(|own| !saves.queued.iter().chain(&saves.carried).any(|known| known.op_id == own.op_id))
            .map(|own| QueuedSave {
                session,
                epoch: opening,
                base: own.base,
                op_id: own.op_id,
                token: own.token,
                elsewhere: own.elsewhere,
            })
            .collect();
        // In front: one that is carried already was noted while this opening was made, so after them.
        drop(saves.carried.splice(0..0, earlier_ones));
    }

    /// The queue ids of the saves made in this app's own editors since it started: they are queued as a save from Finder
    /// is, and this tells them apart.
    pub fn viewer_own_saves(&self) -> std::collections::HashSet<String> {
        self.acct.viewer_saves.all_ops()
    }

    /// The person drops the edit of the opening `opening`: the saves they were asked about (`refused`, the ids
    /// [`SaveEnd::Conflict`] and [`Self::viewer_waiting_save`] gave) leave the queue, with their staged copies, as far
    /// as the file moved on past them. Only those: any other save the opening queued stays where it is, and nothing
    /// else of the queue is touched (`state_db/superseded.rs`). A worker's: it may wait for the engine's writes.
    /// `Err`: nothing was dropped.
    pub fn viewer_discard_saves(
        &self,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
        refused: &[String],
    ) -> Result<(), EditRefused> {
        if refused.is_empty() {
            return Ok(());
        }
        // It writes, and waits for the engine's own writes as a save does.
        let state = self.local_state_for_save().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        let mut ops = self.acct.viewer_saves.ops_of(file_id, opening);
        ops.retain(|op| refused.contains(op));
        state
            .with(|db| {
                let at = row_id_of(db, file_id)?;
                let dropped = crate::state_db::Superseded { file_id: &at, op_ids: &ops };
                for path in db.retire_dropped_saves(&dropped)? {
                    crate::staged_payload::remove_or_log(db, std::path::Path::new(&path));
                }
                Ok::<_, rusqlite::Error>(())
            })
            .map_err(|_| EditRefused::NotSignedIn)?
            .map_err(|_| EditRefused::Unavailable)
    }

    /// The latest save the opening `opening` queued (or carries on), while it is still in the queue: the one a newer
    /// version of the file is a question about. `None`: it landed, or there is none.
    pub fn viewer_waiting_save(&self, session: SessionGeneration, file_id: &str, opening: u64) -> Option<String> {
        let state = self.local_state().ok().filter(|state| state.session() == session)?;
        let latest = self.acct.viewer_saves.ops_of(file_id, opening).pop()?;
        let queued = state.with(|db| db.get_operation(&latest)).ok()?.ok()?;
        queued.map(|_| latest)
    }

    /// Keep theirs: the window of the opening `opening` shows the other version now and holds nothing of the saves the
    /// opening queued before. One that still waits is no longer its own to replace: it stays for Sync history, and a
    /// later save of the opening is made on the version now shown.
    pub fn viewer_opening_starts_over(&self, session: SessionGeneration, file_id: &str, opening: u64) {
        let saves = &self.acct.viewer_saves;
        saves.stands_alone(opening);
        saves.forget_ops(file_id, opening);
        with_saves(saves, file_id, session, opening, |saves| {
            saves.queued.clear();
            saves.carried.clear();
            saves.latest = None;
        });
    }

    /// The editor of the opening `opening` goes on with a kept draft in the place of what it read. `after`: the write the
    /// draft was typed after, when it names one. A save another program made, that the opening took over from the queue and
    /// the draft was not typed after, is not the opening's to go after: `true`, and the opening holds none of its earlier
    /// saves any more, so its next save waits for that one to be sent and is then a question. Memory only.
    pub fn viewer_opening_restores(
        &self,
        session: SessionGeneration,
        file_id: &str,
        opening: u64,
        after: Option<&str>,
    ) -> bool {
        let store = &self.acct.viewer_saves;
        store.stands_alone(opening);
        let saves = store.saves_of(file_id, opening);
        let write_of = |save: &OwnSave| {
            let token = save.token.as_deref().and_then(crate::write_token::parse_token)?;
            Some(token.write_id)
        };
        let seen = after.and_then(|after| saves.iter().position(|save| write_of(save).as_deref() == Some(after)));
        let unseen = saves
            .iter()
            .enumerate()
            .any(|(at, save)| save.elsewhere && seen.is_none_or(|seen| at > seen));
        if !unseen {
            return false;
        }
        store.forget_ops(file_id, opening);
        with_saves(store, file_id, session, opening, |saves| {
            saves.queued.clear();
            saves.carried.clear();
            // Also what became of them: that version is the other program's, and a save over it asks.
            saves.became.clear();
            saves.latest = None;
        });
        true
    }

    /// The write of the opening's latest save while its upload has not landed, as far as this opening knows: what is typed
    /// now is typed after it. Memory only.
    pub fn viewer_unlanded_save(&self, session: SessionGeneration, file_id: &str, opening: u64) -> Option<String> {
        record_of(&self.acct.viewer_saves, file_id, session, opening, |saves| {
            let waits = match &saves.latest {
                Some(latest) if latest.landed.is_some() => None,
                Some(latest) => saves.queued.iter().find(|queued| queued.op_id == latest.op_id),
                // After a lock, until the local state was asked.
                None => saves.carried.last(),
            }?;
            crate::write_token::parse_token(waits.token.as_deref()?).map(|token| token.write_id)
        })
        .flatten()
    }

    /// The upload of a save that waits in the queue goes on now: sync runs and the link monitor has no failure since
    /// its last good answer. The same question a save asks to say "uploading" (`SaveEnd::Uploading`) and not "stored
    /// here, sent later" (`SaveEnd::Queued`), asked without waiting: while the runner's slot is busy (the engine is
    /// starting or stopping) nothing is uploading yet, and an open of the file is never held for it.
    pub(in crate::app) fn unsent_save_is_uploading(&self) -> bool {
        self.acct.engine.try_lock().is_ok_and(|slot| {
            slot.as_ref()
                .is_some_and(|runner| runner.is_running() && runner.send_phase().link_failure().is_none())
        })
    }

    /// See the module's doc. `base` is the version the text was edited from; `opening`, the epoch of the viewer's
    /// opening that saves ([`Self::viewer_opening`]).
    pub fn save_text_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        text: &str,
        base: i64,
        opening: u64,
    ) -> Result<SaveEnd, EditRefused> {
        self.save_bytes_for(session, file_id, text.as_bytes(), base, opening)
    }

    /// [`Self::save_text_for`] for any bytes (the Office save shares it: `office_edit_api`). One body for both, so
    /// the opening epoch, the Conflict answer, the chain rule and the land wait can never differ between them.
    pub(in crate::app) fn save_bytes_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        bytes: &[u8],
        base: i64,
        opening: u64,
    ) -> Result<SaveEnd, EditRefused> {
        self.save_bytes_sealed_for(session, file_id, bytes, base, opening, None)
    }

    /// [`Self::save_bytes_for`]; `seal_kind` `Some(kind)` stages the bytes sealed (an Office save: `office_edit_api`).
    pub(in crate::app) fn save_bytes_sealed_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        bytes: &[u8],
        base: i64,
        opening: u64,
        seal_kind: Option<u8>,
    ) -> Result<SaveEnd, EditRefused> {
        self.save_bytes_inner(session, file_id, bytes, base, opening, seal_kind, false)
    }

    /// mac-254: [`Self::save_bytes_for`] that answers once the change is durable on this PC (staged, queued), at once:
    /// the upload and its landing go on in the background ([`SaveEnd::Uploading`]). The Office save uses it.
    pub(in crate::app) fn save_bytes_local_first_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        bytes: &[u8],
        base: i64,
        opening: u64,
    ) -> Result<SaveEnd, EditRefused> {
        self.save_bytes_inner(session, file_id, bytes, base, opening, None, true)
    }

    #[allow(clippy::too_many_arguments)]
    fn save_bytes_inner(
        &self,
        session: SessionGeneration,
        file_id: &str,
        bytes: &[u8],
        base: i64,
        opening: u64,
        seal_kind: Option<u8>,
        local_first: bool,
    ) -> Result<SaveEnd, EditRefused> {
        let began = Instant::now();
        let (token, key) = self.edit_credentials(session)?;
        let asking = (token.clone(), key.clone());
        // Win-04: the save waits for the engine's own writes (`local_state_for_save`); it gave up after 5 s.
        let state = self.local_state_for_save().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        // `at`: the id of the row, which is another than the window's when the file's create landed under a new one.
        // `making`: the newest write of a file whose create still waits here.
        let (at, contract, row, making) = state
            .with(|db| {
                let at = row_id_of(db, file_id)?;
                let Some((contract, row)) = changeable(db, &at)? else {
                    return Ok(None);
                };
                if contract.current_version > 0 || db.is_new_in_share(&at)? {
                    return Ok(Some((at, contract, row, None)));
                }
                if let Some(save) = waits_for_its_create(db, &at)? {
                    return Ok(Some((at, contract, row, Some(save))));
                }
                // Its create may have landed since the version was read.
                let at = row_id_of(db, file_id)?;
                Ok::<_, rusqlite::Error>(changeable(db, &at)?.map(|(contract, row)| (at, contract, row, None)))
            })
            .map_err(|_| EditRefused::NotSignedIn)?
            .map_err(|_| EditRefused::Unavailable)?
            .ok_or(EditRefused::Gone)?;
        if !contract.can_write() {
            return Err(EditRefused::ReadOnly);
        }
        // No version yet: whatever the window calls the one it shows, the save is made from none.
        let base = if making.is_some() { 0 } else { base };
        // The viewer's own earlier save, once landed, moved the version to the one it became: that is not another
        // device. A version past it is.
        let saves = &self.acct.viewer_saves;
        // A refused look is no answer here: the reads below ask the same handle and answer for it.
        let _ = state.with_shared(|db| settle_carried(saves, &db, file_id, session, opening));
        let base = base_after_own_landed_save(
            saves,
            file_id,
            session,
            opening,
            base,
            contract.current_version,
            |queued| {
                state
                    .with_shared(|db| landed_version(&db, file_id, queued))
                    .ok()
                    .flatten()
            },
        );
        // Already past the version this edit began from: the person decides (never overwritten here).
        if contract.current_version != base {
            return Ok(SaveEnd::Conflict {
                theirs: contract.current_version,
                refused: None,
            });
        }
        let path = row.path.trim_matches('/').to_string();
        let leaf = path.rsplit('/').next().unwrap_or(&path).to_string();
        let mut target = FinderWriteTarget {
            file_id: Some(at.clone()),
            parent_id: contract.parent_id.clone(),
            filename: leaf,
            rel_path: Some(path),
            kind: FinderWriteItemKind::File,
            contents_path: Some("viewer-edit".to_string()),
            content_type: contract.content_type.clone(),
            base_version_identifier: Some(base.to_string()),
        };
        // A sealed save never puts the plaintext in a file of its own: the one staged copy is the sealed blob.
        let held = match seal_kind {
            Some(_) => None,
            None => Some(anonymous_file(bytes).ok_or(EditRefused::Failed)?),
        };
        // queued after this opening's own latest unsent save alone. Another unsent write of
        // the file (an earlier opening's save, a File Provider save) is not what the text on screen is based on:
        // after it, both would land one after the other and nobody would be asked. The accept checks it inside its
        // own transaction, so a write queued after this look cannot slip in.
        let own_write = record_of(saves, file_id, session, opening, |saves| {
            saves
                .queued
                .last()
                .and_then(|queued| queued.token.as_deref())
                .and_then(crate::write_token::parse_token)
                .map(|token| token.write_id)
        })
        .flatten()
        .or_else(|| self.write_not_made_yet(&state, session, file_id, &at, opening));
        // Named by its write, not by a version: the save goes after the create while that waits, and over the version it
        // became when it lands before the accept.
        if let Some(save) = &making {
            if own_write.as_deref() != Some(save.write_id.as_str()) {
                // Another program's write waits, or this one landed since it was read: nothing is stored without a base.
                let held = state.with_shared(|db| viewer_edit_held::earlier_change_is_held(&db, &at)).unwrap_or(false);
                return Err(if held { EditRefused::EarlierChangeHeld } else { EditRefused::EarlierChangeNotSent });
            }
            let token = crate::write_token::WriteToken {
                base: save.token_base,
                write_id: save.write_id.clone(),
            };
            target.base_version_identifier = Some(token.render());
        }
        let chain = own_write.map_or(ChainAfter::Nothing, ChainAfter::Only);
        // A save this opening made that the server refused is replaced by this one, in the accept's transaction.
        let replaces = saves.ops_of(file_id, opening);
        let mut stored: Option<QueuedSave> = None;
        let answered = state.with_shared(|db| {
            let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token, *key));
            let written = EngineBridge::new(self.identity, db.clone(), api)
                .with_chain_after(chain)
                .with_superseded(&at, replaces)
                .queue_modify_for_save(target, held.as_ref(), bytes, seal_kind);
            // Refused behind an earlier write: ONE read, after the refused accept, picks which refusal it is (held
            // back, or not sent yet). For the words alone: nothing was stored either way, so a change between the
            // accept and this read can change only the words.
            let write = written.map_err(|error| {
                if error.downcast_ref::<BehindAnotherWrite>().is_none() {
                    EditRefused::Failed
                } else if viewer_edit_held::earlier_change_is_held(&db, &at) {
                    EditRefused::EarlierChangeHeld
                } else {
                    EditRefused::EarlierChangeNotSent
                }
            })?;
            let FinderWriteOutcome::Queued { op_id, .. } = write.outcome else {
                return Err(EditRefused::Failed);
            };
            let save = QueuedSave {
                session,
                epoch: opening,
                base,
                op_id,
                token: write.token,
                elsewhere: false,
            };
            // Remembered before the wait: a landing at any moment from here on is told apart as
            // this viewer's own by its read of the version (`EditFacts::own`), also one between the last look below and
            // the Queued answer. Noted in the step that stores it, so a lock that comes right after finds it.
            remember_queued(saves, file_id, save.clone());
            stored = Some(save);
            #[cfg(test)]
            if let Some(act) = AFTER_ACCEPT.with(|act| act.borrow_mut().take()) {
                act();
            }
            Ok(())
        });
        // The bytes are stored and the row says so, also when the session moved on since: Finder hears of it now.
        #[cfg(any(target_os = "macos", test, feature = "test-support"))]
        if stored.is_some() {
            crate::runner::finder_now::a_save_is_stored(self.runtime.handle(), &at);
        }
        let queued = match (answered, stored) {
            (Ok(Err(refused)), _) => return Err(refused),
            (Ok(Ok(())), Some(queued)) => queued,
            // The session moved on after the write was in the queue: it is stored here, and goes when it can.
            (Err(_), Some(_)) => {
                self.nudge_runner();
                return Ok(SaveEnd::Queued { base });
            }
            (_, None) => return Err(EditRefused::NotSignedIn),
        };
        // Drive-complete win-04 (Windows): the copy in the sync folder takes this save now, from its staged copy on
        // this PC: not after the upload, and not only when the server can be reached. Off this thread (it hashes the
        // copy and may fetch it). A sealed save has no plain staged copy to serve; its place follows the landing.
        #[cfg(target_os = "windows")]
        if seal_kind.is_none() {
            self.place_follows(&state, &at, &queued, bytes);
        }
        let queued_ms = began.elapsed().as_millis() as u64;
        tracing::info!(queued_after_ms = queued_ms, "viewer save queued");
        // A new item in a folder somebody else shared is not sent yet (`state_db/new_in_share.rs`): the save is stored
        // here with it, and there is no upload to wait for or to speak of.
        match state.with(|db| db.is_new_in_share(&at)) {
            Ok(Ok(true)) => return Ok(SaveEnd::OnlyHere { base }),
            Ok(_) => {}
            Err(_) => {
                self.nudge_runner();
                return Ok(SaveEnd::Queued { base });
            }
        }
        // The file itself is not made yet: the save waits behind its create, and nobody waits for either. Both are sent
        // from here when they can be.
        if making.is_some() {
            if self.is_syncing() && self.link_failure().is_none() {
                self.send_in_background(&asking, &at);
                if local_first {
                    self.watch_landing(&state, file_id, queued, asking, bytes, began, queued_ms);
                }
            }
            self.nudge_runner();
            return Ok(SaveEnd::Queued { base });
        }
        // mac-247: sent from here, at once. The runner's nudge waits for its loop (a tick of minutes, a second between
        // steps: a 6 KB save took 1 s on a quiet engine and 10 s on a busy one). The runner's own step skips the op
        // while this one sends it, and picks it up again if this send fails.
        if local_first && self.is_syncing() && self.link_failure().is_none() {
            // The answer is given here: the upload runs on the runtime, and its landing is watched there.
            self.send_in_background(&asking, &at);
            self.nudge_runner();
            if let Ok(mut last) = LAST_SAVE_MS.lock() {
                *last = (queued_ms, 0);
            }
            self.watch_landing(&state, file_id, queued, asking, bytes, began, queued_ms);
            return Ok(SaveEnd::Uploading { base });
        }
        if !local_first {
            self.send_now(&asking, &at);
        }
        self.nudge_runner();
        // Wait, bounded, for the upload to land: the op leaves the queue, and the version it became is the one the
        // landing recorded for this save's write (never a version read off the row, which may be another device's).
        // A save the server refused as stale (409) is a Conflict, never "saved" (w26, v5 bug 8); one that will not be
        // sent by itself, or left the queue without landing, is not saved.
        let deadline = Instant::now() + LAND_WAIT;
        let began_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let (mut gone_since, mut parked_stale, mut asked) = (None::<Instant>, false, None::<Instant>);
        let mut head = None::<(i64, i64)>;
        // A save that is not saved leaves no claim on the file: the next save of this opening is judged by what is
        // really queued (an unsent write of the file refuses it), never queued behind a refused one.
        let forget = || {
            with_saves(saves, file_id, session, opening, |saves| {
                forget_save(saves, &queued.op_id)
            });
        };
        while self.is_syncing() && Instant::now() < deadline {
            use viewer_edit_landing::{look_with_head, Fate};
            match state.with(|db| look_with_head(db, &at, &queued, base, head)) {
                // The server refused it before: it is not sent by itself.
                Err(_) | Ok(Err(_)) if parked_stale => {
                    forget();
                    return Err(EditRefused::Failed);
                }
                // Stored: only what became of it cannot be asked any more.
                Err(_) | Ok(Err(_)) => return Ok(SaveEnd::Queued { base }),
                Ok(Ok(Fate::Landed(version))) => {
                    // Noted, never forgotten: a read between here and the answer finds it the view's own.
                    note_landed(saves, file_id, &queued, version);
                    // Best effort: the save landed, whatever becomes of the earlier ones' rows.
                    let _ = state.with(|db| retire_overtaken(db, saves, file_id, &queued));
                    keep_saved_copy(session, &at, version, bytes);
                    let landed_ms = began.elapsed().as_millis() as u64;
                    tracing::info!(landed_after_ms = landed_ms, "viewer save landed");
                    if let Ok(mut last) = LAST_SAVE_MS.lock() {
                        *last = (queued_ms, landed_ms.saturating_sub(queued_ms));
                    }
                    return Ok(SaveEnd::Saved { version });
                }
                Ok(Ok(Fate::Conflict { theirs })) => {
                    // The refused save stays parked with its copy until the answer (or Sync history) settles it.
                    forget();
                    return Ok(SaveEnd::Conflict {
                        theirs,
                        refused: Some(queued.op_id.clone()),
                    });
                }
                Ok(Ok(Fate::Failed)) => {
                    forget();
                    return Err(EditRefused::Failed);
                }
                Ok(Ok(Fate::Gone)) => {
                    // A landing and the op's end are one transaction; a short grace for any other order of reads.
                    if gone_since.get_or_insert_with(Instant::now).elapsed() > GONE_GRACE {
                        forget();
                        return Err(EditRefused::Failed);
                    }
                    std::thread::sleep(LAND_POLL);
                }
                Ok(Ok(Fate::ParkedStale)) => {
                    parked_stale = true;
                    // The server refused the upload as stale (409): final. This PC's pull learns the newer version at
                    // its next tick (30 s); the server is asked now (once a second), and its head makes the next
                    // look a conflict, so the person is asked at once.
                    if asked.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                        asked = Some(Instant::now());
                        head = self
                            .server_head(&asking.0, &asking.1, &at)
                            .filter(|(v, _)| *v > base);
                        if head.is_some() {
                            continue;
                        }
                    }
                    std::thread::sleep(LAND_POLL);
                }
                Ok(Ok(Fate::Waiting)) => {
                    (gone_since, parked_stale) = (None, false);
                    // w29: offline (or the server not answering) the upload cannot start: the save is stored here and
                    // says so now, not after the whole land wait (the Windows test machine run 11: 20 s of "saving").
                    if viewer_edit_landing::link_down_since(self.link_failure(), began_unix, began.elapsed()) {
                        return Ok(SaveEnd::Queued { base });
                    }
                    std::thread::sleep(LAND_POLL);
                }
            }
        }
        // Refused as stale and neither this PC nor the server named the newer version in time: not saved (the change
        // stays in Sync history).
        if parked_stale {
            forget();
            return Err(EditRefused::Failed);
        }
        Ok(SaveEnd::Queued { base })
    }

    /// mac-254: the landing of a save answered [`SaveEnd::Uploading`], watched on the runtime (bounded; a worker's, it
    /// returns at once). The landing keeps the saved bytes as the file's local copy and prints the timing; after a
    /// refusal as stale the server's head is taken in, so the open viewer is asked, and the save stays parked with its
    /// staged copy until an answer replaces it (This PC's Sync history offers the choices meanwhile); a save
    /// that cannot land leaves no claim on the file. If the engine stops first, the op stays queued and the upload
    /// resumes at the next start. The watch is not needed for that, nor for a refusal it does not see: the queue step
    /// asks for the version that refused the save (`EngineBridge::learn_refusing_version`), so the choices are there.
    #[allow(clippy::too_many_arguments)]
    fn watch_landing(
        &self,
        state: &super::owned_state::OwnedState<'_>,
        file_id: &str,
        queued: QueuedSave,
        credentials: (String, Zeroizing<[u8; 32]>),
        bytes: &[u8],
        began: Instant,
        queued_ms: u64,
    ) {
        let Ok(db) = state.with_shared(|db| db) else {
            return;
        };
        let acct = self.acct.clone();
        let api = ApiClient::new(self.config.api_base.clone(), credentials.0, *credentials.1);
        let (file_id, base, session) = (file_id.to_string(), queued.base, queued.session);
        let bytes = Zeroizing::new(bytes.to_vec());
        let watcher = self.runtime.spawn(async move {
            use viewer_edit_landing::{look_with_head, Fate};
            let deadline = Instant::now() + WATCH_LANDING;
            let (mut head, mut asked, mut gone_since) = (None::<(i64, i64)>, None::<Instant>, None::<Instant>);
            let forget = || {
                with_saves(&acct.viewer_saves, &file_id, session, queued.epoch, |saves| {
                    forget_save(saves, &queued.op_id)
                });
            };
            while Instant::now() < deadline {
                // Asked each time: its create can land under another id while the save waits behind it.
                let Ok(at) = row_id_of(&db, &file_id) else { return };
                match look_with_head(&db, &at, &queued, base, head) {
                    Err(_) => return,
                    Ok(Fate::Landed(version)) => {
                        retire_overtaken(&db, &acct.viewer_saves, &file_id, &queued);
                        // Refused: the session moved (lock, sign-out); nothing of it is kept.
                        if !note_landed(&acct.viewer_saves, &file_id, &queued, version) {
                            return;
                        }
                        // The landing may have given the file its id since the look began.
                        let at = row_id_of(&db, &file_id).unwrap_or(at);
                        keep_saved_copy(session, &at, version, &bytes);
                        let upload_ms = (began.elapsed().as_millis() as u64).saturating_sub(queued_ms);
                        if let Ok(mut last) = LAST_SAVE_MS.lock() {
                            *last = (queued_ms, upload_ms);
                        }
                        eprintln!("office save: landed upload_ms={upload_ms} version={version}");
                        tracing::info!(upload_ms, version, "office save: landed");
                        return;
                    }
                    Ok(Fate::Conflict { .. } | Fate::Failed) => {
                        forget();
                        return;
                    }
                    Ok(Fate::Gone) => {
                        if gone_since.get_or_insert_with(Instant::now).elapsed() > GONE_GRACE {
                            forget();
                            return;
                        }
                    }
                    Ok(Fate::ParkedStale) => {
                        if asked.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
                            asked = Some(Instant::now());
                            head = api
                                .get_file(&at)
                                .await
                                .ok()
                                .as_ref()
                                .and_then(head_of)
                                .filter(|(v, _)| *v > base);
                            if head.is_some() {
                                continue;
                            }
                        }
                    }
                    Ok(Fate::Waiting) => gone_since = None,
                }
                tokio::time::sleep(WATCH_POLL).await;
            }
        });
        self.acct.viewer_saves.track_watcher(watcher.abort_handle());
    }

    /// The head the server holds for `file_id` now, its version and size (one request; a worker's). `None`: it could
    /// not be read.
    fn server_head(&self, token: &str, key: &Zeroizing<[u8; 32]>, file_id: &str) -> Option<(i64, i64)> {
        let api = ApiClient::new(self.config.api_base.clone(), token.to_string(), **key);
        let meta = self.runtime.block_on(api.get_file(file_id)).ok()?;
        head_of(&meta)
    }

    /// The link monitor's latest failure (the runner's), `None`: none since its last good answer, or no runner.
    fn link_failure(&self) -> Option<(crate::link_health::LinkFailure, i64)> {
        self.runtime.block_on(async {
            self.acct
                .engine
                .lock()
                .await
                .as_ref()
                .and_then(|runner| runner.send_phase().link_failure())
        })
    }

    /// The due changes of `file_id`, sent on this thread now; every other change is the runner's step's. A failure is
    /// the runner's to retry.
    fn send_now(&self, credentials: &(String, Zeroizing<[u8; 32]>), file_id: &str) {
        let Some((bridge, root)) = self.send_job(credentials) else {
            return;
        };
        let now = unix_now();
        match self.runtime.block_on(bridge.process_due_file(&root, now, file_id)) {
            Ok(sent) => direct_send_is_owed(&sent),
            Err(error) => tracing::warn!(%error, "viewer save: the direct send failed; the runner retries"),
        }
    }

    /// [`Self::send_now`] on the runtime, not waited for (mac-254). A failure is the runner's to retry.
    fn send_in_background(&self, credentials: &(String, Zeroizing<[u8; 32]>), file_id: &str) {
        let Some((bridge, root)) = self.send_job(credentials) else {
            return;
        };
        let file_id = file_id.to_string();
        self.runtime.spawn(async move {
            match bridge.process_due_file(&root, unix_now(), &file_id).await {
                Ok(sent) => direct_send_is_owed(&sent),
                Err(error) => tracing::warn!(%error, "viewer save: the direct send failed; the runner retries"),
            }
        });
    }

    /// Drive-complete win-04 (Windows): the copy of `file_id` in the sync folder takes the save `queued` (its bytes
    /// are `bytes`, staged plain), on the runtime's blocking workers (`windows_cf::own_save::follow`). Only under a
    /// connected sync root (the engine is running): its provider answers the fetch that brings the bytes to the path.
    #[cfg(target_os = "windows")]
    fn place_follows(
        &self,
        state: &super::owned_state::OwnedState<'_>,
        file_id: &str,
        queued: &QueuedSave,
        bytes: &[u8],
    ) {
        let Some(write) = queued.token.as_deref().and_then(crate::write_token::parse_token) else {
            return;
        };
        let (Some(root), Ok(db)) = (crate::windows_cf::sync_root(), state.with_shared(|db| db)) else {
            return;
        };
        let hash = crate::engine_bridge::sha256_hex(bytes);
        let size_bytes = i64::try_from(bytes.len()).unwrap_or(i64::MAX);
        let (file_id, op_id) = (file_id.to_string(), queued.op_id.clone());
        self.runtime.spawn_blocking(move || {
            crate::windows_cf::own_save::follow(&db, &root, &file_id, &op_id, &write.write_id, &hash, size_bytes)
        });
    }

    /// What a direct send needs: the bridge and the sync root. `None`: sync is off, or there is no root.
    fn send_job(&self, credentials: &(String, Zeroizing<[u8; 32]>)) -> Option<(EngineBridge, std::path::PathBuf)> {
        // Sync off (paused, or no engine running): the save stays stored here, as it always did.
        if !self.is_syncing() {
            return None;
        }
        let Ok(configured) = self.configured_sync_root() else {
            return None;
        };
        let root = match configured {
            Some(root) => root,
            #[cfg(not(any(test, feature = "test-support")))]
            None => crate::config::default_sync_root_suggestion(self.identity),
            #[cfg(any(test, feature = "test-support"))]
            None => return None,
        };
        // The runner's own stop flag: a sign-out or a lock ends this send with the runner's, and its key with it.
        let stopping = self
            .runtime
            .block_on(async { self.acct.engine.lock().await.as_ref().map(|runner| runner.stop_flag()) })?;
        let state = self.local_state_for_changes().ok()?;
        let bridge = state
            .with_shared(|db| {
                let api = Arc::new(ApiClient::new(
                    self.config.api_base.clone(),
                    credentials.0.clone(),
                    *credentials.1,
                ));
                // The runner's own pass requests: while a release waits for its pass, this sends nothing either.
                EngineBridge::new_with_stop_flag(self.identity, db.clone(), api, stopping).with_resume(
                    crate::runner::ResumeTicket {
                        asked: self.acct.auth_resume_asked.clone(),
                        done: self.acct.auth_resume_done.clone(),
                        pass_wanted: self.acct.reconcile_pass_wanted.clone(),
                        pass_served: self.acct.reconcile_pass_served.clone(),
                        session: Some(self.acct.sign_in()),
                    },
                )
            })
            .ok()?;
        Some((bridge, root))
    }

    pub(in crate::app) fn nudge_runner(&self) {
        self.runtime.block_on(async {
            if let Some(runner) = self.acct.engine.lock().await.as_ref() {
                runner.send_phase().nudge();
            }
        });
    }

    /// See the module's doc: Keep both. `device` and `hhmm` name the copy as every conflict copy is named. `opening`:
    /// the viewer's opening that answers; its save of `file_id` that the server refused is replaced by the copy.
    pub fn save_text_copy_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        text: &str,
        device: &str,
        hhmm: &str,
        opening: u64,
    ) -> Result<NewCopy, EditRefused> {
        self.save_bytes_copy_for(session, file_id, text.as_bytes(), device, hhmm, opening)
    }

    /// [`Self::save_text_copy_for`] for any bytes (shared with the Office save's Keep both).
    pub(in crate::app) fn save_bytes_copy_for(
        &self,
        session: SessionGeneration,
        file_id: &str,
        bytes: &[u8],
        device: &str,
        hhmm: &str,
        opening: u64,
    ) -> Result<NewCopy, EditRefused> {
        let (token, key) = self.edit_credentials(session)?;
        let state = self.local_state_for_changes().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        let read = state
            .with(|db| {
                let at = row_id_of(db, file_id)?;
                let Some((contract, row)) = changeable(db, &at)? else {
                    return Ok(None);
                };
                let leaf = leaf_of(&row.path);
                // Never into a folder the account can not add to: its own top level then.
                Ok::<_, anyhow::Error>(Some(match place_of_a_copy(db, &row, &contract, !contract.can_write())? {
                    CopyPlace::Beside { parent_id, parent_path } => {
                        let taken = db.child_names_lowercase(parent_id.as_deref())?;
                        let name = keep_both_name(leaf, device, hhmm, &taken);
                        let path = parent_path.map_or_else(|| name.clone(), |folder| format!("{folder}/{name}"));
                        (at, new_file(parent_id, name, path, contract.content_type), false)
                    }
                    CopyPlace::Top => {
                        let name = home_name(leaf, device, hhmm, &db.names_at_the_top()?);
                        (at, new_file(None, name.clone(), name, contract.content_type), true)
                    }
                }))
            })
            .map_err(|_| EditRefused::NotSignedIn)?
            .map_err(|_| EditRefused::Unavailable)?;
        let (at, target, elsewhere) = read.ok_or(EditRefused::Gone)?;
        let replaces = Some((at.as_str(), self.acct.viewer_saves.ops_of(file_id, opening)));
        self.queue_new_file(&state, (token, key), target, bytes, replaces, elsewhere)
    }

    /// `target`, a new file, with `bytes`. `replaces`: the file it is made from, and the saves of the opening that asks
    /// which the server refused: they go in the same transaction.
    fn queue_new_file(
        &self,
        state: &super::owned_state::OwnedState<'_>,
        (token, key): (String, Zeroizing<[u8; 32]>),
        target: FinderWriteTarget,
        bytes: &[u8],
        replaces: Option<(&str, Vec<String>)>,
        elsewhere: bool,
    ) -> Result<NewCopy, EditRefused> {
        let name = target.filename.clone();
        let held = anonymous_file(bytes).ok_or(EditRefused::Failed)?;
        // Kept outside the step: a session that moves on right after the file was queued does not take its answer.
        let mut queued = None;
        let _ = state.with_shared(|db| {
            let api = Arc::new(ApiClient::new(self.config.api_base.clone(), token, *key));
            let mut bridge = EngineBridge::new(self.identity, db, api);
            if let Some((file_id, op_ids)) = replaces {
                bridge = bridge.with_superseded(file_id, op_ids);
            }
            queued = Some(
                bridge
                    .queue_file_provider_create_from(target, Some(&held))
                    .map(|write| write.outcome),
            );
        });
        let outcome = queued.ok_or(EditRefused::NotSignedIn)?.map_err(|_| EditRefused::Failed)?;
        match outcome {
            FinderWriteOutcome::Queued { file_id: Some(id), .. } => {
                #[cfg(any(target_os = "macos", test, feature = "test-support"))]
                crate::runner::finder_now::a_save_is_stored(self.runtime.handle(), &id);
                let only_here = matches!(state.with(|db| db.is_new_in_share(&id)), Ok(Ok(true)));
                if elsewhere {
                    // The window goes to this file once it is sent: not at the runner's next tick.
                    self.nudge_runner();
                }
                Ok(NewCopy { id, name, only_here, elsewhere })
            }
            _ => Err(EditRefused::Failed),
        }
    }

    /// What became of a file that has no row here any more. `None`: the file has a row, it could not be asked, or the
    /// session moved on. Local state only.
    pub fn not_here_any_more(&self, session: SessionGeneration, file_id: &str) -> Option<NotHere> {
        let state = self.local_state().ok().filter(|state| state.session() == session)?;
        let read = state.with(|db| {
            if db.get_file(file_id)?.is_some() {
                return Ok(None);
            }
            let became = match went_home(self.acct.sign_in(), file_id) {
                Some(id) => Some(id),
                None => db.resolve_alias(file_id)?,
            };
            let row = match became {
                Some(id) => db.get_file(&id)?,
                None => None,
            };
            let copy = row
                .filter(|row| row.status != FileStatus::Trashing)
                .map(|row| (row.file_id.clone(), leaf_of(&row.path).to_string()));
            Ok::<_, rusqlite::Error>(Some(NotHere { copy }))
        });
        read.ok()?.ok()?
    }

    /// `text` as a new file at the account's own top level, called `name` when that is free there, else by the name every
    /// copy takes: the save of a file that is not here any more, or that the account can not change any more. `from`:
    /// the file the words come from; when they went to an own file before since this sign-in, or the file itself was sent
    /// under another id, and that one is still here, the text is that file's next version instead. Something else is in it
    /// by now: a new file beside it.
    pub fn save_text_at_the_top_for(
        &self,
        session: SessionGeneration,
        from: &str,
        name: &str,
        text: &str,
        device: &str,
        hhmm: &str,
    ) -> Result<NewCopy, EditRefused> {
        let content_type = beebeeb_core::media::guess_mime_type(name).map(str::to_string);
        self.save_bytes_at_the_top_for(session, from, name, content_type, text.as_bytes(), device, hhmm, false)
    }

    /// [`Self::save_text_at_the_top_for`] for any bytes: `bytes` as a new file at the account's own top level, called
    /// `name` when that is free there, or the next version of the own file that took the words of `from` before.
    /// `local_first`: as for [`Self::save_bytes_local_first_for`] (the Office save).
    #[allow(clippy::too_many_arguments)]
    pub(in crate::app) fn save_bytes_at_the_top_for(
        &self,
        session: SessionGeneration,
        from: &str,
        name: &str,
        content_type: Option<String>,
        bytes: &[u8],
        device: &str,
        hhmm: &str,
        local_first: bool,
    ) -> Result<NewCopy, EditRefused> {
        let credentials = self.edit_credentials(session)?;
        // A save: it waits for the engine's own writes, as every save in the app does.
        let state = self.local_state_for_save().map_err(|_| EditRefused::Unavailable)?;
        if state.session() != session {
            return Err(EditRefused::NotSignedIn);
        }
        // The own file that took the words of `from` before, if it is still here and the account's own to change.
        let sign_in = self.acct.sign_in();
        let went = match went_home_by(sign_in, from) {
            Some(went) => Some(went),
            // Not that: the file itself, when its create landed under another id. Its newest words are the window's when
            // the last save of it here made them.
            None => state
                .with(|db| db.resolve_alias(from))
                .map_err(|_| EditRefused::NotSignedIn)?
                .map_err(|_| EditRefused::Unavailable)?
                .map(|id| (id, self.acct.viewer_saves.last_write_of(from))),
        };
        let went = match went {
            Some((id, write)) => state
                .with(|db| goes_on_in(db, &id, write.as_deref()))
                .map_err(|_| EditRefused::NotSignedIn)?
                .map_err(|_| EditRefused::Unavailable)?
                .map(|(name, goes_on)| (id, name, goes_on)),
            None => None,
        };
        if let Some((id, name, goes_on)) = went {
            // An opening of its own, that holds nothing but what went there: what a window made of that file is not in
            // these words.
            let opening = self.viewer_opening(session, &id);
            let saved = match goes_on {
                GoesOn::After { base, waiting } => {
                    if let Some(save) = &waiting {
                        self.continue_unsent_save(session, &id, opening, save);
                    }
                    self.save_bytes_inner(session, &id, bytes, base, opening, None, local_first)
                }
                GoesOn::Beside { held_back } => {
                    // Held back because that file moved on: the copy replaces it, its words are these ones' earlier ones.
                    if let Some(save) = &held_back {
                        self.continue_unsent_save(session, &id, opening, save);
                    }
                    Err(EditRefused::EarlierChangeNotSent)
                }
            };
            match saved {
                Ok(SaveEnd::Conflict { .. })
                | Err(EditRefused::EarlierChangeNotSent | EditRefused::EarlierChangeHeld) => {
                    match self.save_bytes_copy_for(session, &id, bytes, device, hhmm, opening) {
                        Ok(copy) => {
                            note_went(&state, sign_in, from, &copy.id);
                            return Ok(copy);
                        }
                        Err(EditRefused::Gone | EditRefused::ReadOnly) => {}
                        Err(refused) => return Err(refused),
                    }
                }
                Ok(end) => {
                    let write = self.acct.viewer_saves.saves_of(&id, opening).pop().and_then(|save| save.token);
                    let write = write.as_deref().and_then(crate::write_token::parse_token);
                    remember_went(sign_in, from, &id, write.map(|token| token.write_id));
                    let only_here = matches!(end, SaveEnd::OnlyHere { .. });
                    return Ok(NewCopy { id, name, only_here, elsewhere: false });
                }
                Err(EditRefused::Gone | EditRefused::ReadOnly) => {}
                Err(refused) => return Err(refused),
            }
        }
        let taken = state
            .with(|db| db.names_at_the_top())
            .map_err(|_| EditRefused::NotSignedIn)?
            .map_err(|_| EditRefused::Unavailable)?;
        let name = home_name(leaf_of(name), device, hhmm, &taken);
        let target = new_file(None, name.clone(), name, content_type);
        let copy = self.queue_new_file(&state, credentials, target, bytes, None, true)?;
        note_went(&state, sign_in, from, &copy.id);
        Ok(copy)
    }

    /// The token and the key of the session `session` is, copied while it still is.
    pub(in crate::app) fn edit_credentials(
        &self,
        session: SessionGeneration,
    ) -> Result<(String, Zeroizing<[u8; 32]>), EditRefused> {
        self.person_session(|current, generation| {
            (generation == session).then(|| (current.token.clone(), Zeroizing::new(current.master_key)))
        })
        .ok()
        .flatten()
        .ok_or(EditRefused::NotSignedIn)
    }
}

/// What a direct send changed (a landing, a refusal) is owed to the tick's signal, as after a queue step beside a tick:
/// Finder showed the save as on its way since the save itself.
fn direct_send_is_owed(sent: &crate::engine_bridge::TransferLoopOutcome) {
    #[cfg(target_os = "macos")]
    crate::runner::owe_working_set_signal(&sent.invalidated_item_ids);
    #[cfg(not(target_os = "macos"))]
    let _ = sent;
}

/// The words of `from` are in the new file `to` now, by the write that made it.
fn note_went(state: &super::owned_state::OwnedState<'_>, sign_in: SessionGeneration, from: &str, to: &str) {
    let made = state.with(|db| db.held_write(to).ok().flatten()).ok().flatten();
    remember_went(sign_in, from, to, made.map(|held| held.write_id));
}

/// The last part of a path.
fn leaf_of(path: &str) -> &str {
    path.trim_matches('/').rsplit('/').next().unwrap_or_default()
}

/// A new file called `name` in the folder `parent_id`, at `path`, with the bytes of a save in the app.
fn new_file(parent_id: Option<String>, name: String, path: String, content_type: Option<String>) -> FinderWriteTarget {
    FinderWriteTarget {
        file_id: None,
        parent_id,
        filename: name,
        rel_path: Some(path),
        kind: FinderWriteItemKind::File,
        contents_path: Some("viewer-edit".to_string()),
        content_type,
        base_version_identifier: None,
    }
}

/// `queued` landed: the earlier saves of its opening that are still parked as stale are held by the version it became,
/// and go. A failure leaves them listed, which loses nothing.
fn retire_overtaken(db: &crate::state_db::StateDb, store: &ViewerSavesStore, file_id: &str, queued: &QueuedSave) {
    let earlier = store.ops_before(file_id, queued.epoch, &queued.op_id);
    let retired = row_id_of(db, file_id).and_then(|at| {
        db.retire_overtaken_saves(&crate::state_db::Superseded {
            file_id: &at,
            op_ids: &earlier,
        })
    });
    match retired {
        Ok(released) => {
            for path in released {
                crate::staged_payload::remove_or_log(db, std::path::Path::new(&path));
            }
        }
        Err(error) => tracing::warn!(%error, "viewer save: an earlier save could not be retired; it stays listed"),
    }
}

/// `bytes` in a file with no name, read from the start.
/// The head version and size `GET /api/v1/files/{id}` names: `download_version.version_number` and `size_bytes`
/// (the response has no `current_version`; w27 found the old read of that key never matched, so the server was asked
/// every second and never answered). `None`: no version in it.
fn head_of(meta: &serde_json::Value) -> Option<(i64, i64)> {
    let version = meta["download_version"]["version_number"].as_i64()?;
    Some((version, meta["size_bytes"].as_i64().unwrap_or(0)))
}

pub(in crate::app) fn anonymous_file(bytes: &[u8]) -> Option<std::fs::File> {
    let mut file = tempfile::tempfile().ok()?;
    file.write_all(bytes).ok()?;
    file.flush().ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    Some(file)
}

#[cfg(test)]
mod queued_save_tests {
    use super::*;
    use crate::state_db::{
        AcceptOutcome, ClaimOutcome, FileEntry, FileStatus, FinderAccept, FinderAcceptKind, ItemKind, LandingInput,
        PendingOperation, StateDb, StateDbError,
    };

    /// A record of the opening `epoch` of `session`: a queued save from `base` under op `op`.
    fn save(session: SessionGeneration, epoch: u64, base: i64, op: &str) -> QueuedSave {
        QueuedSave {
            session,
            epoch,
            base,
            op_id: op.into(),
            token: Some(format!("token-{op}")),
            elsewhere: false,
        }
    }

    /// A session no real engine of this test binary reaches.
    fn session() -> SessionGeneration {
        SessionGeneration::for_test(1_000_003)
    }

    /// The viewer's own queued save, once its upload has landed, is the base of the next save: not a conflict.
    #[test]
    fn a_second_save_after_the_first_landed_continues_from_the_version_it_became() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        assert!(remember_queued(&store, "f", save(s, e, 4, "op-1")));
        // Not landed yet (the op is still queued, the version is the base): the base stays.
        assert_eq!(base_after_own_landed_save(&store, "f", s, e, 4, 4, |_| None), 4);
        // The version moved but the save has not landed (no version recorded for its write): not ours to adopt.
        assert_eq!(base_after_own_landed_save(&store, "f", s, e, 4, 5, |_| None), 4);
        // Landed as 5, and 5 is the version now: adopted.
        let landed = |q: &QueuedSave| (q.op_id == "op-1").then_some(5);
        assert_eq!(base_after_own_landed_save(&store, "f", s, e, 4, 5, landed), 5);
        // A version past it is not.
        assert_eq!(base_after_own_landed_save(&store, "f", s, e, 4, 6, |_| Some(6)), 4);
    }

    /// The viewer's queued save landed as base + 1, then another device saved
    /// base + 2 and the tick recorded it. The next save from the viewer is a conflict: only the version the viewer's
    /// own op became is adopted, never a version past it.
    #[test]
    fn a_version_past_the_one_the_own_save_became_stays_a_conflict() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-1"));
        assert_eq!(
            base_after_own_landed_save(&store, "f", s, e, 4, 6, |_| Some(5)),
            4,
            "another device's version after the own one is not adopted"
        );
    }

    /// Another device's save is never adopted: no record of this viewer's, another session, or another base.
    #[test]
    fn another_device_s_newer_version_stays_a_conflict() {
        let (store, s) = (ViewerSavesStore::default(), session());
        assert_eq!(base_after_own_landed_save(&store, "none", s, 1, 4, 5, |_| Some(5)), 4);
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-1"));
        let other = SessionGeneration::for_test(1_000_004);
        assert_eq!(
            base_after_own_landed_save(&store, "f", other, e, 4, 5, |_| Some(5)),
            4,
            "a session that moved on"
        );
        assert_eq!(
            base_after_own_landed_save(&store, "f", s, e, 2, 5, |_| Some(5)),
            2,
            "another base"
        );
    }

    /// the save found its landing and answers Saved. From the moment it found it, a
    /// read of the version finds it the view's own, also before the answer reached the view (the landing itself is
    /// not asked again: `|_| None`).
    #[test]
    fn a_read_between_the_landing_found_and_the_saved_answer_finds_it_own() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        let record = save(s, e, 4, "op-saved");
        remember_queued(&store, "f", record.clone());
        // What `save_text_for` does when its land wait finds the version, just before it answers Saved.
        assert!(note_landed(&store, "f", &record, 5));
        assert_eq!(own_versions(&store, "f", s, e, |_| None).get(&5), Some(&4));
    }

    /// the first queued save landed as 5, and the next save continued from it and waits
    /// to land. Every read in that wait finds 5 the view's own: no banner about the person's own save.
    #[test]
    fn two_saves_in_a_row_keep_the_first_ones_version_their_own() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-first"));
        let landed = |q: &QueuedSave| (q.op_id == "op-first").then_some(5);
        // The second save, from the base the view shows (4): continued from the first one's 5.
        assert_eq!(base_after_own_landed_save(&store, "f", s, e, 4, 5, landed), 5);
        remember_queued(&store, "f", save(s, e, 5, "op-second"));
        // A read while the second one waits: the first one's 5 is still the view's own.
        assert!(own_versions(&store, "f", s, e, landed).contains_key(&5));
    }

    /// fa2-editor-state (the Windows-free half of "docx save 3 said version 3, the server gave 4"): the first save
    /// landed as 5 and the next one waits. The file is AT 5 and 5 is still the opening's own, so a window that asks
    /// "is the version the file is at one of mine?" says "saved as 5" for a save that has not landed. The latest
    /// save's own landing is None until its own write has landed, and then its own version.
    #[test]
    fn the_latest_saves_landing_is_its_own_version_never_an_earlier_saves() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-first"));
        let first_landed = |q: &QueuedSave| (q.op_id == "op-first").then_some(5);
        assert_eq!(
            latest_landing(&store, "f", s, e, first_landed),
            Some(5),
            "the first save's own landing"
        );
        // The second save, from 5, waits to land: the file is at 5, which is still the opening's own version.
        remember_queued(&store, "f", save(s, e, 5, "op-second"));
        assert!(
            own_versions(&store, "f", s, e, first_landed).contains_key(&5),
            "5 stays the opening's own"
        );
        assert_eq!(
            latest_landing(&store, "f", s, e, first_landed),
            None,
            "but the second save has not landed: nothing to say yet"
        );
        // It lands as 6: that is what it says, now and when asked again.
        let both = |q: &QueuedSave| match q.op_id.as_str() {
            "op-first" => Some(5),
            "op-second" => Some(6),
            _ => None,
        };
        assert_eq!(latest_landing(&store, "f", s, e, both), Some(6));
        assert_eq!(
            latest_landing(&store, "f", s, e, |_| None),
            Some(6),
            "kept, not read again"
        );
    }

    /// Two saves in flight (the second chained behind the first): the first one's landing, noted when it comes, is
    /// not the second's. Only the second's own write makes the answer.
    #[test]
    fn an_earlier_save_landing_after_a_later_one_was_queued_is_not_the_later_ones_landing() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        let (first, second) = (save(s, e, 4, "op-first"), save(s, e, 4, "op-second"));
        remember_queued(&store, "f", first.clone());
        remember_queued(&store, "f", second.clone());
        assert!(
            note_landed(&store, "f", &first, 5),
            "the engine's watch of the first save saw it land"
        );
        assert_eq!(
            latest_landing(&store, "f", s, e, |_| None),
            None,
            "the second one is still on its way"
        );
        assert!(
            own_versions(&store, "f", s, e, |_| None).contains_key(&5),
            "5 is the opening's own"
        );
        assert!(note_landed(&store, "f", &second, 6));
        assert_eq!(latest_landing(&store, "f", s, e, |_| None), Some(6));
    }

    /// A save that was not saved (refused as stale, failed) leaves nothing to wait for, and another opening has none.
    #[test]
    fn a_save_that_was_not_saved_and_another_opening_leave_no_landing_to_say() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-1"));
        assert!(with_saves(&store, "f", s, e, |saves| forget_save(saves, "op-1")));
        assert_eq!(
            latest_landing(&store, "f", s, e, |_| Some(5)),
            None,
            "forgotten: no claim, no landing"
        );
        remember_queued(&store, "f", save(s, e, 4, "op-2"));
        let later = open_saves(&store, "f", s);
        assert_eq!(
            latest_landing(&store, "f", s, e, |_| Some(5)),
            None,
            "an earlier opening's record is gone"
        );
        assert_eq!(
            latest_landing(&store, "f", s, later, |_| Some(5)),
            None,
            "the new opening saved nothing"
        );
    }

    /// Drive-complete win-04 (the Windows test machine, two saves back to back: "Someone else saved first" on the person's own
    /// version): the first save's wait ends (it gave up, or it landed) while the second is on its way. The second
    /// keeps its record, so its landing is read as the opening's own; and a save from the version the view still
    /// shows continues from the head when every version in between is one of this opening's.
    #[test]
    fn the_end_of_one_save_leaves_the_next_ones_record() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-first"));
        remember_queued(&store, "f", save(s, e, 4, "op-second"));
        // The first save's wait gives up on it (its own record only).
        assert!(with_saves(&store, "f", s, e, |saves| forget_save(saves, "op-first")));
        let landed = |q: &QueuedSave| match q.op_id.as_str() {
            "op-first" => Some(5),
            "op-second" => Some(6),
            _ => None,
        };
        assert_eq!(
            latest_landing(&store, "f", s, e, landed),
            Some(6),
            "the second save is still the latest"
        );
        assert!(
            own_versions(&store, "f", s, e, landed).contains_key(&6),
            "and its version the opening's own"
        );
        // Both landed (5 from 4, then 6 chained behind it), with nobody else in between: a third save from the 4 the
        // view was opened at continues from 6. With another device's 5 in between it does not.
        let (other, t) = (ViewerSavesStore::default(), session());
        let o = open_saves(&other, "f", t);
        remember_queued(&other, "f", save(t, o, 4, "op-first"));
        remember_queued(&other, "f", save(t, o, 4, "op-second"));
        assert_eq!(base_after_own_landed_save(&other, "f", t, o, 4, 6, landed), 6);
        let (third, u) = (ViewerSavesStore::default(), session());
        let x = open_saves(&third, "f", u);
        remember_queued(&third, "f", save(u, x, 4, "op-second"));
        assert_eq!(
            base_after_own_landed_save(&third, "f", u, x, 4, 6, landed),
            4,
            "5 is not this opening's: a conflict"
        );
    }

    /// the file opened again while the earlier opening's save waited to land.
    /// The save then lands and notes its version under its own (earlier) opening: refused. The new opening has no own
    /// version, and a save from 4 is never continued from 5 (it answers Conflict).
    #[test]
    fn a_landing_noted_after_the_file_opened_again_is_not_the_new_openings() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let earlier = open_saves(&store, "f", s);
        let record = save(s, earlier, 4, "op-1");
        assert!(remember_queued(&store, "f", record.clone()));
        let now = open_saves(&store, "f", s);
        assert!(!note_landed(&store, "f", &record, 5), "refused: another opening's");
        assert!(own_versions(&store, "f", s, now, |_| Some(5)).is_empty());
        assert_eq!(base_after_own_landed_save(&store, "f", s, now, 4, 5, |_| Some(5)), 4);
    }

    /// the file opened again before the earlier opening's save remembered its
    /// queued write. The late remember is refused; its landing is nobody's own in the new opening.
    #[test]
    fn a_save_remembered_after_the_file_opened_again_is_not_the_new_openings() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let earlier = open_saves(&store, "f", s);
        let now = open_saves(&store, "f", s);
        assert!(
            !remember_queued(&store, "f", save(s, earlier, 4, "op-1")),
            "refused: another opening's"
        );
        let landed = |q: &QueuedSave| (q.op_id == "op-1").then_some(5);
        assert!(own_versions(&store, "f", s, now, landed).is_empty());
        assert_eq!(base_after_own_landed_save(&store, "f", s, now, 4, 5, landed), 4);
    }

    /// a read of the earlier opening copied its queued save out, the file opened
    /// again while it read the landing, and the read then notes the version: refused. Nothing of it is the new
    /// opening's.
    #[test]
    fn a_read_that_notes_after_the_file_opened_again_is_not_the_new_openings() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let earlier = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, earlier, 4, "op-1"));
        let now = std::cell::Cell::new(0);
        // The landing is read with the record copied out; the new opening happens right then.
        let landed = |q: &QueuedSave| {
            now.set(open_saves(&store, "f", s));
            (q.op_id == "op-1").then_some(5)
        };
        assert!(
            own_versions(&store, "f", s, earlier, landed).is_empty(),
            "the earlier opening's record is gone"
        );
        assert!(own_versions(&store, "f", s, now.get(), |_| Some(5)).is_empty());
        assert_eq!(
            base_after_own_landed_save(&store, "f", s, now.get(), 4, 5, |_| Some(5)),
            4
        );
    }

    /// the record is read for its own opening only. A save of the later opening lands
    /// 4 → 5; a late read or save of the earlier opening finds none of it (no own version, no adoption: Conflict).
    #[test]
    fn an_earlier_opening_reads_nothing_of_a_later_ones_saves() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let earlier = open_saves(&store, "f", s);
        let now = open_saves(&store, "f", s);
        let record = save(s, now, 4, "op-now");
        assert!(remember_queued(&store, "f", record.clone()));
        assert!(note_landed(&store, "f", &record, 5));
        assert_eq!(
            own_versions(&store, "f", s, now, |_| None).get(&5),
            Some(&4),
            "the control"
        );
        assert!(own_versions(&store, "f", s, earlier, |_| Some(5)).is_empty());
        assert_eq!(
            base_after_own_landed_save(&store, "f", s, earlier, 4, 5, |_| Some(5)),
            4
        );
    }

    /// a new opening drops the records of other sessions; a session transition of
    /// the account's runtime empties them all; every save that has not ended keeps its own record.
    #[test]
    fn the_records_go_with_their_session_and_every_unsettled_save_keeps_its_own() {
        let (store, s) = (ViewerSavesStore::default(), session());
        let e = open_saves(&store, "f", s);
        remember_queued(&store, "f", save(s, e, 4, "op-1"));
        remember_queued(&store, "f", save(s, e, 4, "op-2"));
        let ops = |saves: &ViewerSaves| saves.queued.iter().map(|q| q.op_id.clone()).collect::<Vec<_>>();
        assert_eq!(
            record_of(&store, "f", s, e, ops),
            Some(vec!["op-1".to_string(), "op-2".to_string()]),
            "both: the first one's landing is still to be read for its own write"
        );
        let other = SessionGeneration::for_test(1_000_004);
        open_saves(&store, "g", other);
        assert!(
            record_of(&store, "f", s, e, |_| ()).is_none(),
            "another session's record went"
        );
        let acct = crate::account::AccountRuntime::new(crate::account::AccountId("viewer-saves".into()));
        let turn = acct.session_generation();
        open_saves(&acct.viewer_saves, "f", turn);
        acct.advance_session_generation_holding_session_write_lock(crate::account::SessionTransition::Lock);
        assert!(
            acct.viewer_saves.0.lock().unwrap().is_empty(),
            "a session transition empties them"
        );
    }

    /// A lock or sign-out (the session transition) stops every landing watch (its task, holding the old token and
    /// key, is dropped, so no call goes out with them) and zeroizes the kept plaintext copy.
    #[test]
    fn a_session_end_stops_the_landing_watch_and_wipes_the_saved_copy() {
        use crate::account::SessionTransition;
        for transition in [SessionTransition::Lock, SessionTransition::SignOut] {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let acct = crate::account::AccountRuntime::new(crate::account::AccountId("viewer-end".into()));
            let turn = acct.session_generation();
            keep_saved_copy(turn, "f", 3, b"plaintext document");
            assert!(saved_copy(turn, "f", 3).is_some());
            // The watch task owns the old session's credentials; its drop is the proof it no longer runs.
            let credentials = Arc::new(());
            let held = credentials.clone();
            let watcher = rt.spawn(async move {
                let _token = held;
                loop {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            });
            acct.viewer_saves.track_watcher(watcher.abort_handle());
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(Arc::strong_count(&credentials), 2, "the watch is running");

            acct.advance_session_generation_holding_session_write_lock(transition);

            let ended = rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), watcher).await });
            assert!(
                matches!(ended, Ok(Err(ref e)) if e.is_cancelled()),
                "the watch was stopped"
            );
            assert_eq!(Arc::strong_count(&credentials), 1, "its token and key were dropped");
            assert!(SAVED_COPY.lock().unwrap().is_none(), "the saved copy is gone");
            assert!(acct.viewer_saves.1.lock().unwrap().is_empty());
        }
    }

    fn set_version(db: &StateDb, file_id: &str, version: i64) {
        let mut contract = db.get_file_contract_state(file_id).unwrap().unwrap();
        contract.current_version = version;
        db.set_file_contract_state(&contract).unwrap();
    }

    /// The version a save became is read from its own landing, through the real accept, claim and landing
    /// transaction: the write the viewer's save is queued under (the same accept `queue_file_provider_modify_from`
    /// makes) is the one the landing records the produced version for. A version another device made after it is
    /// not that version, and stays a conflict.
    #[test]
    fn the_version_a_save_became_is_read_from_its_own_landing() {
        let dir = tempfile::tempdir().unwrap();
        let db = StateDb::open(dir.path().join("state.db")).unwrap();
        db.upsert_file(&FileEntry {
            file_id: "f".into(),
            path: "f.txt".into(),
            status: FileStatus::Local,
            size_bytes: 1,
            modified_at: 0,
            content_hash: None,
            remote_updated_at: 10,
            parent_id: None,
            item_kind: ItemKind::File,
        })
        .unwrap();
        set_version(&db, "f", 4);
        db.track_staged_payload("/staged/viewer", None, false).unwrap();
        let accepted = db
            .accept_finder_write(
                &FinderAccept {
                    retire_parked: None,
                    op_id: "viewer-op",
                    file_id: "f",
                    kind: FinderAcceptKind::Modify {
                        incoming_base: Some("4"),
                    },
                    parent_id: None,
                    target_path: Some("f.txt"),
                    metadata_json: "{}",
                    payload_path: "/staged/viewer",
                    size_bytes: 3,
                    modified_at: 20,
                    backup_source_key: None,
                    now: 20,
                },
                &|_, _| Vec::new(),
            )
            .unwrap();
        let AcceptOutcome::Queued { token, .. } = accepted else {
            panic!("the save is queued")
        };
        let session = SessionGeneration::for_test(1);
        let store = ViewerSavesStore::default();
        let epoch = open_saves(&store, "f", session);
        let record = || QueuedSave {
            session,
            epoch,
            base: 4,
            op_id: "viewer-op".into(),
            token: Some(token.clone()),
            elsewhere: false,
        };
        assert_eq!(landed_version(&db, "f", &record()), None, "still queued");
        let ClaimOutcome::Claimed(claimed) = db.claim_operation("viewer-op", 21).unwrap() else {
            panic!("the save is claimed")
        };
        let write_id = claimed.write.as_ref().map(|write| write.write_id.clone());
        assert!(
            write_id.is_some(),
            "the save is write-keyed: its landing records the version it became"
        );
        let input = LandingInput {
            op_id: "viewer-op",
            claim_id: Some(&claimed.claim_id),
            write_id: write_id.as_deref(),
            local_file_id: "f",
            server_file_id: "f",
            target_path: Some("f.txt"),
            parent_id: None,
            landed_base: Some(4),
            produced_version: 5,
            produced_object_version_id: "object-5",
            size_bytes: 3,
            content_type: None,
            mime_type: None,
            completed_payload: Some("/staged/viewer"),
            completed_payload_hash: None,
            // The viewer's save never writes the sync folder's copy (task 2523, F2).
            place_written: false,
            finalization: None,
            now: 22,
        };
        let rekey = |op: &PendingOperation, _: &str| -> std::result::Result<Option<String>, StateDbError> {
            Ok(op.metadata_json.clone())
        };
        assert!(db.apply_landing(&input, &rekey).unwrap().is_some(), "it lands");
        assert_eq!(landed_version(&db, "f", &record()), Some(5));
        // The viewer's read of the version learns that 5 is its own save, as often as it
        // asks, and forgets nothing: the next save from the viewer still continues from 5.
        remember_queued(&store, "f", record());
        let read = |q: &QueuedSave| landed_version(&db, "f", q);
        for _ in 0..2 {
            assert_eq!(
                own_versions(&store, "f", session, epoch, read).get(&5),
                Some(&4),
                "the own save's landed version, saved from 4"
            );
        }
        assert!(
            own_versions(&store, "f", SessionGeneration::for_test(1_000_009), epoch, read).is_empty(),
            "another session's record says nothing"
        );
        assert_eq!(
            base_after_own_landed_save(&store, "f", session, epoch, 4, 5, read),
            5,
            "still continued from: the reads forgot nothing"
        );
        // the file opened again (open, Try again, Show it). The new opening holds none of
        // the earlier saves: the landing is not its own, and a save from the version it shows is a conflict.
        let reopened = open_saves(&store, "f", session);
        assert!(
            own_versions(&store, "f", session, reopened, read).is_empty(),
            "not the new opening's own"
        );
        assert_eq!(
            base_after_own_landed_save(&store, "f", session, reopened, 4, 5, read),
            4,
            "never continued from: the save from 4 answers Conflict"
        );
        // Another device saved after it, and the tick recorded its version.
        set_version(&db, "f", 6);
        let again = open_saves(&store, "f", session);
        remember_queued(
            &store,
            "f",
            QueuedSave {
                epoch: again,
                ..record()
            },
        );
        let read_again = |q: &QueuedSave| landed_version(&db, "f", q);
        assert_eq!(
            base_after_own_landed_save(&store, "f", session, again, 4, 6, read_again),
            4,
            "a version past the own one: a conflict"
        );
        assert_eq!(
            base_after_own_landed_save(&store, "f", session, again, 4, 5, read_again),
            5,
            "the own landed version: continued from"
        );
        // A write that did not land has no version.
        let other = QueuedSave {
            token: Some(format!("5:w{}", "0".repeat(32))),
            ..record()
        };
        assert_eq!(landed_version(&db, "f", &other), None);
        // Drive-complete win-04: a later save takes the file's one held write. The first save's version is still
        // read from its own landing (it used to be read from the held write, and so was lost to the next save).
        db.track_staged_payload("/staged/viewer-2", None, false).unwrap();
        let next = db
            .accept_finder_write(
                &FinderAccept {
                    retire_parked: None,
                    op_id: "viewer-op-2",
                    file_id: "f",
                    kind: FinderAcceptKind::Modify {
                        incoming_base: Some("6"),
                    },
                    parent_id: None,
                    target_path: Some("f.txt"),
                    metadata_json: "{}",
                    payload_path: "/staged/viewer-2",
                    size_bytes: 4,
                    modified_at: 30,
                    backup_source_key: None,
                    now: 30,
                },
                &|_, _| Vec::new(),
            )
            .unwrap();
        assert!(matches!(next, AcceptOutcome::Queued { .. }), "the next save is queued");
        assert_ne!(
            db.held_write("f").unwrap().map(|held| held.token().to_string()),
            Some(token.clone()),
            "the held write is the next save's now"
        );
        assert_eq!(landed_version(&db, "f", &record()), Some(5));
    }

    /// w27: the file's detail answers `download_version.version_number`; no `current_version` key exists.
    #[test]
    fn the_head_is_read_from_the_file_detail_s_download_version() {
        let meta = serde_json::json!({
            "id": "f", "size_bytes": 6543,
            "download_version": { "object_version_id": "o", "version_number": 5 }
        });
        assert_eq!(super::head_of(&meta), Some((5, 6543)));
        assert_eq!(super::head_of(&serde_json::json!({ "size_bytes": 1 })), None);
    }
}
