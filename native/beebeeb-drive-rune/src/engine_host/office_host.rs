//! The app's side of the Office helper: one confined renderer per open document, every answer checked before use,
//! killed on close, lock and sign-out.
//!
//! An Office file is parsed by a separate program, the helper (`beebeeb-office-render`), never by this process,
//! which holds the keys. The helper starts confined (`beebeeb_office_sandbox`: no network, no files, no child
//! process, gone with this process) and talks over two pipes in frames (`beebeeb_office_protocol`). The document's
//! bytes and every rendered page travel in unnamed shared sections this side makes and grants.
//!
//! What this file holds to:
//! - **The window never waits.** [`OfficeHost::open`], [`OfficeHost::poll`], the `request_*` calls, `cancel`,
//!   `retry` and `close` return at once. One worker thread per document starts the helper, sends the requests,
//!   reads the answers (a reader thread per helper feeds them into the worker's one channel, beside the window's
//!   commands) and keeps the timers; a writer thread per helper puts frames on its pipe, so a helper that stops
//!   reading cannot hold the worker.
//! - **Every answer is untrusted.** Each one is decoded, must carry the id of the OLDEST request out (the helper
//!   answers one request at a time, in order), must be the kind of answer that request takes, and passes the
//!   protocol's check (`check::check_opened`, `check_sheets`, `check_rendered`, `check_outline`, `check_cells`)
//!   before anything of it is used. Anything else kills the helper: "Renderer stopped". A reason is kept only as a
//!   variant of [`Stop`], never the helper's bytes.
//! - **Sizes come from the protocol only.** A page's pixel size is `check::asked_size` at the caller's `scale`
//!   (`check::render_scale(zoom, dpi)`, one `f32`): that size makes the section, and that same `scale` goes on the
//!   wire. At most [`MAX_IN_FLIGHT`] renders are out; the rest wait here, in order.
//! - **Timers.** The first answer to `Open` within 30 s of the start request; after that the oldest request out
//!   within 15 s of becoming the oldest. A miss kills the helper.
//! - **Try again** starts one new helper, once per open.
//! - **Close, lock, sign-out, drop** kill the helper through a handle shared with the worker (a helper whose start
//!   returns after the close is killed at once), wipe every answer not yet taken, and the worker drops the document's
//!   section and every page's section within one turn of its loop.
//!
//! Plaintext: the document's bytes are in the caller's `Zeroizing` buffer (moved in, wiped once copied), in the
//! document's section (the sandbox zeroes a section when it is dropped) and in the helper. Pixels, outline text, cell
//! text and sheet names in events and states are plaintext too: wiped here when nobody took them. Nothing of it is
//! written to a file, a log or an error.
//!
//! This file is included by the window proof `native/beebeeb-office-page` as well (`#[path]`, with its submodules): it
//! uses only `std`, `zeroize`, the two Office crates and (for the crash-report exclusion on Windows) `windows-sys`; no
//! item of the app (`crate::`), no `rune`, no engine and no log call.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use beebeeb_engine::app::office_scratch::ScratchStore;
use beebeeb_office_protocol::check;
use beebeeb_office_protocol::frame::FrameError;
use beebeeb_office_protocol::office::{self, Message};
use beebeeb_office_sandbox as sandbox;
use zeroize::{Zeroize, Zeroizing};

pub use beebeeb_office_protocol::office::{
    Anchor, CellData, CellRange, DocKind, DroppedPart, EditKind, EditOp, Edited, HitMode, OutlineEntry, PageSize,
    Purpose, Rect, SheetInfo, Template,
};
pub use worker::edit::EditEvent;
// Re-exported for the window; the window proof (`beebeeb-office-page`) compiles this file alone and names none of them.
#[allow(unused_imports)]
pub use worker::edit::{EditFailure, EditRefused, can_change};
#[allow(unused_imports)]
pub use worker::restart::{READ_ONLY_WORDS, RESTORED_WORDS};
pub(crate) use worker::edit::Mode;
pub(crate) use worker::restart::Cadence;

// Windows Error Reporting keeps no copy of the helper's memory (the lead's answer 4, 2026-11-15 19:03).
#[path = "office_host/crash_reports.rs"]
mod crash_reports;
// The worker thread of one open document.
#[path = "office_host/worker.rs"]
mod worker;

/// Test hook: how many times the crash-report exclusion was written in this process.
pub(crate) fn crash_report_writes() -> usize {
    crash_reports::writes()
}

/// The helper's file name, beside the app's own executable.
#[cfg(windows)]
pub const HELPER_EXE: &str = "beebeeb-office-render.exe";
/// The helper's file name, beside the app's own executable.
#[cfg(not(windows))]
pub const HELPER_EXE: &str = "beebeeb-office-render";

/// Render requests out at once (the visible pages and one screen each way); more wait here, in order.
pub const MAX_IN_FLIGHT: usize = 6;

/// The Office engine's raster side: no page is asked whose whole size is beyond it on either side, whatever the
/// region (a tile of a larger page is still that page's raster in the engine).
pub const MAX_PAGE_SIDE_PX: u32 = 16_000;

/// The most cells one [`OfficeHost::request_cells`] asks for (a visible range is far smaller); a larger range is not
/// asked at all.
pub const MAX_ASKED_CELLS: u64 = 65_536;

/// One asked range and the halves asked after `RangeTooLarge`: at most this many of its requests out at once. One
/// more, and the helper is stopped (`Stop::Protocol`).
pub const MAX_SPLIT_OUTSTANDING: u32 = 64;

/// One asked range: at most this many halves asked in all. One more, and the helper is stopped.
pub const MAX_SPLIT_REQUESTS: u32 = 1_024;

/// One asked range: from the window's ask to the last answer of its halves. Past it, the helper is stopped.
pub const SPLIT_BUDGET: Duration = Duration::from_secs(30);

/// One outline: from `Outline { from: 0 }` to its last page. Past it, the helper is stopped.
pub const OUTLINE_BUDGET: Duration = Duration::from_secs(60);

/// Charts and pictures a document's host remembers from checked cells, to be asked by [`OfficeHost::request_anchor`].
/// Past it, a new one is not remembered (and cannot be asked) until another helper starts: a helper cannot grow this
/// without end by naming new ones in every answer.
pub const MAX_KNOWN_ANCHORS: usize = 4_096;

/// Open handles a helper may hold beyond its count right after its start and one per request out
/// ([`MAX_IN_FLIGHT`]). A helper that keeps the sections it was handed is over it soon, and is stopped.
pub const HANDLE_SLACK: u32 = 16;

/// Called by the worker after it queued an event: the window then polls.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// The helper beside the app's executable, when that file exists. On a Mac it is the app's XPC service instead
/// (`Contents/XPCServices/<app id>.office-render.xpc`): the system starts that in a sandbox of its own, where a child
/// of the app would inherit the app's. A dev build run outside a bundle keeps the helper beside its executable.
pub fn helper_exe() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    #[cfg(target_os = "macos")]
    if let Some(path) = mac_service_helper(&exe) {
        return Some(path);
    }
    let path = exe.with_file_name(HELPER_EXE);
    path.is_file().then_some(path)
}

/// The executable of the Office helper's XPC service in the bundle `exe` runs from: exactly one
/// `*.office-render.xpc` under `Contents/XPCServices`, with the helper inside it. `None` outside a bundle, or when
/// there is none or more than one.
#[cfg(target_os = "macos")]
fn mac_service_helper(exe: &std::path::Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let services = macos.parent()?.join("XPCServices");
    let mut found = std::fs::read_dir(services)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let path = entry.path().join("Contents/MacOS").join(HELPER_EXE);
            (name.to_str()?.ends_with(".office-render.xpc") && path.is_file()).then_some(path)
        });
    let path = found.next()?;
    if found.next().is_some() {
        tracing::warn!("office helper: more than one service found; none is used");
        return None;
    }
    tracing::info!("office helper: the service is used");
    log_service_lines();
    Some(path)
}

