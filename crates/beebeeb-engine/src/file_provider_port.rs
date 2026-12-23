//! What the engine asks of the macOS File Provider bridge: a working-set signal, and a signal for one folder's listing,
//! through the shell's bridge gate.
//!
//! The bridge (the Objective-C shim, its one-per-process gate) stays in the shell; the engine names it only through
//! [`FileProviderPort`]. The host hands its port over when the runner starts ([`install_from`]); the runner's
//! signal path calls [`signal_working_set`]. An edit the Files window makes tells Finder at once ([`tell_finder`]):
//! the working set and the folders whose listings changed, from a thread of its own that coalesces what comes in while a
//! call is out. Must not: queue, retry or decide what is owed (the runner's `OwedWorkingSetSignal` does), or name the
//! bridge.

use std::sync::{Arc, Mutex};

use crate::finder_setup::error::{app_code, FpError, APP_DOMAIN};
use crate::host::EngineHost;

/// Result of a best-effort working-set signal (task 1697).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkingSetSignalOutcome {
    /// The system accepted the signal (or the domain is not registered —
    /// nothing to signal is not a failure; sync continues regardless).
    Delivered,
}

/// A folder whose listing Finder may hold: the top level, the trash, or a folder by its id. What a signal for one folder
/// names; the bridge turns it into the system's own container identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Container {
    Top,
    Trash,
    Folder(String),
}

impl Container {
    /// The container a `parent_id` column (or the change log's name of one) says: `None` is the top level, and so is the
    /// File Provider's own name for it; the trash container's two names are the trash.
    pub fn of_parent(parent: Option<&str>) -> Self {
        match parent {
            None | Some("NSFileProviderRootContainerItemIdentifier" | "__fp_root__" | "rootContainer") => Self::Top,
            Some("NSFileProviderTrashContainerItemIdentifier" | "trashContainer") => Self::Trash,
            Some(folder) => Self::Folder(folder.to_string()),
        }
    }
}

/// The shell's File Provider bridge, as far as the engine uses it.
pub trait FileProviderPort: Send + Sync + 'static {
    /// Signal the replica's working set, through the one bridge gate. A busy gate answers at once with the error
    /// [`is_gate_busy`] recognises; any other error is the OS failing. Never blocks on a gate another call holds.
    fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError>;

    /// Fix-all 2, item 12: signal ONE container's enumerator (a folder's listing, the top's, the trash's), through the
    /// one bridge gate, as [`Self::signal_working_set`] does. A replicated extension's system may honour only the
    /// working set and ignore this: it is best effort, and its refusal is no failure of sync. The default has nothing
    /// to signal (a port with no bridge behind it).
    fn signal_container(&self, container: &Container) -> Result<(), FpError> {
        let _ = container;
        Ok(())
    }

    /// Dm-72: Finder's own copy of the item `item_id` (the system's place for it in the File Provider domain).
    /// `read` is called once with its path, and only for the length of that call may the app read there (the
    /// security scope of the URL the system returned is held around it). `false`: the system named no place (the
    /// item is not in Finder, the gate was busy, the call failed) and `read` was not called. The path may be a
    /// file without its bytes (online only): the caller asks its attributes before it opens it.
    fn with_finder_copy(&self, item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
        let _ = (item_id, read);
        false
    }

    /// Whether Finder holds the bytes of every one of `item_ids`, by what the shell knows of Finder now: never waits for the
    /// system. `false` also while Finder has not said. `None`: this port has nobody to ask.
    fn copies_are_here(&self, item_ids: &[String]) -> Option<bool> {
        let _ = item_ids;
        None
    }

    /// Takes the app's location out of Finder, for another account's start over this data. The system keeps every file in
    /// it that was never handed to the app, and the shell tells the person where. `Ok` only when no location is registered
    /// now (also when there was none). May wait for the system some seconds: call it from a worker.
    fn remove_location(&self) -> Result<(), FpError> {
        Err(FpError::app(
            app_code::UNEXPECTED_BRIDGE_RETURN,
            "this port cannot remove the location",
        ))
    }

    /// Mac-269: asks the system to download the whole item into Finder (materialise it), so it stays there as a normal
    /// downloaded file after an open. May wait for the system: call it from a worker. `false`: not asked.
    fn request_download(&self, item_id: &str) -> bool {
        let _ = item_id;
        false
    }
}

