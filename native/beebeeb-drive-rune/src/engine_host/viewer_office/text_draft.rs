//! The text editor's draft: what is typed and not saved is sealed on this PC in the store an Office document's draft is
//! in (`recovery.rs`, `beebeeb_engine::app::office_recovery`), marked as a text, and offered with the same band the next
//! time the file opens. Child of `viewer_office.rs`.
//!
//! - **What is typed** comes from the window's poll ([`TextDraft::note`]); it takes one short lock and never waits for the
//!   disk.
//! - **Written** by a thread that lives while something is unsealed: when typing pauses, at the latest every
//!   [`EVERY`], and only when the text changed since the last draft. Also at a lock, when the account has no plan any more
//!   and at a quit ([`on_session_end`], [`keep_without_plan`], [`seal_for_quit`]): the quit's is done, synced, when it returns.
//! - **Gone** after a save that landed or is stored here, after a discard, and when the text is the saved one again
//!   ([`Tap`]'s own rules; its gate keeps a write that is already on its way from putting a dropped draft back).
//! - **Locked:** a screen lock's short grant seals what was typed before it (`office_session_end`); after that no key can
//!   be had, so whether a quit loses nothing is what the seal at the lock came to ([`TextDraft::safe`]).
//!
//! Must not: put readable text anywhere but in memory; log a name, a path or a byte.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError, Weak};
use std::time::{Duration, Instant};

use beebeeb_engine::app::office_recovery::{RecoveryRefused, mark_text};
use beebeeb_engine::app::office_session_end::SessionEnding;

use super::recovery::{EngineBlobs, KeptText, Recovery, Tap, seal_soon};
use super::*;
use crate::engine_host::office_host::{self, LOCK_FLUSH_BUDGET};

/// A pause in the typing after which the draft is written, and the longest it waits while typing goes on (the Office
/// editor's own times).
const IDLE: Duration = Duration::from_secs(2);
const EVERY: Duration = Duration::from_secs(10);
/// How often the writer looks.
const LOOK: Duration = Duration::from_millis(500);

/// Every open text editor's draft of the process, for a lock, a sign-out and a quit.
static LIVE: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());
/// Seals of a screen lock that are still under way.
static SEALING: AtomicUsize = AtomicUsize::new(0);