/// Dm-84: the sandbox's lines about the service (how long its start took, the check that refused it, "office helper:
/// confined (app sandbox, 19/19 checks)") go to the app's own log too, not only to the system log. Set once.
#[cfg(target_os = "macos")]
fn log_service_lines() {
    use std::ffi::{CStr, c_char};
    unsafe extern "C" {
        /// The sandbox crate's macOS module (`macos_xpc.rs`), exported by name.
        fn beebeeb_office_sandbox_set_note_hook(hook: extern "C" fn(*const c_char));
    }
    /// One line of the sandbox: fixed text and numbers, never a path or a byte of a document.
    extern "C" fn note(line: *const c_char) {
        if line.is_null() {
            return;
        }
        // SAFETY: the sandbox hands a terminated string that lives for this call.
        let line = unsafe { CStr::from_ptr(line) }.to_string_lossy();
        tracing::info!("{line}");
    }
    static SET: std::sync::Once = std::sync::Once::new();
    // SAFETY: the function takes a plain function pointer and keeps it for the process.
    SET.call_once(|| unsafe { beebeeb_office_sandbox_set_note_hook(note) });
}

#[cfg(all(test, target_os = "macos"))]
mod mac_service_helper_tests {
    use super::*;

    /// The service's executable is found in a bundle laid out as bundle-app.sh lays it out, and only there.
    #[test]
    fn the_helper_is_the_bundles_one_office_render_service() {
        let dir = std::env::temp_dir().join(format!("dm82-lookup-{}", std::process::id()));
        let app = dir.join("Beebeeb.app/Contents");
        let exe = app.join("MacOS/beebeeb-drive");
        let helper = app
            .join("XPCServices/io.beebeeb.app.office-render.xpc/Contents/MacOS")
            .join(HELPER_EXE);
        std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        assert_eq!(mac_service_helper(&exe), None, "no executable in the service yet");
        std::fs::write(&helper, b"").unwrap();
        assert_eq!(mac_service_helper(&exe), Some(helper.clone()));
        assert_eq!(
            mac_service_helper(&dir.join("beebeeb-drive")),
            None,
            "not inside a bundle"
        );
        let other = app.join("XPCServices/io.beebeeb.app.test.office-render.xpc/Contents/MacOS");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(HELPER_EXE), b"").unwrap();
        assert_eq!(mac_service_helper(&exe), None, "two services: neither is taken");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

/// Every host of this process.
static PROCESS: Registry = Registry::new();

/// Ends every live helper of the process: the hook for a lock and a sign-out.
pub fn kill_all(why: CloseWhy) {
    kill_all_in(&PROCESS, why);
}

/// How long a lock waits, in all, for the open editors' unsaved work to be sealed. One bound for every document: the
/// lock itself is never held longer, and what is not sealed by then is not kept.
pub const LOCK_FLUSH_BUDGET: Duration = Duration::from_millis(1_500);

/// What the engine's session end calls (`office_session_end`): a closed vault (the key leaves memory) seals every open
/// editor's unsaved work within [`LOCK_FLUSH_BUDGET`] (the shell then ends the helpers: `end_session`); a LOCK OF THE
/// SCREEN seals the same work and keeps the helpers (the key stays in memory, and so does the document: the lock covers
/// the window and does not close what is open in it, item 7b; the helper is stamped for the session again when the same
/// lock opens); a sign-out ends every helper first (no snapshot lands after the wipe that follows). The quit's flush
/// (`shell::host`) is the first of these and ends nothing: a quit that is cancelled goes on with its documents.
pub fn on_session_end(ending: beebeeb_engine::app::office_session_end::SessionEnding) {
    use beebeeb_engine::app::office_session_end::SessionEnding;
    match ending {
        SessionEnding::Lock => flush_all_in(&PROCESS, LOCK_FLUSH_BUDGET),
        // The lock already shows: ask now (never waits), wait for the seal in the background; nothing is closed.
        SessionEnding::ScreenLock => {
            let run = screen_lock_begin_in(&PROCESS, LOCK_FLUSH_BUDGET);
            // A thread that cannot start drops `run`: nothing is waited for (the seal was asked for and may still land).
            let _ = std::thread::Builder::new()
                .name("office-screen-lock-flush".into())
                .spawn(move || run.finish());
        }
        SessionEnding::SignOut => kill_all(CloseWhy::SignedOut),
    }
}

/// The edits sent to an editor so far, of every host of the process: two reads that agree say nothing was typed between.
static EDITS_SENT: AtomicU64 = AtomicU64::new(0);

pub fn edits_sent() -> u64 {
    EDITS_SENT.load(Ordering::SeqCst)
}

/// How many live editors of the process hold edits that no save has landed: what a sign-out asks about.
pub fn unsaved_count() -> usize {
    unsaved_count_in(&PROCESS)
}

/// A screen lock's seal is still under way ([`on_session_end`]).
pub fn screen_flush_running() -> bool {
    lock(&PROCESS.screen).running > 0
}

pub(crate) fn unsaved_count_in(registry: &Registry) -> usize {
    lock(&registry.hosts)
        .iter()
        .filter_map(Weak::upgrade)
        .filter(|shared| lock(&shared.inner).closed.is_none() && shared.unsaved.load(Ordering::SeqCst))
        .count()
}

/// Every live editing host of `registry` seals its unsaved work (all asked at once, one deadline for all).
pub(crate) fn flush_all_in(registry: &Registry, budget: Duration) {
    let deadline = Instant::now() + budget;
    let live: Vec<Arc<Shared>> = lock(&registry.hosts).iter().filter_map(Weak::upgrade).collect();
    let asked: Vec<&Arc<Shared>> = live.iter().filter(|shared| shared.flush_begin(deadline)).collect();
    for shared in asked {
        shared.flush_wait(deadline);
    }
}

/// A screen lock's flush: every live editing host was asked to seal its unsaved work ([`screen_lock_begin_in`]); the
/// wait is [`ScreenLockFlush::finish`]. The helpers stay: only an end of the session that the shell asked for during
/// the flush (a sign-out, another account) closes them, when the flush is over.
pub(crate) struct ScreenLockFlush {
    registry: &'static Registry,
    open_at_lock: Vec<Arc<Shared>>,
    asked: Vec<Arc<Shared>>,
    deadline: Instant,
}

/// Ask every live editing host of `registry` to seal now, and return at once. Hosts opened after this call are not
/// this lock's: they are neither waited for nor closed by it.
pub(crate) fn screen_lock_begin_in(registry: &'static Registry, budget: Duration) -> ScreenLockFlush {
    let deadline = Instant::now() + budget;
    // Counted before the first ask, so a close the shell asks for from now on waits.
    lock(&registry.screen).running += 1;
    let open_at_lock: Vec<Arc<Shared>> = lock(&registry.hosts).iter().filter_map(Weak::upgrade).collect();
    let asked = open_at_lock.iter().filter(|shared| shared.flush_begin(deadline)).cloned().collect();
    ScreenLockFlush {
        registry,
        open_at_lock,
        asked,
        deadline,
    }
}

impl ScreenLockFlush {
    /// Wait (one deadline for all) for the answers, then close the helpers.
    pub(crate) fn finish(self) {
        for shared in &self.asked {
            shared.flush_wait(self.deadline);
        }
    }
}

impl Drop for ScreenLockFlush {
    /// Whatever the way out: the flush ends. The helpers that were open at the lock stay open (the lock covers the
    /// document, it does not close it) unless the shell asked for the end of the session while the flush ran: that end
    /// waited for this one, and its reason closes them now.
    fn drop(&mut self) {
        let why = {
            let mut state = lock(&self.registry.screen);
            state.running = state.running.saturating_sub(1);
            if state.running > 0 { None } else { state.deferred.take() }
        };
        for shared in &self.asked {
            shared.flush_end(self.deadline);
        }
        // The session ended meanwhile: every helper of the process goes (one opened after this lock too).
        if let Some(why) = why {
            kill_all_in(self.registry, why);
        }
    }
}

/// The shell's session end (a lock, a sign-out, another account): every helper of the process is killed and what
/// it rendered is wiped. While a screen lock's flush is under way the close waits for it (it is the flush's last step).
pub fn end_session(locked: bool) {
    end_session_in(&PROCESS, if locked { CloseWhy::Locked } else { CloseWhy::SignedOut });
}

pub(crate) fn end_session_in(registry: &Registry, why: CloseWhy) {
    {
        let mut state = lock(&registry.screen);
        if state.running > 0 {
            state.deferred.get_or_insert(why);
            return;
        }
    }
    kill_all_in(registry, why);
}

/// The first wait before a draft that was not kept is tried again while the account has no plan; it doubles up to
/// [`SEAL_AGAIN_MOST`].
const SEAL_AGAIN: Duration = Duration::from_secs(2);
const SEAL_AGAIN_MOST: Duration = Duration::from_secs(60);

/// Moves when the account has no plan any more and when that ends: the seals of an earlier time stop.
static WITHOUT_PLAN: AtomicU64 = AtomicU64::new(0);

/// The account has no plan, and is still signed in: every editor stays open with what is typed in it, and seals it now, as
/// at a lock. Never waits. What the disk did not take is tried again until it is kept, the plan is there or the session
/// ends. A document that is only shown closes.
pub fn keep_without_plan() {
    let turn = WITHOUT_PLAN.fetch_add(1, Ordering::SeqCst) + 1;
    keep_without_plan_in(&PROCESS, LOCK_FLUSH_BUDGET, SEAL_AGAIN, move || {
        WITHOUT_PLAN.load(Ordering::SeqCst) == turn
    });
}

/// The account has a plan again, or its session moved on: [`keep_without_plan`] is over.
pub fn without_plan_ended() {
    WITHOUT_PLAN.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn keep_without_plan_in(
    registry: &'static Registry,
    budget: Duration,
    again: Duration,
    stands: impl Fn() -> bool + Send + 'static,
) {
    let live = move || -> Vec<Arc<Shared>> { lock(&registry.hosts).iter().filter_map(Weak::upgrade).collect() };
    for shared in live().iter().filter(|shared| !shared.edits()) {
        shared.close(CloseWhy::SignedOut);
    }
    end_spare();
    let run = screen_lock_begin_in(registry, budget);
    // A thread that cannot start drops `run`: the seal was asked for, and the editors stay open with their text.
    let _ = std::thread::Builder::new()
        .name("office-no-plan-seal".into())
        .spawn(move || {
            run.finish();
            let mut wait = again;
            while stands() && live().iter().any(|shared| shared.unsealed()) {
                std::thread::sleep(wait);
                wait = (wait * 2).min(SEAL_AGAIN_MOST);
                if stands() {
                    screen_lock_begin_in(registry, budget).finish();
                }
            }
        });
}

/// A render request, as [`OfficeHost::request_page`] handed it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestId(u32);

/// What the window shows for an Office file.
#[derive(Clone, Debug, PartialEq)]
pub enum OfficeState {
    /// DW-1563 "Opening…".
    Opening,
    /// DW-1507 (and slides): the checked page count and sizes.
    Pages { pages: u32, sizes: Vec<PageSize> },
    /// DW-1508: the checked sheets; `more` sheets after them have no name here.
    Sheets { sheets: Vec<SheetInfo>, more: u32 },
    /// DW-1556 "No preview for this file here." and Open in another app…
    NoPreview(NoPreview),
    /// DW-1556 with the reason in one line.
    CannotOpen(CannotOpen),
    /// DW-1556 "Renderer stopped", with Try again while `can_retry`.
    Stopped { why: Stop, can_retry: bool },
    /// Nothing is held: the lock screen or the closed view.
    Closed(CloseWhy),
}

/// Why there is no preview here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPreview {
    /// The helper has no preview for this format or this file's variant of it.
    ThisType,
    /// The file is password-protected.
    Password,
    /// This operating system has no sandbox for the helper: it is never started unconfined.
    NoSandbox,
    /// The helper is not installed beside the app.
    NotInstalled,
    /// This Windows is older than the sandbox needs (`SandboxError::NeedsNewerWindows`): "This file can't be shown
    /// until Windows is updated."
    NeedsWindowsUpdate,
}

/// Why the file cannot be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CannotOpen {
    /// Damaged, or not what its kind says.
    Damaged,
    /// Over a limit of the viewer contract.
    TooLarge,
}