/// Mac-269: after an open that downloaded a file from the server, asks Finder to keep it downloaded, so the next
/// open (also after a relaunch) reads Finder's copy while its version is still the server's. Never waits: the
/// ask goes out on a thread of its own (inline in a test build). No port installed, or not a Mac: nothing.
pub(crate) fn request_finder_download(item_id: &str) {
    if !local_copies_are_finders() {
        return;
    }
    let id = item_id.to_string();
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = std::thread::Builder::new()
        .name("beebeeb-keep-open".into())
        .spawn(move || {
            request_download(&id);
        });
    #[cfg(any(test, feature = "test-support"))]
    request_download(&id);
}

/// [`FileProviderPort::request_download`] through the installed port. `false`: refused, or no port is installed. Waits
/// for the system: a worker's.
pub(crate) fn request_download(item_id: &str) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.request_download(item_id);
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    port.is_some_and(|port| port.request_download(item_id))
}

/// [`FileProviderPort::copies_are_here`] through the installed port. `None`: nobody to ask.
pub(crate) fn copies_are_here(item_ids: &[String]) -> Option<bool> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.copies_are_here(item_ids);
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    port.and_then(|port| port.copies_are_here(item_ids))
}

/// Whether Finder's own copy of `item_id` has its bytes on this Mac, by its attributes: nothing is opened, so nothing is
/// downloaded by the look. `false` also when Finder names no place for it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac asks (and the tests, as one does)
pub(crate) fn finder_holds_the_bytes(item_id: &str) -> bool {
    let mut held = false;
    with_finder_copy(item_id, &mut |path| {
        held = std::fs::symlink_metadata(path).is_ok_and(|meta| {
            #[cfg(target_os = "macos")]
            {
                use std::os::macos::fs::MetadataExt;
                /// `SF_DATALESS` (`sys/stat.h`): the file's bytes are not on this Mac.
                const SF_DATALESS: u32 = 0x4000_0000;
                meta.is_file() && meta.st_flags() & SF_DATALESS == 0
            }
            #[cfg(not(target_os = "macos"))]
            {
                meta.is_file()
            }
        });
    });
    held
}

/// Pure decision core for the runner's signal path: an operation batch that
/// changed items always asks for a working-set signal (Replicated honors ONLY
/// `.workingSet`); anything else never touches the bridge.
pub fn should_signal_working_set(changed_item_ids: &[String]) -> bool {
    !changed_item_ids.is_empty()
}

/// Whether `error` is the gate answering "busy" (an earlier bridge call has not returned), as opposed to
/// the OS failing. The engine's working-set signal owes its ids to the next tick in that case.
pub fn is_gate_busy(error: &FpError) -> bool {
    error.domain == APP_DOMAIN && error.code == app_code::OP_TIMEOUT
}

/// The bridge is one per process (like its gate), so the port is too. The last runner start wins.
static PORT: Mutex<Option<Arc<dyn FileProviderPort>>> = Mutex::new(None);

/// The runner starts, or an account switch does before it: take the host's port. A host without one (a platform with no File Provider) leaves the
/// slot as it was.
pub(crate) fn install_from(host: &dyn EngineHost) {
    if let Some(port) = host.file_provider() {
        *PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(port);
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// Test-only: the port this thread's signals go to instead of the installed one.
    static TEST_PORT: std::cell::RefCell<Option<Arc<dyn FileProviderPort>>> = const { std::cell::RefCell::new(None) };
}

/// One working-set signal through the installed port. No port installed is a failure that is not "busy": the
/// caller logs it and owes nothing, as for any other bridge failure.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the runner's signal path is macOS-only
pub(crate) fn signal_working_set() -> Result<WorkingSetSignalOutcome, FpError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.signal_working_set();
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    match port {
        Some(port) => port.signal_working_set(),
        None => Err(FpError::app(
            app_code::UNEXPECTED_BRIDGE_RETURN,
            "no File Provider port is installed",
        )),
    }
}

