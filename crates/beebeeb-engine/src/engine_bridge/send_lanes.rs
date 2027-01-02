//! Send lanes: which queued change one queue step sends next, and how many it sends at once.
//!
//! The lanes are futures of the queue step itself, never tasks of their own: a stop that ends the step ends them all,
//! and nothing is left that holds the key. [`SendQueue`] only decides; the sending is `lifecycle.rs`.
//!
//! What waits for what, whatever lane is free:
//! - two changes of one item go one after the other, in queue order;
//! - a change in a folder waits for that folder's create;
//! - a move, trash or restore of a FOLDER waits for the changes before it that touch that folder, and the changes
//!   after it that touch the folder wait for it. Two of those keep their order whatever they touch.
//!
//! A change that waits stands aside: only what is related to it waits with it, never the whole queue.

use super::*;

/// Changes sent at once that move no more than [`SMALL_FILE_MAX`] each.
pub(super) const SMALL_LANES: usize = 4;
/// How many of the [`SMALL_LANES`] the backup may hold, so a change always finds one.
pub(super) const SMALL_BACKUP_LANES: usize = SMALL_LANES - 1;
/// The largest file that goes up beside others: two chunks. A larger one has a lane to itself (and sends up to four
/// chunks at once in it), so the bytes held for uploads stay bounded: two chunks for each of the [`SMALL_LANES`], and
/// four for each of the three large lanes (a change, a backup, a save).
pub(super) const SMALL_FILE_MAX: u64 = 8 * 1024 * 1024;

/// The lane a change is sent in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Lane {
    Small,
    Large,
    BackupLarge,
    /// Kept free for a person's save of a file that exists already, whatever its size.
    Save,
}

/// The folders a change touches, up to the top level. `unknown`: a folder on the way has no row here, so it may be in
/// any folder.
#[derive(Debug, Clone, Default)]
struct Places {
    chains: Vec<Arc<Chain>>,
    unknown: bool,
}

#[derive(Debug, Default)]
struct Chain {
    folders: Vec<String>,
    unknown: bool,
}

impl Places {
    fn may_be_in(&self, folder: &str) -> bool {
        self.unknown || self.chains.iter().any(|chain| chain.folders.iter().any(|id| id == folder))
    }
}

struct Entry {
    op: PendingOperation,
    file: Option<Arc<str>>,
    parent: Option<Arc<str>>,
    /// A move, trash or restore of a folder, or of an item with no row here.
    folder_change: bool,
    save: bool,
    /// Whether it moves more than [`SMALL_FILE_MAX`]; read when it is first looked at.
    large: Option<bool>,
    places: Option<Places>,
}

impl Entry {
    fn new(db: &StateDb, op: PendingOperation) -> Result<Self, EngineError> {
        let folder_change = matches!(
            op.kind,
            OperationKind::MoveFile | OperationKind::TrashFile | OperationKind::RestoreFile
        ) && match op.file_id.as_deref() {
            Some(id) => db.get_file(id)?.is_none_or(|row| row.is_dir()),
            None => true,
        };
        let save = !is_backup_op(&op)
            && is_upload(&op)
            && op
                .metadata_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .is_some_and(|metadata| !is_create_file_operation(&metadata));
        Ok(Self {
            file: op.file_id.as_deref().map(Arc::from),
            parent: op.parent_id.as_deref().map(Arc::from),
            op,
            folder_change,
            save,
            large: None,
            places: None,
        })
    }

    fn is_backup(&self) -> bool {
        is_backup_op(&self.op)
    }

    /// Whether it moves more than one small file's bytes: the staged copy's size (a backup's: its own file's), or the
    /// row's for a download.
    fn is_large(&mut self, db: &StateDb) -> bool {
        *self.large.get_or_insert_with(|| {
            let bytes = match self.op.kind {
                OperationKind::UploadFile | OperationKind::UploadVersion => {
                    let source = match self.op.payload_path.as_deref() {
                        Some(path) => Some(PathBuf::from(path)),
                        None => db
                            .backup_upload_op(&self.op.op_id)
                            .ok()
                            .flatten()
                            .map(|backup| backup.source_path),
                    };
                    source.and_then(|path| std::fs::metadata(path).ok()).map(|meta| meta.len())
                }
                OperationKind::HydrateFile => self
                    .op
                    .file_id
                    .as_deref()
                    .and_then(|id| db.get_file(id).ok().flatten())
                    .and_then(|row| u64::try_from(row.size_bytes).ok()),
                _ => None,
            };
            bytes.unwrap_or(0) > SMALL_FILE_MAX
        })
    }
}

fn is_upload(op: &PendingOperation) -> bool {
    matches!(op.kind, OperationKind::UploadFile | OperationKind::UploadVersion)
}