/// Why the renderer stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The helper ended on its own (a crash, out of memory).
    Exited,
    /// The helper did not answer in time.
    TimedOut,
    /// The helper said something that failed a check.
    Protocol,
    /// The helper could not do it, or it could not be started.
    Failed,
}

/// Why a host was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseWhy {
    Closed,
    Locked,
    SignedOut,
}

/// What [`OfficeHost::poll`] hands the window. Every payload has passed its check.
pub enum Event {
    /// The state changed: read [`OfficeHost::state`].
    State,
    /// A page (or `region` of it) at `scale`: `w` x `h` RGBA8.
    Page {
        id: RequestId,
        page: u32,
        scale: f32,
        region: Option<Rect>,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        missing_content: bool,
    },
    /// The whole outline, once every page of it arrived.
    Outline(Vec<OutlineEntry>),
    /// The document's counts.
    Stats { words: u32 },
    /// The cells of `range` on `sheet`.
    Cells {
        sheet: u32,
        range: CellRange,
        data: CellData,
    },
    /// Chart or picture `anchor` of `sheet` at `scale`: `w` x `h` RGBA8, exactly the size asked.
    Anchor {
        id: RequestId,
        sheet: u32,
        anchor: u32,
        scale: f32,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        missing_content: bool,
    },
}

/// Pixels and text are document content: lengths only.
impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::State => f.write_str("State"),
            Event::Page {
                id,
                page,
                scale,
                region,
                w,
                h,
                rgba,
                missing_content,
            } => f
                .debug_struct("Page")
                .field("id", id)
                .field("page", page)
                .field("scale", scale)
                .field("region", region)
                .field("w", w)
                .field("h", h)
                .field("rgba_len", &rgba.len())
                .field("missing_content", missing_content)
                .finish(),
            Event::Outline(entries) => f.debug_struct("Outline").field("entries", &entries.len()).finish(),
            Event::Stats { words } => f.debug_struct("Stats").field("words", words).finish(),
            Event::Cells { sheet, range, data } => f
                .debug_struct("Cells")
                .field("sheet", sheet)
                .field("range", range)
                .field("cells", &data.cells.len())
                .field("anchors", &data.anchors.len())
                .finish(),
            Event::Anchor {
                id,
                sheet,
                anchor,
                scale,
                w,
                h,
                rgba,
                missing_content,
            } => f
                .debug_struct("Anchor")
                .field("id", id)
                .field("sheet", sheet)
                .field("anchor", anchor)
                .field("scale", scale)
                .field("w", w)
                .field("h", h)
                .field("rgba_len", &rgba.len())
                .field("missing_content", missing_content)
                .finish(),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// The seam: the sandbox in the app, a fake helper in the tests (`office_host_tests.rs`).
// ---------------------------------------------------------------------------------------------------------------

/// A started helper, as far as the host needs it: end it, name it, count its handles.
pub(crate) trait Helper: Send + Sync + 'static {
    /// Ends the helper now, without asking. Fine on a helper that already ended.
    fn end(&self);
    /// Its process id, where there is one.
    fn process_id(&self) -> Option<u32>;
    /// The handles it holds open, where the system can say ([`HANDLE_SLACK`]).
    fn handle_count(&self) -> Option<u32>;
    /// Its exit code once it has ended (waits a moment for one that is ending), for the log. `None`: still running,
    /// or the system cannot say.
    fn exit_code(&self) -> Option<u32> {
        None
    }
}

/// A started helper and its two pipes.
pub(crate) struct Link<P> {
    pub(crate) helper: P,
    pub(crate) to_helper: Box<dyn Write + Send>,
    pub(crate) from_helper: Box<dyn Read + Send>,
}