/// One folder's listing signalled through the installed port. No port installed fails as [`signal_working_set`] does.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // the signaller is macOS-only (and the tests')
pub(crate) fn signal_container(container: &Container) -> Result<(), FpError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.signal_container(container);
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    match port {
        Some(port) => port.signal_container(container),
        None => Err(FpError::app(
            app_code::UNEXPECTED_BRIDGE_RETURN,
            "no File Provider port is installed",
        )),
    }
}

/// The app's Finder location removed through the installed port ([`FileProviderPort::remove_location`]). No port
/// installed fails, as for the signals.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac has a location (and the tests)
pub(crate) fn remove_location() -> Result<(), FpError> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.remove_location();
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    match port {
        Some(port) => port.remove_location(),
        None => Err(FpError::app(
            app_code::UNEXPECTED_BRIDGE_RETURN,
            "no File Provider port is installed",
        )),
    }
}

/// What an edit of the Files window tells Finder at once (fix-all 2, item 12): the items it changed (owed to the next
/// tick when the working set could not be told), and the folders whose listings changed (an item's old parent and its
/// new one). Never a name or a path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FinderTell {
    /// Signal the working set too (an edit does; the tick's signal went out on its own and asks for the folders only).
    pub working_set: bool,
    pub ids: Vec<String>,
    pub containers: Vec<Container>,
}

/// The most folders one signal names: a bigger batch is told by the working set.
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
const MAX_CONTAINERS: usize = 8;

/// How many times a busy bridge gate is asked, and how long before asking again: an edit's signal is not a tick's, it is
/// waited for by a person who looks at Finder, and the gate is held for the 2 s a call may wait on the system. The working
/// set is asked for about 3 s; a folder's listing, which the system may not honour at all, only a few times. (A test
/// build never sleeps.)
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
const WORKING_SET_TRIES: usize = 10;
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
const CONTAINER_TRIES: usize = 3;
#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
const BUSY_PAUSE: std::time::Duration = std::time::Duration::from_millis(300);

#[cfg(any(target_os = "macos", test, feature = "test-support"))]
impl FinderTell {
    /// What this and `later` say together: first-seen order, no duplicates.
    #[cfg_attr(any(test, feature = "test-support"), allow(dead_code))]
    fn merged(mut self, later: FinderTell) -> FinderTell {
        self.working_set |= later.working_set;
        for id in later.ids {
            if !self.ids.contains(&id) {
                self.ids.push(id);
            }
        }
        for container in later.containers {
            if !self.containers.contains(&container) {
                self.containers.push(container);
            }
        }
        self
    }
}

/// The folders an edit of `ids` touched (fix-all 2, item 12): where each item is now, and each folder a move of it left
/// (read from the change log after `since`, the tip taken before the edit wrote), each once, the top level included. The
/// parents the log names are only those a writer knew (`StateDb::fp_signal_parents`).
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
pub(crate) fn containers_of(db: &crate::state_db::StateDb, ids: &[String], since: i64) -> Vec<Container> {
    let parents = db.fp_signal_parents(ids, since).unwrap_or_default();
    let mut containers: Vec<Container> = Vec::new();
    for parent in &parents {
        let container = Container::of_parent(parent.as_deref());
        if !containers.contains(&container) {
            containers.push(container);
        }
    }
    containers
}