fn lock<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The draft's content id of a text ([`Tap`] compares it with the saved text's).
fn content_id(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

struct Typed {
    text: Zeroizing<String>,
    /// Moves with every change of the text.
    rev: u64,
    /// The `rev` that needs no write any more: sealed, dropped by the person, or the saved text.
    sealed: u64,
    /// The editor holds changes no save has stored.
    unsaved: bool,
    /// When the text last changed, and since when something is unsealed.
    changed: Instant,
    since: Instant,
    /// The writer's thread runs.
    writer: bool,
    /// The account is leaving and its drafts are deleted: nothing is written any more.
    ended: bool,
    /// Typed since the last write: the text is the person's own to keep again after a discard.
    again: bool,
}

/// Lock order: `tap` before `typed`. `tap` is held across a write, `typed` never.
struct Shared {
    typed: Mutex<Typed>,
    tap: Mutex<Tap>,
}

impl Shared {
    /// Write the text as it is now, unless the draft holds it. `false`: refused, so the draft is older than the text.
    fn seal(&self) -> bool {
        let mut tap = lock(&self.tap);
        let (text, rev) = {
            let mut typed = lock(&self.typed);
            if typed.sealed == typed.rev || typed.ended {
                return true;
            }
            if std::mem::take(&mut typed.again) {
                tap.edit_sent();
            }
            typed.since = Instant::now();
            (typed.text.clone(), typed.rev)
        };
        // Back at the saved text: the draft goes, and there is nothing to keep.
        tap.edited(content_id(&text));
        let kept = tap.keep(&mark_text(&text));
        if kept {
            lock(&self.typed).sealed = rev;
        }
        kept
    }

    fn safe(&self) -> bool {
        let typed = lock(&self.typed);
        !typed.unsaved || typed.sealed == typed.rev
    }
}

/// The writer: ends when nothing is unsealed or the editor is gone. A refusal (a full disk, a lock) is tried again.
fn write_while_unsealed(shared: &Weak<Shared>) {
    loop {
        std::thread::sleep(LOOK);
        let Some(shared) = shared.upgrade() else { return };
        let due = {
            let mut typed = lock(&shared.typed);
            if typed.sealed == typed.rev || typed.ended {
                typed.writer = false;
                return;
            }
            typed.changed.elapsed() >= IDLE || typed.since.elapsed() >= EVERY
        };
        if due && !shared.seal() {
            drop(shared);
            std::thread::sleep(IDLE);
        }
    }
}

/// One text editor's draft.
pub(crate) struct TextDraft {
    shared: Arc<Shared>,
    account: Option<String>,
}

impl TextDraft {
    /// The editor opened on `saved` (what a save would not change) with `text` in it, edited from version `base`.
    /// `after`: the save `text` goes on from, while its upload is not known to have landed. `restored`: `text` is the
    /// draft on this PC.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        recovery: Recovery,
        account: Option<String>,
        file_id: &str,
        saved: &str,
        text: &str,
        base: i64,
        after: Option<String>,
        restored: bool,
    ) -> TextDraft {
        let mut tap = Tap::new(recovery, file_id, base);
        tap.based_on(base, after);
        tap.saved(content_id(saved));
        if restored {
            tap.took_over(content_id(text));
        }
        let now = Instant::now();
        let typed = Typed {
            text: Zeroizing::new(text.to_string()),
            rev: 0,
            sealed: 0,
            unsaved: restored,
            changed: now,
            since: now,
            writer: false,
            ended: false,
            again: false,
        };
        let shared = Arc::new(Shared {
            typed: Mutex::new(typed),
            tap: Mutex::new(tap),
        });
        let mut live = lock(&LIVE);
        live.retain(|draft| draft.strong_count() > 0);
        live.push(Arc::downgrade(&shared));
        TextDraft { shared, account }
    }

    /// What the editor holds now; `unsaved`: it holds changes no save has stored.
    pub(crate) fn note(&self, text: &str, unsaved: bool) {
        let start = {
            let mut typed = lock(&self.shared.typed);
            typed.unsaved = unsaved;
            if *typed.text != *text {
                let now = Instant::now();
                if typed.sealed == typed.rev {
                    typed.since = now;
                }
                typed.text = Zeroizing::new(text.to_string());
                typed.rev += 1;
                typed.changed = now;
                typed.again = true;
            }
            let start = typed.sealed != typed.rev && !typed.writer;
            typed.writer |= start;
            start
        };
        if start {
            let shared = Arc::downgrade(&self.shared);
            let started = std::thread::Builder::new()
                .name("viewer-text-draft".into())
                .spawn(move || write_while_unsealed(&shared));
            if started.is_err() {
                lock(&self.shared.typed).writer = false;
            }
        }
    }

    /// The same account's session after a lock: the draft is written for it from now on. Asked at every look at the
    /// text, on the window's thread: while a write holds the tap the next look does it.
    pub(crate) fn rebind(&self, session: SessionGeneration, account: &Option<String>) {
        if *account != self.account {
            return;
        }
        match self.shared.tap.try_lock() {
            Ok(tap) => tap.rebind(session),
            Err(TryLockError::Poisoned(tap)) => tap.into_inner().rebind(session),
            Err(TryLockError::WouldBlock) => {}
        }
    }

    /// A save of `sent`, an earlier state of the text, was stored: what is typed since goes on from `base`, and from the
    /// save `after` while its upload is not known to have landed. The draft is written again from there.
    pub(crate) fn saved(&self, sent: &str, base: i64, after: Option<String>) {
        let mut tap = lock(&self.shared.tap);
        tap.based_on(base, after);
        tap.saved(content_id(sent));
        let mut typed = lock(&self.shared.typed);
        typed.rev += 1;
        typed.since = Instant::now();
    }

    /// The text is saved, or the person dropped it: the draft goes, and no write that is on its way puts it back.
    pub(crate) fn discard(&self) {
        let mut tap = lock(&self.shared.tap);
        tap.discarded();
        let mut typed = lock(&self.shared.typed);
        typed.sealed = typed.rev;
        typed.again = false;
        typed.unsaved = false;
    }

    /// The whole text as the draft, before the other version takes its place ([`Tap::aside`]). For a worker. `true`: on
    /// the disk.
    pub(crate) fn aside(&self) -> Box<dyn FnOnce(&str) -> bool + Send> {
        let shared = self.shared.clone();
        Box::new(move |text: &str| {
            let mut tap = lock(&shared.tap);
            {
                let mut typed = lock(&shared.typed);
                if typed.ended {
                    return false;
                }
                // Typed after a discard: the person's own to keep again, as in [`Shared::seal`].
                if std::mem::take(&mut typed.again) {
                    tap.edit_sent();
                }
            }
            let aside = tap.aside();
            aside(&mark_text(text))
        })
    }

    /// Nothing typed here would be lost now ([`Shared::safe`]).
    pub(crate) fn safe(&self) -> bool {
        self.shared.safe()
    }
}