/// A change the backup queued itself (`StateDb::enqueue_backup_upload`): it names no target path. The folder's key alone
/// does not say so: a person's change under `Backups/<this device>/<folder>` gets that key from its target path.
pub(super) fn is_backup_op(op: &PendingOperation) -> bool {
    op.backup_source_key.is_some() && op.target_path.is_none()
}

/// What stands before the change being looked at: everything in flight, and everything passed over in this look.
#[derive(Default)]
struct Ahead {
    files: HashSet<Arc<str>>,
    new_folders: HashSet<Arc<str>>,
    /// The folders whose move, trash or restore stands before (`None`: a change that names no item).
    folder_changes: Vec<Option<Arc<str>>>,
    /// Where the others are; kept only while a folder change is queued or in flight.
    others: Vec<(Places, bool)>,
}

impl Ahead {
    fn add(&mut self, entry: &Entry) {
        self.files.extend(entry.file.clone());
        if entry.op.kind == OperationKind::CreateFolder {
            self.new_folders.extend(entry.file.clone());
        }
        if entry.folder_change {
            self.folder_changes.push(entry.file.clone());
        } else if let Some(places) = entry.places.clone() {
            self.others.push((places, entry.is_backup()));
        }
    }

    fn holds(&self, entry: &Entry) -> bool {
        if entry.file.as_ref().is_some_and(|id| self.files.contains(id))
            || entry.parent.as_ref().is_some_and(|id| self.new_folders.contains(id))
        {
            return true;
        }
        if entry.folder_change {
            return !self.folder_changes.is_empty()
                || self.others.iter().any(|(places, backup)| related(places, *backup, entry.file.as_deref()));
        }
        let Some(places) = entry.places.as_ref() else {
            return false;
        };
        self.folder_changes
            .iter()
            .any(|folder| related(places, entry.is_backup(), folder.as_deref()))
    }
}

/// Whether a change at `places` may touch `folder`. A backup's folders need no row here, so for a backup upload an
/// unknown place is no reason to hold the person's change for as long as the backup of a large file takes.
fn related(places: &Places, backup: bool, folder: Option<&str>) -> bool {
    match folder {
        None => true,
        Some(folder) if backup => places
            .chains
            .iter()
            .any(|chain| chain.folders.iter().any(|id| id == folder)),
        Some(folder) => places.may_be_in(folder),
    }
}

/// What the starter answered for one change ([`SendQueue::start_next`]).
pub(super) enum Start<J> {
    /// It is claimed: send it.
    Go(J),
    /// Not this step's to send (gone, no longer due, waiting in the queue, or another step's): off the list.
    Skip,
    /// Another step is sending another change of the same item: it stays on the list.
    Busy,
}

/// The changes one queue step still has to send, and the ones it is sending.
pub(super) struct SendQueue {
    changes: VecDeque<Entry>,
    /// The backup's uploads stand behind every change.
    backups: VecDeque<Entry>,
    in_flight: Vec<(Entry, Lane)>,
    chains: HashMap<String, Arc<Chain>>,
    /// An upload limit is set. It is one count for every upload together, so few share it: one small upload, one large
    /// one and one save at a time.
    limited: bool,
}

impl SendQueue {
    pub(super) fn new(limited: bool) -> Self {
        Self {
            changes: VecDeque::new(),
            backups: VecDeque::new(),
            in_flight: Vec::new(),
            chains: HashMap::new(),
            limited,
        }
    }

    /// Whether the list holds `op_id`, waiting or in flight.
    fn holds(&self, op_id: &str) -> bool {
        self.changes
            .iter()
            .chain(&self.backups)
            .chain(self.in_flight.iter().map(|(entry, _)| entry))
            .any(|entry| entry.op.op_id == op_id)
    }

    /// The due work, read again: it replaces what waits (in the queue's order); what is in flight stays.
    pub(super) fn replace(&mut self, db: &StateDb, due: Vec<PendingOperation>) -> Result<(), EngineError> {
        self.chains.clear();
        let sizes: HashMap<String, bool> = self
            .changes
            .drain(..)
            .chain(self.backups.drain(..))
            .filter_map(|entry| Some((entry.op.op_id, entry.large?)))
            .collect();
        let sending: HashSet<&str> = self.in_flight.iter().map(|(entry, _)| entry.op.op_id.as_str()).collect();
        for op in due {
            if sending.contains(op.op_id.as_str()) {
                continue;
            }
            let mut entry = Entry::new(db, op)?;
            entry.large = sizes.get(&entry.op.op_id).copied();
            if entry.is_backup() {
                self.backups.push_back(entry);
            } else {
                self.changes.push_back(entry);
            }
        }
        Ok(())
    }