/// Makes sections and starts helpers. Production: [`Confined`] (the sandbox). Tests: a fake helper.
pub(crate) trait Starter: Send + 'static {
    type Section: Send + 'static;
    type Process: Helper;
    /// Whether the helper's file is there.
    fn installed(&self) -> bool;
    /// The helper's file name: only [`HELPER_EXE`] is started, and that is the name crash reports leave out.
    fn file_name(&self) -> Option<String>;
    /// Windows Error Reporting keeps no dump of the helper `exe_name`. Asked, and written, before EVERY start: a
    /// value removed during the session is back before the next helper runs. `Err` carries the system's code.
    fn exclude_from_crash_reports(&mut self, exe_name: &str) -> Result<(), u32>;
    /// A shared section of `len` bytes, all zero.
    fn section(&mut self, len: usize) -> Result<Self::Section, sandbox::SandboxError>;
    fn section_len(&self, section: &Self::Section) -> usize;
    /// Fills the document's section, before any helper holds it.
    fn fill(&self, section: &mut Self::Section, bytes: &[u8]);
    /// Copies a page out of `section` into `out` (exactly the section's length). The helper holds a page's section
    /// read-write and may still write it, so this is a raw copy ([`copy_section_out`]), never a shared slice.
    /// `false`: nothing was copied, and the page is not delivered.
    fn copy_out(&self, section: &Self::Section, out: &mut [u8]) -> bool;
    /// Starts one helper. Never an unconfined one in production.
    fn start(&mut self) -> Result<Link<Self::Process>, sandbox::SandboxError>;
    /// Hands `section` to `helper` with exactly `access`.
    fn grant(
        &self,
        helper: &Self::Process,
        section: &Self::Section,
        access: sandbox::Access,
    ) -> Result<sandbox::Granted, sandbox::SandboxError>;
}

/// The production starter: the helper at `helper`, started through the sandbox crate.
pub(crate) struct Confined {
    helper: PathBuf,
}

impl Starter for Confined {
    type Section = sandbox::Section;
    type Process = sandbox::Child;

    fn installed(&self) -> bool {
        self.helper.is_file()
    }

    fn file_name(&self) -> Option<String> {
        self.helper.file_name()?.to_str().map(str::to_owned)
    }

    fn exclude_from_crash_reports(&mut self, exe_name: &str) -> Result<(), u32> {
        crash_reports::exclude(exe_name)
    }

    fn section(&mut self, len: usize) -> Result<sandbox::Section, sandbox::SandboxError> {
        sandbox::Section::new(len)
    }

    fn section_len(&self, section: &sandbox::Section) -> usize {
        section.len()
    }

    fn fill(&self, section: &mut sandbox::Section, bytes: &[u8]) {
        let n = bytes.len().min(section.len());
        section.as_mut_slice()[..n].copy_from_slice(&bytes[..n]);
    }

    fn copy_out(&self, section: &sandbox::Section, out: &mut [u8]) -> bool {
        copy_section_out(section, out)
    }

    fn start(&mut self) -> Result<Link<sandbox::Child>, sandbox::SandboxError> {
        let mut child = sandbox::Sandbox::new(sandbox::Limits::default())?.spawn(&self.helper)?;
        // Right after the spawn the pipes are there; without them `child` is dropped here, which ends it.
        let Some(pipes) = child.take_pipes() else {
            return Err(sandbox::SandboxError::Os {
                step: "take pipes",
                code: 0,
            });
        };
        #[cfg(target_os = "macos")]
        tracing::info!("office helper: priority={}", helper_priority(child.id()));
        Ok(Link {
            helper: child,
            to_helper: Box::new(pipes.to_helper),
            from_helper: Box::new(pipes.from_helper),
        })
    }

    fn grant(
        &self,
        helper: &sandbox::Child,
        section: &sandbox::Section,
        access: sandbox::Access,
    ) -> Result<sandbox::Granted, sandbox::SandboxError> {
        helper.grant(section, access)
    }
}

impl Helper for sandbox::Child {
    fn end(&self) {
        // An error here is a helper that is already gone or cannot be reached; its job ends it with this process.
        let _ = self.kill();
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.id())
    }

    fn handle_count(&self) -> Option<u32> {
        // The inherent call (the trait method has the same name). An error (the process is gone, or the count could
        // not be read) bounds nothing; a helper that is gone is noticed by its pipe.
        sandbox::Child::handle_count(self).ok()
    }

    fn exit_code(&self) -> Option<u32> {
        // A helper whose pipe closed is ending: a short wait sees its code.
        sandbox::Child::wait_timeout(self, Duration::from_millis(200))
            .ok()
            .flatten()
            .map(|status| status.code())
    }
}

/// The sandbox's section, read back by its raw copy.
impl SectionRead for sandbox::Section {
    fn len(&self) -> usize {
        sandbox::Section::len(self)
    }

    fn copy_to(&self, out: &mut [u8]) -> Result<(), sandbox::SandboxError> {
        sandbox::Section::copy_to(self, out)
    }

    fn as_slice(&self) -> &[u8] {
        sandbox::Section::as_slice(self)
    }
}

/// What reading a page's section back needs. The production section is the sandbox's; a test's records which way it
/// was read. `as_slice` is here only so that a wrong read is a visible one.
pub(crate) trait SectionRead {
    fn len(&self) -> usize;
    /// A raw copy of exactly `len()` bytes into `out`, never through a reference to the shared bytes.
    fn copy_to(&self, out: &mut [u8]) -> Result<(), sandbox::SandboxError>;
    /// A shared slice: only for a section no helper holds read-write.
    fn as_slice(&self) -> &[u8];
}

/// Copies a page out of a section its helper holds read-write: by the raw copy only. The grant cannot be taken back,
/// so the helper can still write while this runs, and a shared slice would promise the compiler bytes that do not
/// change. `false` (nothing copied) unless `out` is exactly the section's length and the copy succeeded.
pub(crate) fn copy_section_out<T: SectionRead>(section: &T, out: &mut [u8]) -> bool {
    out.len() == section.len() && section.copy_to(out).is_ok()
}

/// The timers and budgets. Production: the contract's 30 s and 15 s, and [`SPLIT_BUDGET`] and [`OUTLINE_BUDGET`];
/// the tests shorten them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Timeouts {
    /// From the start request to the first answer (to `Open`).
    pub(crate) open: Duration,
    /// For the oldest request out, from when it became the oldest.
    pub(crate) request: Duration,
    /// One asked range and its halves, from the window's ask to the last answer.
    pub(crate) split: Duration,
    /// One outline, from its first request to its last page.
    pub(crate) outline: Duration,
}

impl Timeouts {
    pub(crate) const PRODUCTION: Timeouts = Timeouts {
        open: check::OPEN_TIMEOUT,
        request: check::REQUEST_TIMEOUT,
        split: SPLIT_BUDGET,
        outline: OUTLINE_BUDGET,
    };
}

/// The live hosts [`kill_all`] reaches. The process has one ([`PROCESS`]); each test makes its own, so one test's
/// `kill_all_in` never reaches another test's hosts.
pub(crate) struct Registry {
    hosts: Mutex<Vec<Weak<Shared>>>,
    /// The screen-lock flushes under way, and the close the shell asked for meanwhile.
    screen: Mutex<ScreenFlushState>,
}

/// What a screen lock's background flush and the shell's close of the helpers agree on: the shell's `end_session`
/// (the gate left Ready) must not kill a helper whose snapshot is still being asked for.
#[derive(Default)]
struct ScreenFlushState {
    running: usize,
    deferred: Option<CloseWhy>,
}

impl Registry {
    pub(crate) const fn new() -> Registry {
        Registry {
            hosts: Mutex::new(Vec::new()),
            screen: Mutex::new(ScreenFlushState { running: 0, deferred: None }),
        }
    }

    fn add(&self, shared: &Arc<Shared>) {
        let mut hosts = lock(&self.hosts);
        hosts.retain(|host| host.strong_count() > 0);
        hosts.push(Arc::downgrade(shared));
    }
}

/// Closes every live host of `registry` (each kills its helper and wipes what it held). The handles are collected
/// first, then closed outside the registry's lock.
pub(crate) fn kill_all_in(registry: &Registry, why: CloseWhy) {
    let live: Vec<Arc<Shared>> = lock(&registry.hosts).iter().filter_map(Weak::upgrade).collect();
    for shared in live {
        shared.close(why);
    }
    // Dm-153: the spare service process (macOS) goes with them, and none is started until the next open.
    end_spare();
}

