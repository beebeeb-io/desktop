//! What the engine asks of the macOS File Provider bridge: one working-set signal, through the shell's bridge gate.
//!
//! The bridge (the Objective-C shim, its one-per-process gate) stays in the shell; the engine names it only through
//! [`FileProviderPort`]. The host hands its port over when the runner starts ([`install_from`]); the runner's
//! signal path calls [`signal_working_set`]. Must not: queue, retry or decide what is owed (the runner's
//! `OwedWorkingSetSignal` does), or name the bridge.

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

/// The shell's File Provider bridge, as far as the engine uses it.
pub trait FileProviderPort: Send + Sync + 'static {
    /// Signal the replica's working set, through the one bridge gate. A busy gate answers at once with the error
    /// [`is_gate_busy`] recognises; any other error is the OS failing. Never blocks on a gate another call holds.
    fn signal_working_set(&self) -> Result<WorkingSetSignalOutcome, FpError>;

    /// Dm-72: Finder's own copy of the item `item_id` (the system's place for it in the File Provider domain).
    /// `read` is called once with its path, and only for the length of that call may the app read there (the
    /// security scope of the URL the system returned is held around it). `false`: the system named no place (the
    /// item is not in Finder, the gate was busy, the call failed) and `read` was not called. The path may be a
    /// file without its bytes (online only): the caller asks its attributes before it opens it.
    fn with_finder_copy(&self, item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
        let _ = (item_id, read);
        false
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
    #[cfg(any(test, feature = "test-support"))]
    if let Some(port) = TEST_PORT.with(|port| port.borrow().clone()) {
        port.request_download(item_id);
        return;
    }
    let Some(port) = PORT.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() else {
        return;
    };
    let id = item_id.to_string();
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = std::thread::Builder::new()
        .name("beebeeb-keep-open".into())
        .spawn(move || {
            port.request_download(&id);
        });
    #[cfg(any(test, feature = "test-support"))]
    port.request_download(&id);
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

/// The runner starts: take the host's port. A host without one (a platform with no File Provider) leaves the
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
}

#[cfg(any(test, feature = "test-support"))]
impl FinderCopiesPort {
    /// Finder holds `item_id` at `path` (a file with or without its bytes).
    pub fn put(&self, item_id: &str, path: &std::path::Path) {
        let mut copies = self.copies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        copies.insert(item_id.to_string(), path.to_path_buf());
    }

    pub fn signals(&self) -> usize {
        self.signals.load(std::sync::atomic::Ordering::SeqCst)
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

    fn with_finder_copy(&self, item_id: &str, read: &mut dyn FnMut(&std::path::Path)) -> bool {
        let copies = self.copies.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(path) = copies.get(item_id).cloned() else {
            return false;
        };
        drop(copies);
        read(&path);
        true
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