    /// Forget what waits, until the due work is read again; what is in flight stays.
    pub(super) fn drop_waiting(&mut self) {
        self.changes.clear();
        self.backups.clear();
    }

    /// Changes queued since the list was read: behind what waits.
    pub(super) fn append(&mut self, db: &StateDb, new: Vec<PendingOperation>) -> Result<(), EngineError> {
        // A folder may have moved since the list was read: what comes in now is looked up where it is now.
        self.chains.clear();
        for op in new {
            if self.holds(&op.op_id) {
                continue;
            }
            let entry = Entry::new(db, op)?;
            if entry.is_backup() {
                self.backups.push_back(entry);
            } else {
                self.changes.push_back(entry);
            }
        }
        Ok(())
    }

    /// `op_id` is no longer in flight.
    pub(super) fn finished(&mut self, op_id: &str) {
        self.in_flight.retain(|(entry, _)| entry.op.op_id != op_id);
    }

    /// Whether a lane for a small change is free: nothing that waits could start.
    pub(super) fn has_room(&self) -> bool {
        self.used(Lane::Small) < SMALL_LANES
    }

    fn used(&self, lane: Lane) -> usize {
        self.in_flight.iter().filter(|(_, used)| *used == lane).count()
    }

    /// The next change that may start now: `start` claims it, and its answer is returned once it said `Go`. A save goes
    /// first when its lane is free, wherever it stands. `saves_only`: nothing else is started. `None`: nothing can
    /// start now.
    pub(super) fn start_next<J>(
        &mut self,
        db: &StateDb,
        saves_only: bool,
        start: &mut dyn FnMut(&mut PendingOperation) -> anyhow::Result<Start<J>>,
    ) -> anyhow::Result<Option<J>> {
        if self.used(Lane::Save) == 0
            && self.changes.iter().any(|entry| entry.save)
            && let Some(job) = self.scan(db, false, true, start)?
        {
            return Ok(Some(job));
        }
        if saves_only {
            return Ok(None);
        }
        if let Some(job) = self.scan(db, false, false, start)? {
            return Ok(Some(job));
        }
        self.scan(db, true, false, start)
    }

    fn scan<J>(
        &mut self,
        db: &StateDb,
        backups: bool,
        for_a_save: bool,
        start: &mut dyn FnMut(&mut PendingOperation) -> anyhow::Result<Start<J>>,
    ) -> anyhow::Result<Option<J>> {
        let small = self.used(Lane::Small);
        let small_backups = self
            .in_flight
            .iter()
            .filter(|(entry, lane)| *lane == Lane::Small && entry.is_backup())
            .count();
        let large_lane = if backups { Lane::BackupLarge } else { Lane::Large };
        let small_free = small < SMALL_LANES && (!backups || small_backups < SMALL_BACKUP_LANES);
        let large_free = self.used(large_lane) == 0;
        let small_upload_free = !self.limited
            || !self
                .in_flight
                .iter()
                .any(|(entry, lane)| *lane == Lane::Small && is_upload(&entry.op));
        let large_upload_free = !self.limited
            || !self
                .in_flight
                .iter()
                .any(|(entry, lane)| matches!(lane, Lane::Large | Lane::BackupLarge) && is_upload(&entry.op));
        if !for_a_save && !small_free && !large_free {
            return Ok(None);
        }

        let mut list = std::mem::take(if backups { &mut self.backups } else { &mut self.changes });
        let place_matters = list
            .iter()
            .chain(self.in_flight.iter().map(|(entry, _)| entry))
            .any(|entry| entry.folder_change);
        let mut ahead = Ahead::default();
        for (entry, _) in &mut self.in_flight {
            if place_matters {
                locate(db, &mut self.chains, entry)?;
            }
            ahead.add(entry);
        }
        let mut found = Ok(None);
        let mut at = 0;
        while at < list.len() {
            let entry = &mut list[at];
            if place_matters {
                locate(db, &mut self.chains, entry)?;
            }
            let lane = if ahead.holds(entry) {
                None
            } else if for_a_save {
                entry.save.then_some(Lane::Save)
            } else if entry.is_large(db) {
                (large_free && (large_upload_free || !is_upload(&entry.op))).then_some(large_lane)
            } else {
                (small_free && (small_upload_free || !is_upload(&entry.op))).then_some(Lane::Small)
            };
            if let Some(lane) = lane {
                match start(&mut entry.op) {
                    Err(error) => {
                        found = Err(error);
                        break;
                    }
                    Ok(Start::Go(job)) => {
                        let mut entry = list.remove(at).expect("the change looked at");
                        // It was read again before its claim: a landing may have moved it to the file's own id.
                        entry.file = entry.op.file_id.as_deref().map(Arc::from);
                        entry.parent = entry.op.parent_id.as_deref().map(Arc::from);
                        self.in_flight.push((entry, lane));
                        found = Ok(Some(job));
                        break;
                    }
                    Ok(Start::Skip) => {
                        list.remove(at);
                        continue;
                    }
                    Ok(Start::Busy) => {}
                }
            }
            ahead.add(&list[at]);
            at += 1;
        }
        if backups {
            self.backups = list;
        } else {
            self.changes = list;
        }
        found
    }
}