/// The session is Ready (signed in, unlocked) or a lock ended: starts a spare service process now, so the first Office
/// open after it finds one (dm-210). Never blocks. Only on a Mac; nothing elsewhere.
pub fn prepare() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn beebeeb_office_sandbox_prepare(helper_exe: *const std::ffi::c_char);
        }
        let Some(helper) = helper_exe() else { return };
        let Ok(path) = std::ffi::CString::new(helper.as_os_str().as_encoded_bytes()) else {
            return;
        };
        // SAFETY: a terminated string that lives for this call; the sandbox starts the spare on a thread of its own.
        unsafe { beebeeb_office_sandbox_prepare(path.as_ptr()) };
    }
}

/// The helper's scheduling priority (Mach, 0-127: a normal process 31, the app 46), one number in the log per start,
/// so a helper that runs at background priority again (4) shows in the RC log (dm-210). -1 when it cannot be read.
#[cfg(target_os = "macos")]
fn helper_priority(pid: u32) -> i32 {
    /// `struct proc_taskinfo` of <sys/proc_info.h>: 6 u64, then 12 i32 of which the last is the priority.
    #[repr(C)]
    #[derive(Default)]
    struct TaskInfo {
        sizes_and_times: [u64; 6],
        counters: [i32; 11],
        priority: i32,
    }
    unsafe extern "C" {
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut std::ffi::c_void, size: i32) -> i32;
    }
    const PROC_PIDTASKINFO: i32 = 4;
    let mut info = TaskInfo::default();
    let size = std::mem::size_of::<TaskInfo>() as i32;
    // SAFETY: `info` is a valid place of `size` bytes, the layout of `proc_taskinfo`.
    let got = unsafe { proc_pidinfo(pid as i32, PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
    if got == size { info.priority } else { -1 }
}

/// Ends the spare service process the sandbox keeps ready for the next open. Only on a Mac; nothing elsewhere.
fn end_spare() {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn beebeeb_office_sandbox_end_spare();
        }
        // SAFETY: takes nothing; ends the sandbox crate's spare, if any.
        unsafe { beebeeb_office_sandbox_end_spare() };
    }
}

// ---------------------------------------------------------------------------------------------------------------
// What the window's side and the worker share.
// ---------------------------------------------------------------------------------------------------------------

/// One lock for the closed reason, the kill handle, the window's state and the answers not yet taken: a close and
/// the worker's "store the handle" or "queue an answer" never pass each other.
struct Shared {
    inner: Mutex<Inner>,
    /// The worker's channel: the window's commands, and the reader threads' frames.
    commands: Sender<Input>,
    wake: Wake,
    /// Bytes of plaintext wiped because nobody took them (a test hook).
    wiped: AtomicUsize,
    /// Payload bytes of helper frames wiped because nobody handled them (a test hook).
    frames_wiped: AtomicUsize,
    /// The snapshot flush a lock asks for ([`flush_all_in`]): where the worker seals, and when it is done.
    flush: (Mutex<Flush>, Condvar),
    /// Edits are held that no save has landed (the worker's `unsaved`, read by [`unsaved_count`] for a sign-out).
    unsaved: AtomicBool,
    /// The last flush sealed every edit made so far ([`OfficeHost::draft_sealed`]); the next edit clears it.
    sealed: AtomicBool,
    /// Dm-158: the longest side a picture is decoded at (the `max_px` of its `Open`); read when the first message is
    /// built. 0 for a document that is not a picture.
    picture_px: u32,
}

/// What a picture is decoded at unless the caller names a size: the thumbnails' source size.
pub const PICTURE_DEFAULT_PX: u32 = 2048;

/// Where a snapshot the worker takes for a lock is sealed: the file's recovery blob (called on the worker's thread)
/// with the snapshot's bytes and the editor content id they were taken at (`None`: a held copy whose id is unknown).
/// `false`: not sealed.
pub type FlushSink = Arc<dyn Fn(&Zeroizing<Vec<u8>>, Option<u64>) -> bool + Send + Sync>;

#[derive(Default)]
struct Flush {
    sink: Option<FlushSink>,
    /// Until when the worker may seal: the last deadline of the flushes that wait. Cleared when that waiter leaves, so a
    /// late answer seals nothing, and a flush that ends does not stop a later one.
    until: Option<Instant>,
    done: bool,
}

impl Flush {
    /// The waiter of `deadline` leaves.
    fn end(&mut self, deadline: Instant) {
        if self.until == Some(deadline) {
            self.until = None;
        }
    }
}

struct Inner {
    closed: Option<CloseWhy>,
    helper: Option<Arc<dyn Helper>>,
    /// What the window shows. Here, not on the window's side, so that a close from any thread (a lock, a sign-out)
    /// wipes it at once instead of at the window's next poll.
    state: OfficeState,
    outs: VecDeque<Out>,
    /// The editor's answers, moved here by [`OfficeHost::poll`] and taken by [`OfficeHost::poll_edit`].
    edit_events: VecDeque<EditEvent>,
    worker_ended: bool,
    /// A second crash within a minute opened the document read-only: `edit` calls are refused.
    read_only: bool,
    /// The editor's guard refused this file (`EditGuarded`): what an edit here would drop. The document opens in the
    /// viewer instead and `edit` calls are refused. Empty: not guarded.
    guarded: Vec<DroppedPart>,
    /// The charts and pictures of checked cells from the running helper, by (sheet, id): what
    /// [`OfficeHost::request_anchor`] may ask. Emptied when that helper goes, and at a close.
    anchors: HashMap<(u32, u32), Anchor>,
    /// The document's section while the worker waits for a helper's start (the launch lock: Windows' app chooser may
    /// hold it as long as it is open). Here, so that a close drops it at once, not when the start returns.
    parked: Option<Box<dyn std::any::Any + Send>>,
}

/// What the worker queues for the window.
enum Out {
    State(OfficeState),
    Event(Event),
    /// An answer of an editing session (see [`EditEvent`]).
    Edit(EditEvent),
}

impl Shared {
    /// The worker is done with the flush that was asked (sealed, nothing to seal, or it cannot): wakes the waiter.
    fn flush_complete(&self) {
        let (state, wake) = &self.flush;
        lock(state).done = true;
        wake.notify_all();
    }

    /// An editing session: it seals what is typed in it.
    fn edits(&self) -> bool {
        lock(&self.flush.0).sink.is_some()
    }

    /// Holds edits that neither a save nor a draft has, and an editor that can still give them.
    fn unsealed(&self) -> bool {
        self.unsaved.load(Ordering::SeqCst) && !self.sealed.load(Ordering::SeqCst) && {
            let inner = lock(&self.inner);
            inner.closed.is_none() && !inner.worker_ended && !matches!(inner.state, OfficeState::Stopped { .. })
        }
    }

    /// The sink, while a waiter waits.
    fn flush_sink(&self) -> Option<FlushSink> {
        let state = lock(&self.flush.0);
        let waits = state.until.is_some_and(|until| Instant::now() < until);
        waits.then(|| state.sink.clone()).flatten()
    }

    /// Ask the worker to seal this document's unsaved work by `deadline`. `false`: nothing to wait for (no sink, closed, no worker).
    fn flush_begin(&self, deadline: Instant) -> bool {
        if lock(&self.inner).closed.is_some() {
            return false;
        }
        {
            let mut state = lock(&self.flush.0);
            if state.sink.is_none() {
                return false;
            }
            state.until = state.until.max(Some(deadline));
            state.done = false;
        }
        if self.commands.send(Input::Flush).is_err() {
            self.flush_end(deadline);
            return false;
        }
        true
    }