/// The editor closes: a draft of this session that equals the saved text goes.
impl Drop for TextDraft {
    fn drop(&mut self) {
        let text = {
            let typed = lock(&self.shared.typed);
            if typed.unsaved {
                return;
            }
            typed.text.clone()
        };
        let mut tap = lock(&self.shared.tap);
        tap.edited(content_id(&text));
        tap.closing();
    }
}

fn live() -> Vec<Arc<Shared>> {
    lock(&LIVE).iter().filter_map(Weak::upgrade).collect()
}

fn seal_all() {
    for draft in live() {
        seal_soon(|| draft.seal());
    }
}

/// The engine's session end, for every open editor: the texts here and the Office documents
/// ([`office_host::on_session_end`]). A lock never waits longer than [`LOCK_FLUSH_BUDGET`]: a text the disk did not
/// take by then stays in the window, and a quit says to unlock first ([`TextDraft::safe`]).
pub(crate) fn on_session_end(ending: SessionEnding) {
    match ending {
        SessionEnding::Lock => {
            let deadline = Instant::now() + LOCK_FLUSH_BUDGET;
            let (done, sealed) = std::sync::mpsc::channel();
            let started = std::thread::Builder::new().name("viewer-text-lock".into()).spawn(move || {
                seal_all();
                let _ = done.send(());
            });
            office_host::on_session_end(ending);
            if started.is_ok() {
                let _ = sealed.recv_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            return;
        }
        SessionEnding::ScreenLock => seal_in_background(),
        // Every draft of the account is deleted after this. A write on its way holds `tap`: it ends first.
        SessionEnding::SignOut => {
            for draft in live() {
                let _tap = lock(&draft.tap);
                lock(&draft.typed).ended = true;
            }
            super::recovery::end_drafts();
        }
    }
    office_host::on_session_end(ending);
}

/// Every text is sealed on a thread of its own; [`wait_for_lock_seals`] waits for it.
fn seal_in_background() {
    SEALING.fetch_add(1, Ordering::SeqCst);
    let started = std::thread::Builder::new().name("viewer-text-lock".into()).spawn(|| {
        seal_all();
        SEALING.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        SEALING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The account has no plan any more and stays signed in: every open editor's text is sealed now, and stays in its editor
/// ([`office_host::keep_without_plan`]). Never waits; a text the disk did not take is the writer's to try again.
pub(crate) fn keep_without_plan() {
    seal_in_background();
    office_host::keep_without_plan();
}

/// Before the process may end: what is unsaved in every open editor is sealed when this returns, as far as it can be,
/// and the readable copy of a file macOS shows is gone from the disk.
pub(crate) fn seal_for_quit() {
    seal_all();
    office_host::on_session_end(SessionEnding::Lock);
    #[cfg(target_os = "macos")]
    crate::engine_host::viewer::viewer_media::mac_preview::remove_for_quit();
}

/// How many open editors hold edits no save has stored: what a sign-out asks about.
pub(crate) fn unsaved_count() -> usize {
    let texts = live().iter().filter(|draft| lock(&draft.typed).unsaved).count();
    texts + office_host::unsaved_count()
}

/// Wait, bounded, for the seals the screen lock just started.
pub(crate) fn wait_for_lock_seals() {
    let deadline = Instant::now() + LOCK_FLUSH_BUDGET;
    while (SEALING.load(Ordering::SeqCst) > 0 || office_host::screen_flush_running()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    fn text_store(&self, session: SessionGeneration) -> Recovery {
        Recovery::new(Arc::new(EngineBlobs(self.engine.clone())), session)
    }

    /// The text editor opened on `file_id` ([`TextDraft::new`]).
    pub(in crate::engine_host::viewer) fn text_draft_begin(
        &mut self,
        file_id: &str,
        saved: &str,
        text: &str,
        base: u32,
        restored: bool,
    ) {
        // A lock seals the text and a sign-out counts it, from the first letter on.
        self.engine.office_install_session_end_hook();
        let recovery = self.text_store(self.engine.session_turn());
        let account = self.engine.account();
        let opening = self.open.as_ref().filter(|open| open.file_id == file_id);
        let opening = opening.map(|open| (open.session, open.epoch));
        let after = if restored {
            let kept = lock(&self.kept_after).take();
            opening.and_then(|(session, epoch)| {
                let starts_over = self.engine.restores(session, file_id, epoch, kept.as_deref());
                kept.filter(|_| !starts_over)
            })
        } else {
            opening.and_then(|(session, epoch)| self.engine.unlanded_save(session, file_id, epoch))
        };
        let base = i64::from(base);
        self.draft = Some(TextDraft::new(recovery, account, file_id, saved, text, base, after, restored));
    }

    pub(in crate::engine_host::viewer) fn text_draft_note(&self, text: &str, unsaved: bool) {
        let Some(draft) = &self.draft else { return };
        // Only a turn that is open before and after the look: a lock in between keeps the turn its seal is allowed for.
        let turn = self.engine.session_turn();
        if self.engine.has_session() && self.engine.screen_open() && self.engine.session_turn() == turn {
            draft.rebind(turn, &self.engine.account());
        }
        draft.note(text, unsaved);
    }

    /// The editor closes for the other version, its text set aside ([`TextDraft::aside`]): the draft stays. The time of
    /// day.
    pub(in crate::engine_host::viewer) fn text_draft_set_aside(&mut self) -> String {
        // An unsaved draft stays when its editor goes ([`TextDraft`]'s `Drop`).
        self.draft = None;
        // What is offered next is what was set aside, over a version its opening holds no save of.
        *lock(&self.kept_after) = None;
        super::clock_words(std::time::SystemTime::now())
    }

    /// The draft this PC keeps of `file_id`, a text that opened as `opened`. A draft that says the same is dropped.
    /// `Err`: it could not be asked now.
    pub(in crate::engine_host::viewer) fn text_draft_kept(
        &self,
        file_id: &str,
        opened: &str,
    ) -> Result<Option<KeptText>, RecoveryRefused> {
        *lock(&self.kept_after) = None;
        if !self.engine.has_session() {
            return Err(RecoveryRefused::NotSignedIn);
        }
        let store = self.text_store(self.engine.session_turn());
        let kept = store.text(file_id)?;
        if kept.as_ref().is_some_and(|kept| *kept.text == *opened) {
            store.discard(file_id);
            return Ok(None);
        }
        *lock(&self.kept_after) = kept.as_ref().and_then(|kept| kept.after.clone());
        Ok(kept)
    }
}

#[cfg(test)]
#[path = "text_draft_tests.rs"]
mod tests;