/// Read, once, the folders `entry` touches: the ones it is in, the one it goes to and the one it left.
fn locate(db: &StateDb, chains: &mut HashMap<String, Arc<Chain>>, entry: &mut Entry) -> Result<(), EngineError> {
    if entry.places.is_some() || entry.folder_change {
        return Ok(());
    }
    let mut places = Places::default();
    let mut from: Vec<String> = entry.op.parent_id.clone().into_iter().collect();
    if let Some(row) = entry.op.file_id.as_deref().map(|id| db.get_file(id)).transpose()?.flatten() {
        places.unknown |= row.parent_id.is_none() && is_nested(&row.path);
        from.extend(row.parent_id);
    }
    let metadata = entry
        .op
        .metadata_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .unwrap_or_default();
    match metadata.get("vacated_parent_id") {
        Some(left) => from.extend(left.as_str().map(str::to_string)),
        None => places.unknown |= entry.op.kind == OperationKind::MoveFile,
    }
    from.sort();
    from.dedup();
    for folder in from {
        let chain = match chains.get(&folder) {
            Some(chain) => Arc::clone(chain),
            None => {
                let chain = Arc::new(chain_of(db, &folder)?);
                chains.insert(folder, Arc::clone(&chain));
                chain
            }
        };
        places.unknown |= chain.unknown;
        places.chains.push(chain);
    }
    entry.places = Some(places);
    Ok(())
}

fn chain_of(db: &StateDb, folder: &str) -> Result<Chain, EngineError> {
    let mut chain = Chain::default();
    let mut next = Some(folder.to_string());
    while let Some(id) = next {
        // A loop of parents (never expected) is an unknown place, not an endless walk.
        if chain.folders.contains(&id) {
            chain.unknown = true;
            break;
        }
        let row = db.get_file(&id)?;
        chain.folders.push(id);
        next = match row {
            Some(row) => {
                chain.unknown |= row.parent_id.is_none() && is_nested(&row.path);
                row.parent_id
            }
            None => {
                chain.unknown = true;
                None
            }
        };
    }
    Ok(chain)
}

fn is_nested(path: &str) -> bool {
    path.trim_matches('/').contains('/')
}

/// The database files with a whole queue step running: whether another step was asked for meanwhile, and whether one of
/// those also sends the backup's uploads.
static STEPS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, (bool, bool)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// One whole queue step at a time for each database. A second one (a nudge while the tick's step sends) does not send
/// beside it, where a folder's trash could pass a move out of it that is still in flight: it asks the running step to
/// look at the queue again, and that step sends the save in the lane kept free for it.
pub(super) struct StepTurn {
    key: String,
    held: bool,
}

impl StepTurn {
    /// `None`: a step is running, and it was asked to look again. `backups`: this step sends the backup's uploads too.
    pub(super) fn take(key: String, backups: bool) -> Option<Self> {
        let mut steps = STEPS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((asked, wants_backups)) = steps.get_mut(&key) {
            *asked = true;
            *wants_backups |= backups;
            return None;
        }
        steps.insert(key.clone(), (false, false));
        Some(Self { key, held: true })
    }

    /// Whether a step was asked for since the last look.
    pub(super) fn asked_again(&self) -> bool {
        let mut steps = STEPS.lock().unwrap_or_else(|p| p.into_inner());
        steps
            .get_mut(&self.key)
            .is_some_and(|(asked, _)| std::mem::take(asked))
    }

    /// Whether a step that also sends the backup's uploads was turned away since this was last asked.
    pub(super) fn backups_asked(&self) -> bool {
        let mut steps = STEPS.lock().unwrap_or_else(|p| p.into_inner());
        steps
            .get_mut(&self.key)
            .is_some_and(|(_, wants_backups)| std::mem::take(wants_backups))
    }

    /// End the step, unless one was asked for since the last look (`false`): no ask is lost between the two.
    pub(super) fn end(&mut self) -> bool {
        let mut steps = STEPS.lock().unwrap_or_else(|p| p.into_inner());
        if steps
            .get_mut(&self.key)
            .is_some_and(|(asked, _)| std::mem::take(asked))
        {
            return false;
        }
        steps.remove(&self.key);
        self.held = false;
        true
    }
}

impl Drop for StepTurn {
    fn drop(&mut self) {
        if self.held {
            STEPS.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.key);
        }
    }
}