    /// Wait for the worker's answer until `deadline`; whatever it did not do by then is left undone for good.
    fn flush_wait(&self, deadline: Instant) {
        let (state, wake) = &self.flush;
        let mut guard = lock(state);
        while !guard.done {
            let Some(left) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                break;
            };
            guard = wake.wait_timeout(guard, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        guard.end(deadline);
    }

    fn flush_end(&self, deadline: Instant) {
        lock(&self.flush.0).end(deadline);
    }

    /// Kills the helper through the shared handle, wipes the state and every answer not taken, tells the worker,
    /// wakes the window. Never waits for the worker. The first close's reason stays.
    fn close(&self, why: CloseWhy) {
        let (helper, outs, mut state, parked, edits) = {
            let mut inner = lock(&self.inner);
            if inner.closed.is_some() {
                return;
            }
            inner.closed = Some(why);
            let state = std::mem::replace(&mut inner.state, OfficeState::Closed(why));
            inner.anchors = HashMap::new();
            (
                inner.helper.take(),
                std::mem::take(&mut inner.outs),
                state,
                inner.parked.take(),
                std::mem::take(&mut inner.edit_events),
            )
        };
        if let Some(helper) = helper {
            helper.end();
        }
        self.flush_complete();
        // The document's section, while its worker waits for a start: dropped (and wiped) now.
        drop(parked);
        let mut wiped = wipe_state(&mut state);
        for mut out in outs {
            wiped += wipe_out(&mut out);
        }
        for mut event in edits {
            wiped += worker::edit::wipe_edit_event(&mut event);
        }
        self.wiped.fetch_add(wiped, Ordering::SeqCst);
        // The worker may be waiting with no deadline: this wakes it so that it drops every section and ends.
        let _ = self.commands.send(Input::Close);
        (self.wake)();
    }

    fn is_closed(&self) -> bool {
        lock(&self.inner).closed.is_some()
    }

    /// Stores the handle of a helper that just started, so that a close can kill it. `false` when the host was
    /// closed first: the caller kills that helper at once.
    fn adopt(&self, helper: Arc<dyn Helper>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.closed.is_some() {
            return false;
        }
        inner.helper = Some(helper);
        true
    }

    fn disown(&self) {
        lock(&self.inner).helper = None;
    }

    /// Holds the document while the worker waits for a start; a close drops it. `false`: the host is closed, and
    /// `doc` is dropped now.
    fn park(&self, doc: Box<dyn std::any::Any + Send>) -> bool {
        let mut inner = lock(&self.inner);
        if inner.closed.is_some() {
            drop(inner);
            drop(doc);
            return false;
        }
        inner.parked = Some(doc);
        true
    }

    /// The parked document back. `None`: a close dropped it.
    fn unpark(&self) -> Option<Box<dyn std::any::Any + Send>> {
        lock(&self.inner).parked.take()
    }

    /// Queues `out` for the window and wakes it; after a close it is wiped instead.
    fn push(&self, mut out: Out) {
        {
            let mut inner = lock(&self.inner);
            if inner.closed.is_none() {
                inner.outs.push_back(out);
                drop(inner);
                (self.wake)();
                return;
            }
        }
        let wiped = wipe_out(&mut out);
        self.wiped.fetch_add(wiped, Ordering::SeqCst);
    }

    fn mark_worker_ended(&self) {
        let mut inner = lock(&self.inner);
        inner.helper = None;
        inner.worker_ended = true;
        drop(inner);
        self.flush_complete();
    }

    /// Wipes a helper frame nobody handles, and counts its payload.
    fn wipe_frame(&self, frame: &mut Received) {
        self.frames_wiped.fetch_add(frame.payload.len(), Ordering::SeqCst);
        frame.payload.zeroize();
    }

    /// Wipes what an input nobody handles holds: a helper frame's payload.
    fn wipe_input(&self, input: Input) {
        if let Input::Frame {
            frame: Ok(mut frame), ..
        } = input
        {
            self.wipe_frame(&mut frame);
        }
    }
}

/// What reaches the worker.
enum Input {
    /// A frame from helper number `link` (an earlier helper's frames are wiped, not handled).
    Frame {
        link: u64,
        frame: Result<Received, FrameError>,
    },
    Command(Command),
    /// A lock is coming: seal the unsaved work now ([`Shared::flush_begin`]).
    Flush,
    Close,
}

/// One frame read from a helper. Its payload can hold outline text, cell text or sheet names, so it is `Zeroizing`:
/// wiped wherever it is dropped, also in the channel at a close. Where a frame is not handled the worker and the
/// reader wipe it themselves too, and count it ([`Shared::wipe_frame`]).
struct Received {
    kind: u16,
    id: u32,
    payload: Zeroizing<Vec<u8>>,
}

enum Command {
    Render(RenderAsk),
    RenderAnchor(AnchorAsk),
    Cancel(RequestId),
    Outline,
    Stats,
    Cells { sheet: u32, range: CellRange },
    Retry,
    /// A request of an editing session.
    Edit(worker::edit::EditCommand),
}

/// A page asked by the window; `w` x `h` from `check::asked_size`.
/// A chart or picture asked by the window, as seen in checked cells; `w` x `h` from `check::asked_anchor_size`.
#[derive(Clone, Debug)]
struct AnchorAsk {
    id: RequestId,
    sheet: u32,
    anchor: Anchor,
    scale: f32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy, Debug)]
struct RenderAsk {
    id: RequestId,
    page: u32,
    scale: f32,
    region: Option<Rect>,
    w: u32,
    h: u32,
}

// ---------------------------------------------------------------------------------------------------------------
// The window's side.
// ---------------------------------------------------------------------------------------------------------------

/// One open Office document and its helper.
pub struct OfficeHost {
    shared: Arc<Shared>,
    next_request: u32,
    /// The window knows the host is closed: it closed it itself, or a poll told it with an `Event::State`.
    told_closed: bool,
    /// An editing session (`open_edit`, `new_doc`): the `edit` calls are for it only.
    editing: bool,
    /// The last edit sent, until [`OfficeHost::poll_edit`] hands over its answer.
    last_edit: Option<RequestId>,
}

impl OfficeHost {
    /// Opens `bytes` (a document of `kind`) with the helper at `helper`. Never blocks: the helper starts on a worker.
    pub fn open(helper: &Path, kind: DocKind, bytes: Zeroizing<Vec<u8>>, wake: Wake) -> OfficeHost {
        Self::open_in(&PROCESS, helper, kind, bytes, wake)
    }

    /// Dm-158: [`OfficeHost::open`] for a `kind` photo decoded at most `max_px` a side (1 to 3,840; anything else is
    /// `CannotOpen::Damaged` without a helper). Never blocks.
    pub fn open_picture(
        helper: &Path,
        kind: office::PictureKind,
        max_px: u32,
        bytes: Zeroizing<Vec<u8>>,
        wake: Wake,
    ) -> OfficeHost {
        let starter = Confined {
            helper: helper.to_path_buf(),
        };
        open_picture_with(starter, &PROCESS, Timeouts::PRODUCTION, kind, max_px, bytes, wake)
    }

    /// [`OfficeHost::open`] joining `registry`, not the process's: a test's own, which no other test's session end
    /// (`end_session` on [`PROCESS`]) reaches.
    pub(crate) fn open_in(
        registry: &Registry,
        helper: &Path,
        kind: DocKind,
        bytes: Zeroizing<Vec<u8>>,
        wake: Wake,
    ) -> OfficeHost {
        let starter = Confined {
            helper: helper.to_path_buf(),
        };
        open_with(starter, registry, Timeouts::PRODUCTION, kind, bytes, wake)
    }

    /// Where this editing session's unsaved work is sealed when a lock comes ([`on_session_end`]).
    pub fn set_flush_sink(&mut self, sink: FlushSink) {
        lock(&self.shared.flush.0).sink = Some(sink);
    }

    /// What the window shows, as a copy. A close from another thread (a lock, a sign-out) makes it `Closed` at once;
    /// other changes arrive with [`OfficeHost::poll`].
    pub fn state(&self) -> OfficeState {
        lock(&self.shared.inner).state.clone()
    }