/// `call` until the gate is free, at most `most` times: a busy gate is another bridge call in flight, which ends in
/// seconds.
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
fn until_not_busy<T>(most: usize, mut call: impl FnMut() -> Result<T, FpError>) -> Result<T, FpError> {
    let mut tries = 1;
    loop {
        match call() {
            Err(error) if is_gate_busy(&error) && tries < most => {
                tries += 1;
                #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
                std::thread::sleep(BUSY_PAUSE);
            }
            answer => return answer,
        }
    }
}

/// Tells the port what `tell` names, once: the working set, then each folder. A working set that could not be told is
/// owed to the next tick, so a busy gate or a failed call never leaves an edit unsaid. One line of numbers, on stderr
/// and in the log file, says it was done (never a name).
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
fn send(tell: &FinderTell) {
    let working_set = !tell.working_set || until_not_busy(WORKING_SET_TRIES, signal_working_set).is_ok();
    if !working_set {
        crate::runner::owe_working_set_signal(&tell.ids);
    }
    let mut containers = 0usize;
    for container in tell.containers.iter().take(MAX_CONTAINERS) {
        // Best effort: a system that honours only the working set refuses these, and that is no failure.
        let _ = until_not_busy(CONTAINER_TRIES, || signal_container(container));
        containers += 1;
    }
    // The line is an edit's (the tick's own signal says nothing here): a Finder that shows a change late can be read
    // from it, the folders asked and whether the working set was told.
    if tell.working_set {
        eprintln!(
            "signalled Finder: containers={containers} working_set={}",
            if working_set { "yes" } else { "no" }
        );
        tracing::info!(containers, working_set, "signalled Finder");
    }
}

/// Fix-all 2, item 12: tell Finder now, not at the runner's next tick. An edit of the Files window (a move, a rename, a
/// new folder or file, a copy, an upload, a trash, a restore) has written its row and logged its change before this is
/// called, so the extension's next read of the change log has it. Never waits on the bridge: a Mac sends from a thread of
/// its own that coalesces what comes in while a call is out; a test build sends here, on the caller's thread, and only
/// to the port that thread was given ([`with_port`]): a test that opts in sees it, no other test's count moves. Nothing
/// off a Mac.
#[cfg_attr(
    not(any(target_os = "macos", test, feature = "test-support")),
    allow(unused_variables)
)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
pub(crate) fn tell_finder(tell: FinderTell) {
    #[cfg(any(test, feature = "test-support"))]
    if TEST_PORT.with(|port| port.borrow().is_some()) {
        send(&tell);
    }
    #[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
    signaller().push(tell);
}

/// Tells Finder that what is kept changed: the change rows are written. `containers`: the folder the change was made in.
/// The ids are not carried (a kept folder may hold thousands): a signal that could not be sent is owed without them.
#[cfg(any(target_os = "macos", test, feature = "test-support"))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))] // only a Mac tells Finder (and the tests, as one does)
pub(crate) fn tell_finder_of_kept(containers: Vec<Container>) {
    tell_finder(FinderTell {
        working_set: true,
        ids: vec![crate::runner::OWED_SIGNAL_UNKNOWN_ID.to_string()],
        containers,
    });
}

/// The one thread that tells Finder: what is asked while it is busy is merged and sent when it is free.
#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
struct Signaller {
    pending: Mutex<Option<FinderTell>>,
    wake: std::sync::Condvar,
}

#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
impl Signaller {
    fn push(&self, tell: FinderTell) {
        let mut pending = self.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *pending = Some(match pending.take() {
            Some(earlier) => earlier.merged(tell),
            None => tell,
        });
        self.wake.notify_one();
    }
}