    /// What arrived since the last poll; applies the state changes, in order. Never blocks.
    pub fn poll(&mut self) -> Vec<Event> {
        let mut wiped = 0;
        let (mut events, closed) = {
            let mut inner = lock(&self.shared.inner);
            let outs = std::mem::take(&mut inner.outs);
            let mut events = Vec::with_capacity(outs.len() + 1);
            for out in outs {
                match out {
                    Out::State(state) => {
                        let mut old = std::mem::replace(&mut inner.state, state);
                        wiped += wipe_state(&mut old);
                        events.push(Event::State);
                    }
                    Out::Event(event) => events.push(event),
                    Out::Edit(event) => inner.edit_events.push_back(event),
                }
            }
            (events, inner.closed.is_some())
        };
        self.shared.wiped.fetch_add(wiped, Ordering::SeqCst);
        // A close the window did not make (a lock, a sign-out) set `Closed` already: said once.
        if closed && !self.told_closed {
            self.told_closed = true;
            events.push(Event::State);
        }
        events
    }

    /// Asks for page `page` (or `region` of it) at `scale` (from `check::render_scale(zoom, dpi)`). `None` unless
    /// the document is open, the page exists, the ask can be sized (`check::asked_size`, at most 4,096 px a side) and
    /// the whole page stays within [`MAX_PAGE_SIDE_PX`].
    pub fn request_page(&mut self, page: u32, scale: f32, region: Option<Rect>) -> Option<RequestId> {
        let size = self.read(|state| match state {
            OfficeState::Pages { pages, sizes } if page < *pages => sizes.get(page as usize).copied(),
            _ => None,
        })?;
        let probe = office::Render {
            page,
            scale,
            region,
            out: office::GrantRef { wire: 0, len: 0 },
        };
        let (w, h) = check::asked_size(&probe, &size, &check::Limits::CONTRACT).ok()?;
        let (page_w, page_h) = check::page_pixels(&size, scale)?;
        if page_w > MAX_PAGE_SIDE_PX || page_h > MAX_PAGE_SIDE_PX {
            return None;
        }
        let id = self.next_id();
        self.command(Command::Render(RenderAsk {
            id,
            page,
            scale,
            region,
            w,
            h,
        }));
        Some(id)
    }

    /// Asks for chart or picture `anchor` of sheet `sheet` at `scale` (from `check::render_scale(zoom, dpi)`), drawn
    /// into a section of exactly its size. `None` unless the sheets are open, the anchor was in a checked
    /// [`Event::Cells`] of that sheet from the running helper, and its size (`check::asked_anchor_size`, at most 4,096
    /// px a side) is within [`MAX_PAGE_SIDE_PX`]. It counts toward [`MAX_IN_FLIGHT`] with the pages, and
    /// [`OfficeHost::cancel`] works on it.
    pub fn request_anchor(&mut self, sheet: u32, anchor: u32, scale: f32) -> Option<RequestId> {
        let seen = {
            let inner = lock(&self.shared.inner);
            if !matches!(inner.state, OfficeState::Sheets { .. }) {
                return None;
            }
            inner.anchors.get(&(sheet, anchor)).cloned()?
        };
        let probe = office::RenderAnchor {
            sheet,
            anchor,
            scale,
            out: office::GrantRef { wire: 0, len: 0 },
        };
        let (w, h) = check::asked_anchor_size(&probe, &seen, &check::Limits::CONTRACT).ok()?;
        if w > MAX_PAGE_SIDE_PX || h > MAX_PAGE_SIDE_PX {
            return None;
        }
        let id = self.next_id();
        self.command(Command::RenderAnchor(AnchorAsk {
            id,
            sheet,
            anchor: seen,
            scale,
            w,
            h,
        }));
        Some(id)
    }

    /// Cancels a page or an anchor: still waiting here, it is never asked; already asked, its answer is checked and
    /// discarded.
    pub fn cancel(&mut self, id: RequestId) {
        if self.is_open() {
            self.command(Command::Cancel(id));
        }
    }

    /// Asks for the whole outline (in pages, until the helper says there is no more, within [`OUTLINE_BUDGET`]).
    pub fn request_outline(&mut self) -> bool {
        if !self.read(|state| matches!(state, OfficeState::Pages { .. })) {
            return false;
        }
        self.command(Command::Outline);
        true
    }

    /// Asks for the document's counts.
    pub fn request_stats(&mut self) -> bool {
        if !self.read(|state| matches!(state, OfficeState::Pages { .. })) {
            return false;
        }
        self.command(Command::Stats);
        true
    }

    /// Asks for the cells of `range` on sheet `sheet` (a range too large for one frame is asked again in halves,
    /// each half its own [`Event::Cells`], within the budget of [`MAX_SPLIT_OUTSTANDING`], [`MAX_SPLIT_REQUESTS`] and
    /// [`SPLIT_BUDGET`]). `false`, and nothing asked, for an empty range, one over [`MAX_ASKED_CELLS`], or one
    /// outside the sheet: its rows and columns for a sheet with a name here, the protocol's largest sheet for one of
    /// the `more` sheets.
    pub fn request_cells(&mut self, sheet: u32, range: CellRange) -> bool {
        let fits = self.read(|state| {
            let OfficeState::Sheets { sheets, more } = state else {
                return false;
            };
            let (rows, cols) = match sheets.get(sheet as usize) {
                Some(named) => (named.rows, named.cols),
                None if u64::from(sheet) < sheets.len() as u64 + u64::from(*more) => {
                    (check::MAX_SHEET_ROWS, check::MAX_SHEET_COLS)
                }
                None => return false,
            };
            range.rows > 0
                && range.cols > 0
                && range.area() <= MAX_ASKED_CELLS
                && u64::from(range.row) + u64::from(range.rows) <= u64::from(rows)
                && u64::from(range.col) + u64::from(range.cols) <= u64::from(cols)
        });
        if !fits {
            return false;
        }
        self.command(Command::Cells { sheet, range });
        true
    }

    /// Try again: one new helper, once per open. `false` (and nothing started) otherwise.
    pub fn retry(&mut self) -> bool {
        if !self.read(|state| matches!(state, OfficeState::Stopped { can_retry: true, .. })) {
            return false;
        }
        self.command(Command::Retry);
        self.set_state(OfficeState::Opening);
        true
    }

    /// Kills the helper now and drops what this host held. Never blocks.
    pub fn close(&mut self, why: CloseWhy) {
        self.shared.close(why);
        self.told_closed = true;
    }

    /// The live helper's process id.
    pub fn helper_pid(&self) -> Option<u32> {
        lock(&self.shared.inner)
            .helper
            .as_ref()
            .and_then(|helper| helper.process_id())
    }

    /// Test hook: plaintext bytes wiped because nobody took them.
    pub(crate) fn wiped_bytes(&self) -> usize {
        self.shared.wiped.load(Ordering::SeqCst)
    }

    /// Test hook: payload bytes of helper frames wiped because nobody handled them.
    pub(crate) fn wiped_frame_bytes(&self) -> usize {
        self.shared.frames_wiped.load(Ordering::SeqCst)
    }

    /// Test hook: the live helper's open handles, as the host reads them for its bound.
    pub(crate) fn helper_handle_count(&self) -> Option<u32> {
        lock(&self.shared.inner)
            .helper
            .as_ref()
            .and_then(|helper| helper.handle_count())
    }

    /// Test hook: the worker thread has ended (or never ran).
    pub(crate) fn worker_ended(&self) -> bool {
        lock(&self.shared.inner).worker_ended
    }

    /// Reads the state in place, under the lock (`f` must not call back into the host). The host's own checks read
    /// it this way, so that no copy of a sheet's name is left behind.
    fn read<R>(&self, f: impl FnOnce(&OfficeState) -> R) -> R {
        f(&lock(&self.shared.inner).state)
    }

    fn is_open(&self) -> bool {
        self.read(|state| matches!(state, OfficeState::Pages { .. } | OfficeState::Sheets { .. }))
    }

    fn next_id(&mut self) -> RequestId {
        let id = RequestId(self.next_request);
        self.next_request = self.next_request.wrapping_add(1);
        id
    }

    fn command(&self, command: Command) {
        // No worker (a refusal before any start, or one that ended): nothing to do.
        let _ = self.shared.commands.send(Input::Command(command));
    }