#[cfg(all(target_os = "macos", not(any(test, feature = "test-support"))))]
fn signaller() -> &'static Arc<Signaller> {
    static SIGNALLER: std::sync::OnceLock<Arc<Signaller>> = std::sync::OnceLock::new();
    SIGNALLER.get_or_init(|| {
        let signaller = Arc::new(Signaller {
            pending: Mutex::new(None),
            wake: std::sync::Condvar::new(),
        });
        let worker = signaller.clone();
        let started = std::thread::Builder::new()
            .name("beebeeb-tell-finder".into())
            .spawn(move || {
                loop {
                    let tell = {
                        let mut pending = worker.pending.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        loop {
                            match pending.take() {
                                Some(tell) => break tell,
                                None => {
                                    pending = worker
                                        .wake
                                        .wait(pending)
                                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                                }
                            }
                        }
                    };
                    send(&tell);
                }
            });
        if started.is_err() {
            tracing::warn!("the thread that tells Finder did not start; the next tick tells it");
        }
        signaller
    })
}

/// Dm-72: whether a file's copy on this computer is Finder's (the File Provider's materialised item), not a file
/// in the engine's own folder: a Mac. A test build says so only inside [`with_finder_copies`], so the suites read
/// the same on every OS.
pub(crate) fn local_copies_are_finders() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        FINDER_COPIES_FOR_TEST.with(|on| on.get())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        cfg!(target_os = "macos")
    }
}

/// Dm-72: [`FileProviderPort::with_finder_copy`] through the installed port. No port installed: `false`.
pub(crate) fn with_finder_copy(item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        return port.with_finder_copy(item_id, read);
    }
    let port = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    port.is_some_and(|port| port.with_finder_copy(item_id, read))
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static FINDER_COPIES_FOR_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A Mac's File Provider for a test: Finder's copies by item id, and a count of the working-set signals.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct FinderCopiesPort {
    copies: Mutex<std::collections::HashMap<String, std::path::PathBuf>>,
    signals: std::sync::atomic::AtomicUsize,
    requested: Mutex<Vec<String>>,
    containers: Mutex<Vec<Container>>,
    here: Mutex<Option<Vec<String>>>,
}

#[cfg(any(test, feature = "test-support"))]
impl FinderCopiesPort {
    /// The shell knows Finder's state: it holds the bytes of exactly these.
    pub fn holds_only(&self, item_ids: &[&str]) {
        let ids = item_ids.iter().map(|id| id.to_string()).collect();
        *self.here.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ids);
    }

    /// Finder holds `item_id` at `path` (a file with or without its bytes).
    pub fn put(&self, item_id: &str, path: &std::path::Path) {
        let mut copies = self.copies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        copies.insert(item_id.to_string(), path.to_path_buf());
    }

    pub fn signals(&self) -> usize {
        self.signals.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The folders whose listings were signalled, in order (fix-all 2, item 12).
    pub fn containers(&self) -> Vec<Container> {
        self.containers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The item ids asked to be downloaded into Finder, in order.
    pub fn requested(&self) -> Vec<String> {
        self.requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FileProviderPort for FinderCopiesPort {
    fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError> {
        self.signals.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(WorkingSetSignalOutcome::Delivered)
    }

    fn signal_container(&self, container: &Container) -> Result<(), FpError> {
        self.containers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(container.clone());
        Ok(())
    }

    fn with_finder_copy(&self, item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
        let copies = self.copies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(path) = copies.get(item_id).cloned() else {
            return false;
        };
        drop(copies);
        read(&path);
        true
    }

    fn copies_are_here(&self, item_ids: &[String]) -> Option<bool> {
        let here = self.here.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        here.as_ref().map(|here| item_ids.iter().all(|id| here.contains(id)))
    }

    fn request_download(&self, item_id: &str) -> bool {
        self.requested
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(item_id.to_string());
        true
    }
}

/// Run `f` as on a Mac (tests only): this thread's File Provider is `port`, and a file's copy on this computer is
/// the one Finder holds there.
#[cfg(any(test, feature = "test-support"))]
pub fn with_finder_copies<T>(port: Arc<FinderCopiesPort>, f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FINDER_COPIES_FOR_TEST.with(|on| on.set(self.0));
        }
    }
    let _restore = Restore(FINDER_COPIES_FOR_TEST.with(|on| on.replace(true)));
    with_port(port, f)
}

/// A port whose gate is always busy and that counts how often it was asked (tests only).
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct BusyGatePort {
    asked: std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "test-support"))]
impl BusyGatePort {
    pub fn asked(&self) -> usize {
        self.asked.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(any(test, feature = "test-support"))]
impl FileProviderPort for BusyGatePort {
    fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(FpError::app(
            app_code::OP_TIMEOUT,
            "an earlier File Provider call has not returned",
        ))
    }

    fn signal_container(&self, _container: &Container) -> Result<(), FpError> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(FpError::app(
            app_code::OP_TIMEOUT,
            "an earlier File Provider call has not returned",
        ))
    }
}

/// Run `f` with this thread's signals going to `port` (tests only), as if the shell had installed it.
#[cfg(any(test, feature = "test-support"))]
pub fn with_port<T>(port: Arc<dyn FileProviderPort>, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Arc<dyn FileProviderPort>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let earlier = self.0.take();
            TEST_PORT.with(|slot| *slot.borrow_mut() = earlier);
        }
    }
    let _restore = Restore(TEST_PORT.with(|slot| slot.borrow_mut().replace(port)));
    f()
}

/// Run `f` with the bridge gate busy, as if a bridge call were in flight (tests only): every signal `f` makes
/// meets a busy gate, and no bridge call is made.
#[cfg(any(test, feature = "test-support"))]
pub fn with_busy_gate<T>(f: impl FnOnce() -> T) -> T {
    with_port(Arc::new(BusyGatePort::default()), f)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Answers(Result<WorkingSetSignalOutcome, FpError>);

    impl FileProviderPort for Answers {
        fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError> {
            self.0.clone()
        }
    }

    #[test]
    fn a_batch_that_changed_items_asks_for_a_signal_and_an_empty_one_does_not() {
        assert!(should_signal_working_set(&["f-1".to_string()]));
        assert!(!should_signal_working_set(&[]));
    }

    #[test]
    fn only_the_gates_own_timeout_is_busy() {
        assert!(is_gate_busy(&FpError::app(app_code::OP_TIMEOUT, "busy")));
        assert!(!is_gate_busy(&FpError::app(app_code::UNEXPECTED_BRIDGE_RETURN, "x")));
        // The same code in another domain is the OS failing, not the gate.
        assert!(!is_gate_busy(&FpError::new(
            crate::finder_setup::error::BRIDGE_DOMAIN,
            app_code::OP_TIMEOUT,
            "x"
        )));
    }

    #[test]
    fn a_signal_goes_to_the_port_and_its_answer_comes_back_unchanged() {
        let busy = Arc::new(BusyGatePort::default());
        let error = with_port(busy.clone(), signal_working_set).expect_err("the busy port refuses");
        assert!(is_gate_busy(&error));
        assert_eq!(busy.asked(), 1);
        assert_eq!(
            with_port(
                Arc::new(Answers(Ok(WorkingSetSignalOutcome::Delivered))),
                signal_working_set
            ),
            Ok(WorkingSetSignalOutcome::Delivered)
        );
        let os_failure = FpError::app(
            app_code::UNEXPECTED_BRIDGE_RETURN,
            "beebeeb_fp_signal_working_set returned 7",
        );
        let answered = with_port(Arc::new(Answers(Err(os_failure.clone()))), signal_working_set).expect_err("fails");
        assert_eq!(answered, os_failure);
        assert!(!is_gate_busy(&answered));
    }

    #[test]
    fn a_container_is_named_by_the_parent_column_or_the_file_providers_own_name_for_it() {
        assert_eq!(Container::of_parent(None), Container::Top);
        assert_eq!(
            Container::of_parent(Some("NSFileProviderRootContainerItemIdentifier")),
            Container::Top
        );
        assert_eq!(Container::of_parent(Some("__fp_root__")), Container::Top);
        assert_eq!(
            Container::of_parent(Some("NSFileProviderTrashContainerItemIdentifier")),
            Container::Trash
        );
        assert_eq!(Container::of_parent(Some("trashContainer")), Container::Trash);
        assert_eq!(
            Container::of_parent(Some("folder-1")),
            Container::Folder("folder-1".into())
        );
    }

    /// An edit tells the working set once and each folder it names, in order, never one folder twice.
    #[test]
    fn an_edit_tells_the_working_set_once_and_each_of_its_folders() {
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || {
            tell_finder(FinderTell {
                working_set: true,
                ids: vec!["f-1".into()],
                containers: vec![Container::Top, Container::Folder("docs".into())],
            });
        });
        assert_eq!(port.signals(), 1);
        assert_eq!(
            port.containers(),
            vec![Container::Top, Container::Folder("docs".into())]
        );
    }

    /// A tick's own signal went out already: it asks for the folders only.
    #[test]
    fn a_tell_without_the_working_set_signals_the_folders_alone() {
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || {
            tell_finder(FinderTell {
                working_set: false,
                ids: Vec::new(),
                containers: vec![Container::Top],
            });
        });
        assert_eq!(port.signals(), 0);
        assert_eq!(port.containers(), vec![Container::Top]);
    }

    /// A big batch is the working set's: at most [`MAX_CONTAINERS`] folders are named.
    #[test]
    fn one_tell_names_at_most_a_handful_of_folders() {
        let port = Arc::new(FinderCopiesPort::default());
        with_port(port.clone(), || {
            tell_finder(FinderTell {
                working_set: true,
                ids: Vec::new(),
                containers: (0..MAX_CONTAINERS + 5)
                    .map(|n| Container::Folder(format!("f-{n}")))
                    .collect(),
            });
        });
        assert_eq!(port.containers().len(), MAX_CONTAINERS);
    }

    /// A busy gate is another bridge call in flight: each signal asks a few times before it gives up (the working set's
    /// ids, none here, are then owed to the next tick).
    #[test]
    fn a_busy_gate_is_asked_again_a_few_times() {
        let busy = Arc::new(BusyGatePort::default());
        with_port(busy.clone(), || {
            tell_finder(FinderTell {
                working_set: true,
                ids: Vec::new(),
                containers: vec![Container::Top],
            });
        });
        assert_eq!(
            busy.asked(),
            WORKING_SET_TRIES + CONTAINER_TRIES,
            "the working set, then the one folder, each asked again while the gate is busy"
        );
    }

    /// No test port on this thread: nothing is asked of anyone (a test that does not opt in moves no other test's count).
    #[test]
    fn without_a_test_port_a_tell_asks_nothing() {
        tell_finder(FinderTell {
            working_set: true,
            ids: vec!["f-1".into()],
            containers: vec![Container::Top],
        });
    }

    /// What comes in while a call is out is sent as one: first-seen order, no duplicates.
    #[test]
    fn what_is_asked_while_a_call_is_out_is_sent_as_one() {
        let first = FinderTell {
            working_set: false,
            ids: vec!["a".into()],
            containers: vec![Container::Top],
        };
        let second = FinderTell {
            working_set: true,
            ids: vec!["b".into(), "a".into()],
            containers: vec![Container::Folder("x".into()), Container::Top],
        };
        let merged = first.merged(second);
        assert!(merged.working_set);
        assert_eq!(merged.ids, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(merged.containers, vec![Container::Top, Container::Folder("x".into())]);
    }

    #[test]
    fn a_nested_port_is_undone_when_its_scope_ends() {
        let outer = Arc::new(BusyGatePort::default());
        with_port(outer.clone(), || {
            with_port(Arc::new(Answers(Ok(WorkingSetSignalOutcome::Delivered))), || {
                assert!(signal_working_set().is_ok());
            });
            assert!(signal_working_set().is_err());
        });
        assert_eq!(outer.asked(), 1);
    }
}