    /// The window's own change of state (Try again's `Opening`). After a close, `Closed` stays.
    fn set_state(&self, state: OfficeState) {
        let mut old = {
            let mut inner = lock(&self.shared.inner);
            if inner.closed.is_some() {
                return;
            }
            std::mem::replace(&mut inner.state, state)
        };
        let wiped = wipe_state(&mut old);
        self.shared.wiped.fetch_add(wiped, Ordering::SeqCst);
    }
}

impl Drop for OfficeHost {
    fn drop(&mut self) {
        self.close(CloseWhy::Closed);
    }
}

/// [`OfficeHost::open`] with its parts named: the starter, the registry it joins, the timers. Never blocks.
pub(crate) fn open_with<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    kind: DocKind,
    bytes: Zeroizing<Vec<u8>>,
    wake: Wake,
) -> OfficeHost {
    open_mode(starter, registry, timeouts, Mode::View, kind, Some(bytes), wake)
}

/// [`open_with`] for a picture at `max_px` (dm-158).
pub(crate) fn open_picture_with<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    kind: office::PictureKind,
    max_px: u32,
    bytes: Zeroizing<Vec<u8>>,
    wake: Wake,
) -> OfficeHost {
    let kind = DocKind::Picture(kind);
    // The app's own check, before anything starts.
    let asked = office::Open {
        kind,
        doc: office::GrantRef { wire: 0, len: 0 },
        max_px: Some(max_px),
    };
    let picture_px = if check::check_open(&asked).is_ok() { max_px } else { 0 };
    let bytes = if picture_px == 0 { Zeroizing::new(Vec::new()) } else { bytes };
    open_mode_sized(
        starter,
        registry,
        timeouts,
        Cadence::PRODUCTION,
        Mode::View,
        kind,
        Some(bytes),
        wake,
        None,
        picture_px,
    )
}

/// The one way a host starts: a viewer (`Mode::View`), an editor of `bytes` (`Mode::Edit`) or a new document
/// (`Mode::New`, no bytes). Never blocks.
pub(crate) fn open_mode<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    mode: Mode,
    kind: DocKind,
    bytes: Option<Zeroizing<Vec<u8>>>,
    wake: Wake,
) -> OfficeHost {
    open_mode_cadence(starter, registry, timeouts, Cadence::PRODUCTION, mode, kind, bytes, wake)
}

/// [`open_mode`] with the snapshot and crash timing named (the tests shorten it).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_mode_cadence<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    cadence: Cadence,
    mode: Mode,
    kind: DocKind,
    bytes: Option<Zeroizing<Vec<u8>>>,
    wake: Wake,
) -> OfficeHost {
    open_mode_held(starter, registry, timeouts, cadence, mode, kind, bytes, wake, None)
}

/// [`open_mode_cadence`] with the session's scratch store: what the host keeps for a restart goes sealed to scratch
/// above `SPILL_ABOVE_BYTES` (`None`: always in memory).
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_mode_held<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    cadence: Cadence,
    mode: Mode,
    kind: DocKind,
    bytes: Option<Zeroizing<Vec<u8>>>,
    wake: Wake,
    scratch: Option<ScratchStore>,
) -> OfficeHost {
    let picture_px = if matches!(kind, DocKind::Picture(_)) { PICTURE_DEFAULT_PX } else { 0 };
    open_mode_sized(starter, registry, timeouts, cadence, mode, kind, bytes, wake, scratch, picture_px)
}

/// [`open_mode_held`] with the size a picture is decoded at (dm-158).
#[allow(clippy::too_many_arguments)]
fn open_mode_sized<S: Starter>(
    starter: S,
    registry: &Registry,
    timeouts: Timeouts,
    cadence: Cadence,
    mode: Mode,
    kind: DocKind,
    bytes: Option<Zeroizing<Vec<u8>>>,
    wake: Wake,
    scratch: Option<ScratchStore>,
    picture_px: u32,
) -> OfficeHost {
    let (commands, inputs) = mpsc::channel();
    // Refused before anything starts: `bytes` is wiped when this returns.
    let refused = match &bytes {
        Some(bytes) if bytes.len() as u64 > check::MAX_INPUT_BYTES => Some(CannotOpen::TooLarge),
        Some(bytes) if bytes.is_empty() => Some(CannotOpen::Damaged),
        _ => None,
    };
    let shared = Arc::new(Shared {
        inner: Mutex::new(Inner {
            closed: None,
            helper: None,
            state: refused.map_or(OfficeState::Opening, OfficeState::CannotOpen),
            outs: VecDeque::new(),
            edit_events: VecDeque::new(),
            worker_ended: false,
            read_only: false,
            guarded: Vec::new(),
            anchors: HashMap::new(),
            parked: None,
        }),
        commands,
        wake,
        wiped: AtomicUsize::new(0),
        frames_wiped: AtomicUsize::new(0),
        flush: (Mutex::new(Flush::default()), Condvar::new()),
        unsaved: AtomicBool::new(false),
        sealed: AtomicBool::new(false),
        picture_px,
    });
    let host = OfficeHost {
        shared: shared.clone(),
        next_request: 0,
        told_closed: false,
        editing: !matches!(mode, Mode::View),
        last_edit: None,
    };
    if refused.is_some() {
        shared.mark_worker_ended();
        return host;
    }
    registry.add(&shared);
    if !worker::spawn(starter, mode, kind, shared.clone(), inputs, timeouts, cadence, bytes, scratch) {
        // The worker (and the bytes in it) was dropped: wiped.
        lock(&shared.inner).state = OfficeState::Stopped {
            why: Stop::Failed,
            can_retry: false,
        };
        shared.mark_worker_ended();
    }
    host
}

// Each wipe counts the bytes BEFORE `zeroize()`, which also empties the buffer.

fn wipe_out(out: &mut Out) -> usize {
    match out {
        Out::State(state) => wipe_state(state),
        Out::Event(event) => wipe_event(event),
        Out::Edit(event) => worker::edit::wipe_edit_event(event),
    }
}

fn wipe_state(state: &mut OfficeState) -> usize {
    match state {
        OfficeState::Sheets { sheets, .. } => sheets
            .iter_mut()
            .map(|sheet| {
                let n = sheet.name.len();
                sheet.name.zeroize();
                n
            })
            .sum(),
        _ => 0,
    }
}

fn wipe_event(event: &mut Event) -> usize {
    match event {
        Event::Page { rgba, .. } | Event::Anchor { rgba, .. } => {
            let n = rgba.len();
            rgba.zeroize();
            n
        }
        Event::Outline(entries) => wipe_entries(entries),
        Event::Cells { data, .. } => wipe_cells(data),
        Event::State | Event::Stats { .. } => 0,
    }
}

fn wipe_entries(entries: &mut [OutlineEntry]) -> usize {
    entries
        .iter_mut()
        .map(|entry| {
            let n = entry.text.len();
            entry.text.zeroize();
            n
        })
        .sum()
}

/// The cells' text and formulas (counted) and their values.
fn wipe_cells(data: &mut CellData) -> usize {
    data.cells
        .iter_mut()
        .map(|cell| {
            let mut n = cell.text.len();
            cell.text.zeroize();
            if let Some(formula) = cell.formula.as_mut() {
                n += formula.len();
                formula.zeroize();
            }
            if let Some(value) = cell.value.as_mut() {
                value.zeroize();
            }
            cell.value = None;
            n
        })
        .sum()
}

fn wipe_message(message: &mut Message) {
    match message {
        Message::OutlineData(data) => {
            wipe_entries(&mut data.entries);
        }
        Message::CellData(data) => {
            wipe_cells(data);
        }
        Message::OpenedSheets(opened) => {
            for sheet in &mut opened.sheets {
                sheet.name.zeroize();
            }
        }
        Message::Clip(clip) => {
            clip.text.zeroize();
            if let Some(html) = clip.html.as_mut() {
                html.zeroize();
            }
        }
        Message::LayoutList(list) => {
            for name in &mut list.names {
                name.zeroize();
            }
        }
        _ => {}
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
