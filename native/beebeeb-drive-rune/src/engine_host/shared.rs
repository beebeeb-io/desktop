//! Shared on the real engine: [`EngineSharedSource`], the `SharedSource` of the running app.
//!
//! Where each list comes from: the SERVER, for the session in memory ([`Engine::shares_overview`], one call for all of
//! them). Names are decrypted in the engine; that of a folder shared with the account is the one its sync side read.
//! - `invitations`: incoming invites waiting for an answer. `with_me`: incoming invites the owner approved.
//! - `people_shares` / `members`: the invites the account sent, by item; a person's id is the invite's id, the
//!   owner's row is the session's own email. A person is named by their email address (Beebeeb has no other name).
//! - `links`: the account's live links, one per item (a link over several files by itself). `requests`: its file requests.
//! - `Member::compared` is the engine's trust read after each read of the lists (`shared_safety.rs`, which also holds
//!   People's safety number, the two marks and "Share anyway").
//!
//! Bound changes ([`Engine::share_change`], by id, for the session the row was drawn under): `accept`, `set_access`,
//! `remove_access` (the view confirms it, DW-0512b), `decline` (`/decline`: the sender sees it declined; 409 is "Already
//! accepted."), `stop_sharing` (a people share: `CancelInvites` for every invite; a link row: `RevokeLinks` for every live link
//! of the item, `RevokeFolderLinks` for links made for a folder itself), `close_request` (`CloseRequest`, an open request only), `remove_request` ("Remove from my list" is the server's `/hide`, never DELETE, which destroys the key;
//! 409 is "Close the request first."). A change is never drawn before Beebeeb confirmed it: the rows
//! are the server's, read again after the answer; one change per id at a time. NOT bound, each answers `false` and a
//! notice the view draws ("Not available yet"): the old synchronous `invite` (it cannot wait for the server). `keep_offline` is bound (`shared_offline.rs`):
//! the engine's pin change for a row of Shared with me, answered like a change.
//!
//! Invite someone (DW-0514, [`Engine::invite_for`]): `start_invite` stamps the press's session and account, runs the
//! invite on a worker (one per share at a time) and answers through `invite_answer`; an answer under another session
//! or account is dropped. After an invite that reached Beebeeb (and after a changed key, whose invite stays) the lists
//! are read again: a person is never inserted here. The access is Beebeeb's default for a new invitation (Can view):
//! core's invite carries none.
//!
//! When it reads: when the Shared section opens and the lists are missing or older than [`FRESH_FOR`], after a change was
//! answered, and once after the first finished check of a session, so that the section opens on lists that are there.
//! After a later check: while the section shows, and behind it when the lists are used and older than [`BEHIND_FOR`].
//! The files only the person can open are asked for after a check only when something was noted here since the last good
//! read, or a noted item was sent, moved or got its key record, or when that is older than [`CHECK_ANYWAY`].
//! Never from a draw call: every accessor only reads what is here.
//!
//! What the server can do: Change expiry, a link's Password and Leave need server routes that not every server has.
//! The read asks which it has, once per session ([`Engine::share_routes_for`]; only what is not answered yet is asked
//! again), and a control whose route is not there is not offered (`can_change_link`, `can_change_request_expiry`,
//! `can_leave`). Leaving a share its owner has not approved yet is the server's decline, which every server has.
//!
//! Session rule: the lists carry the session they were read for; an answer of another session is dropped, and every
//! accessor compares the lists' session with [`Engine::session_turn`] before it hands out a name. `forget` (the
//! window's poll, on a gate or account change) clears everything.
//!
//! Thread rule: the read and each change run on a worker of their own and answer down one channel, taken in by
//! [`SharedSource::pump`]; the worker wakes the window ([`Engine::wake_host`]).
//!
//! Must not: log a name, an address, an id or a server's words. Holds no token, key, link or link secret.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::settings_api::AccountCallError;
use beebeeb_engine::app::share_invite_api::{InviteAnswer, InviteRefused};
use beebeeb_engine::app::shares_api::{
    ENCRYPTED_ITEM, OPENING_SHARED_FOLDER, OneLink, OnlyYours, ShareChange, ShareChangeError, ShareMember, ShareRefused,
    ShareRoutes, Shared, SharesOverview,
};
use beebeeb_engine::app::{CredentialStores, Engine};
use beebeeb_engine::drive_v2::model::mime_for_name;
use chrono::{DateTime, Local};

use super::log;
use super::stamp::{Stamp, stamp};
use super::trash::{kind_of, seconds_of, when};
use crate::frames::shared::parts::table::{Extra, Row};
use crate::frames::shared::source::{
    Access, Invitation, InviteResult, LinkEdit, LinkShare, Loaded, Member, Notice, PeopleShare, Person, Pronoun, Pumped,
    Request, RequestForm, RequestState, RowTarget, SafetyAsk, SafetyState, SharedSource,
};
use crate::frames::files::link::LinkText;
use crate::ui::file_list::PcState;

#[cfg(test)]
use crate::frames::shared::parts::table::Kind;

#[cfg(test)]
#[path = "shared_tests.rs"]
mod tests;
// Make available offline on someone else's file.
#[path = "shared_offline.rs"]
mod shared_offline;
#[path = "shared_links.rs"]
mod shared_links;
#[path = "shared_requests.rs"]
mod shared_requests;
#[path = "shared_leave.rs"]
mod shared_leave;
#[path = "shared_safety.rs"]
mod shared_safety;

/// Lists this recent are not read again when the Shared section opens.
pub const FRESH_FOR: Duration = Duration::from_secs(30);
/// Nor after a finished check while another section shows: a check ends every half minute.
const BEHIND_FOR: Duration = Duration::from_secs(5 * 60);
/// What another device or the web did shows within this time.
const CHECK_ANYWAY: Duration = Duration::from_secs(5 * 60);

/// The owner's row in People with access. Never an invite's id (those are UUIDs).
pub const OWNER: &str = "owner";

/// Shared on the real engine. See the module's doc.
pub struct EngineSharedSource<C: CredentialStores> {
    engine: Arc<Engine<C>>,
    answers: mpsc::Sender<Answer>,
    inbox: mpsc::Receiver<Answer>,
    /// The lists last read, and the session they belong to.
    held: Option<Held>,
    /// What the view draws while there are no lists.
    loaded: Loaded,
    /// When the last read was answered (a failure too).
    read_at: Option<Instant>,
    /// The read on its way, by number.
    reading: Option<u64>,
    reads: u64,
    /// The last read found no way to Beebeeb: asked again once it was reached (`ask_again`).
    unreached: bool,
    /// A read was asked for while one was on its way: start it when that one lands.
    again: bool,
    /// The section was opened in this session: a finished check is then followed by a read (`wants_the_lists`).
    asked: bool,
    /// The ids (an invitation's, a person's) with a change on its way: one change per id at a time.
    changing: HashSet<String>,
    /// The ids whose change Beebeeb made while the lists still say what was before it: until they were read again.
    settling: HashSet<String>,
    /// The ids whose last change did not end well, and whether a part of it was made.
    failed: HashMap<String, bool>,
    /// The person asked for the lists (`retry`): once they were read, `failed` is over.
    by_hand: bool,
    notice: Option<Notice>,
    /// The last change answered was refused and no read has answered since: a failed read keeps saying the change
    /// was not made (or not everywhere). A change Beebeeb made clears it.
    unmade: Option<Notice>,
    /// Something changed outside an answer: the next pump says so.
    dirty: bool,
    /// Changes with every change to the lists held (`SharedSource::rev`).
    rev: u64,
    /// The shares with an invitation on its way: one per share at a time.
    inviting: HashSet<String>,
    /// The invitations' answers of the current session and account, in order, for the view.
    invite_answers: VecDeque<(String, InviteResult)>,
    /// Which changes the server can make, and the session that asked. Comes with the lists, in one step.
    routes: Option<(SessionGeneration, ShareRoutes)>,
    /// `shared_links.rs`: the links Copy link made, waiting for the clipboard.
    shared_links: shared_links::SharedLinkCalls,
    /// `shared_requests.rs`: the links a new request made, until the window takes them.
    shared_requests: shared_requests::RequestCalls,
    /// `shared_safety.rs`: the safety numbers, marks and "Share anyway" of People.
    safety: shared_safety::SafetyCalls,
    /// Files only you can open yet, as last read for this session; `reading`: a read is out, with its session.
    only_yours: Vec<OnlyYours>,
    only_yours_reading: Option<SessionGeneration>,
    /// Asked for again while a read was out: that one does not count, and another follows.
    only_yours_again: bool,
    /// How many reads ended, and whether the last one failed.
    only_yours_rev: u64,
    only_yours_failed: bool,
    /// Changes with every change to `only_yours`, and never goes back (`SharedSource::only_yours_mark`).
    only_yours_mark: u64,
    /// It failed for want of a connection: asked again once Beebeeb was reached.
    only_yours_unreached: bool,
    /// The last good read, and what was noted here when it began.
    only_yours_last: Option<(Instant, u64)>,
    /// The read of the top-level folders on its way, with its session.
    folders_reading: Option<SessionGeneration>,
    /// The folders asked for last, until the window takes them.
    folders_here: Option<Vec<(String, String)>>,
    /// The folder whose files are being shared: one at a time.
    sharing: Option<(String, SessionGeneration)>,
    /// What the last share said, for the view, with `only_yours_rev` when it came in.
    shared_answer: Option<(String, Result<Shared, ShareRefused>, u64)>,
}

/// The lists as the view draws them.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Held {
    pub(crate) session: SessionGeneration,
    pub(crate) invitations: Vec<Invitation>,
    pub(crate) with_me: Vec<Row>,
    pub(crate) people: Vec<PeopleShare>,
    pub(crate) members: HashMap<String, Vec<Member>>,
    pub(crate) links: Vec<LinkShare>,
    /// A link row's id to every live link behind it (what Stop sharing revokes and a change goes to), each with when
    /// it ends.
    pub(crate) link_shares: HashMap<String, Vec<(String, Option<i64>)>>,
    /// The link rows made for a folder itself: ended through their own route, never changed or copied here.
    pub(crate) folder_links: HashSet<String>,
    /// The link rows that are one link over several files, of which only the first is known here.
    pub(crate) bundles: HashSet<String>,
    /// The link rows with nothing to copy: made for a folder, over several files, or past their end when read.
    pub(crate) no_copy: HashSet<String>,
    /// A link row's id to the item it is a link to (OwnedLink.item_id).
    pub(crate) link_items: HashMap<String, String>,
    pub(crate) requests: Vec<Request>,
    /// A with-me row's item id to the invite it came with (what Leave sends).
    pub(crate) invites: HashMap<String, String>,
    /// The with-me rows' item ids whose owner has not approved them yet (Leave is Decline for these).
    pub(crate) claimed: HashSet<String>,
    /// A request's id to the folder its uploads land in, when it has one (what View files opens).
    pub(crate) request_folders: HashMap<String, String>,
}

impl Held {
    /// Whether the item `id` itself is shared with people, or has a link that still opens at `now`. `None`: not known,
    /// since a link over several files may have it.
    fn shared_by_itself(&self, id: &str, now: i64) -> Option<bool> {
        let opens = |row: &str| {
            self.link_shares.get(row).is_some_and(|links| links.iter().any(|(_, ends)| ends.is_none_or(|at| at > now)))
        };
        if self.people.iter().any(|share| share.id == id)
            || self.link_items.iter().any(|(row, item)| item == id && opens(row))
        {
            return Some(true);
        }
        (!self.bundles.iter().any(|row| opens(row))).then_some(false)
    }
}

enum Answer {
    /// The read's number, the overview, which of its with-me rows the engine says are kept on this PC, which of those
    /// Finder has not brought yet (a Mac), which have a newer version that this account can't open, and what the server
    /// can do.
    Read(
        u64,
        Result<SharesOverview, AccountCallError>,
        HashSet<String>,
        HashSet<String>,
        HashSet<String>,
        ShareRoutes,
    ),
    /// Names of shared folders came after the lists; the engine holds them for the session.
    Named,
    /// The change for this id, the session it was sent for, and what Beebeeb said.
    Changed(String, SessionGeneration, Result<(), ShareChangeError>),
    /// The invitation for this share, the session and account it was sent under, and how it ended.
    Invited(String, Stamp, InviteAnswer),
    /// Files only you can open yet, for the session they were read under, and what was noted here when the read began.
    OnlyYours(SessionGeneration, Result<Vec<OnlyYours>, AccountCallError>, Option<u64>),
    /// Nothing was noted or answered here since the last read: Beebeeb was not asked.
    OnlyYoursSame(SessionGeneration),
    /// The account's top-level folders (id, name), for the session they were read under.
    Folders(SessionGeneration, Vec<(String, String)>),
    /// Share these items in this folder: the session, and what the engine said.
    Shared(String, SessionGeneration, Result<Shared, ShareRefused>),
    /// "Not now" was written down, or not.
    Waived(SessionGeneration, Result<(), ShareRefused>),
}

impl<C: CredentialStores> EngineSharedSource<C> {
    /// Nothing is asked until the Shared section opens or a check finished.
    pub fn new(engine: Arc<Engine<C>>) -> Self {
        let (answers, inbox) = mpsc::channel();
        Self {
            engine,
            answers,
            inbox,
            held: None,
            loaded: Loaded::Loading,
            read_at: None,
            reading: None,
            reads: 0,
            unreached: false,
            again: false,
            asked: false,
            changing: HashSet::new(),
            settling: HashSet::new(),
            failed: HashMap::new(),
            by_hand: false,
            notice: None,
            unmade: None,
            dirty: false,
            rev: 0,
            inviting: HashSet::new(),
            invite_answers: VecDeque::new(),
            routes: None,
            shared_links: Default::default(),
            shared_requests: Default::default(),
            safety: Default::default(),
            only_yours: Vec::new(),
            only_yours_reading: None,
            only_yours_again: false,
            only_yours_rev: 0,
            only_yours_failed: false,
            only_yours_mark: 0,
            only_yours_unreached: false,
            only_yours_last: None,
            folders_reading: None,
            folders_here: None,
            sharing: None,
            shared_answer: None,
        }
    }

    /// Starts the read of the folders whose files only the person can open yet. One that cannot start ends as a failed
    /// one, so nothing waits for it. `quiet_if`: Beebeeb is not asked while what is noted here is still this.
    fn only_yours_start(&mut self, quiet_if: Option<u64>) {
        let session = self.engine.session_turn();
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let started = std::thread::Builder::new().name("shared-only-yours".into()).spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Before the read: what is noted during it counts as new at the next check.
                let notes = engine.only_yours_notes(session);
                if quiet_if.is_some() && notes == quiet_if {
                    return Answer::OnlyYoursSame(session);
                }
                Answer::OnlyYours(session, engine.files_only_yours(session), notes)
            }))
            .unwrap_or(Answer::OnlyYours(session, Err(AccountCallError::Offline), None));
            let _ = answers.send(answer);
            engine.wake_host();
        });
        // Nothing that is drawn says that it is read: a finished check alone never draws the window again.
        self.only_yours_reading = started.is_ok().then_some(session);
        if started.is_err() {
            log("shared: could not start a thread for the files only you can open");
            self.only_yours_failed = true;
            self.only_yours_rev += 1;
            self.dirty = true;
        }
    }

    /// The lists, while they are the current session's. Asked on every accessor.
    fn current(&self) -> Option<&Held> {
        let now = self.engine.session_turn();
        self.held
            .as_ref()
            .filter(|held| held.session == now && self.engine.has_session())
    }

    /// The lists, and what was asked about them, go with the session they were read for.
    fn forget_the_lists(&mut self) {
        self.rev += 1;
        self.shared_requests_forget();
        self.shared_safety_forget();
        self.engine.forget_shared_folder_names();
        self.held = None;
        self.again = false;
        self.asked = false;
        self.changing.clear();
        self.settling.clear();
        self.failed.clear();
        self.by_hand = false;
        self.inviting.clear();
        self.invite_answers.clear();
        self.unmade = None;
        self.read_at = None;
        self.notice = None;
        self.loaded = Loaded::Loading;
        self.dirty = true;
    }

    /// Someone looked at the lists in this session, or they say which of the files in shared folders are the person's alone.
    fn wants_the_lists(&self) -> bool {
        self.asked || !self.only_yours.is_empty()
    }

    /// What the server can do, as the current session heard it (nothing known: nothing offered).
    fn routes(&self) -> ShareRoutes {
        let now = self.engine.session_turn();
        self.routes.filter(|(session, _)| *session == now).map(|(_, routes)| routes).unwrap_or_default()
    }

    fn read(&mut self) {
        if self.reading.is_some() {
            self.again = true;
            return;
        }
        self.again = false;
        self.reads += 1;
        let (engine, answers, number) = (self.engine.clone(), self.answers.clone(), self.reads);
        let known = self.routes();
        let started = std::thread::Builder::new().name("shared-read".into()).spawn(move || {
            // A panic in this worker must not leave `reading` set for good: send an error.
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let overview = engine.shares_overview();
                // Which with-me rows are kept comes from the engine's own state, on this same worker.
                let (kept, waiting, newer) = match &overview {
                    Ok(overview) => {
                        let ids: Vec<String> = overview
                            .incoming
                            .iter()
                            .filter(|item| !item.waiting)
                            .map(|item| item.item_id.clone())
                            .collect();
                        let kept = engine.shared_kept_of_for(overview.session, &ids).unwrap_or_else(|_| {
                            log("shared: whether shared files are kept could not be read");
                            HashSet::new()
                        });
                        let waiting = not_here_yet(&*engine, &kept);
                        let newer = engine.shared_newer_not_opened_for(overview.session, &ids).unwrap_or_else(|_| {
                            log("shared: whether shared files are kept could not be read");
                            HashSet::new()
                        });
                        (kept, waiting, newer)
                    }
                    Err(_) => Default::default(),
                };
                // With the lists, so the window sees a menu's items change in the same step (`frames::shared::poll`).
                let routes = match &overview {
                    Ok(overview) if !known.complete() => engine.share_routes_for(overview.session, known),
                    _ => known,
                };
                (overview, kept, waiting, newer, routes)
            }))
            .unwrap_or((Err(AccountCallError::Offline), HashSet::new(), HashSet::new(), HashSet::new(), known));
            let (read, kept, waiting, newer, routes) = read;
            let unnamed = read.as_ref().ok().filter(|lists| lists.folder_names_due).map(|lists| lists.session);
            let _ = answers.send(Answer::Read(number, read, kept, waiting, newer, routes));
            engine.wake_host();
            // The lists are over: the names they lack come after them, on this same worker.
            if unnamed.is_some_and(|session| engine.shared_folder_names_for(session)) {
                let _ = answers.send(Answer::Named);
                engine.wake_host();
            }
        });
        match started {
            Ok(_) => {
                self.reading = Some(number);
                if self.current().is_none() {
                    self.loaded = Loaded::Loading;
                }
            }
            Err(_) => {
                log("shared: could not start a thread for the lists");
                self.loaded = Loaded::Failed;
                // No read will answer: nothing waits for one.
                self.settling.clear();
                self.by_hand = false;
                self.dirty = true;
            }
        }
    }

    /// Send one change on a worker, for the session the lists were read for. Nothing in the lists is edited here:
    /// they change only when Beebeeb's answer was read back. `false`: a change for `id` is already on its way (a
    /// second press sends nothing), or no worker could start.
    fn change(&mut self, session: SessionGeneration, id: &str, change: ShareChange) -> bool {
        if self.changing.contains(id) {
            return false;
        }
        self.failed.remove(id);
        let (engine, answers, sent_for) = (self.engine.clone(), self.answers.clone(), id.to_string());
        let started = std::thread::Builder::new().name("shared-change".into()).spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.share_change(session, &change)))
                .unwrap_or(Err(ShareChangeError::Refused));
            let _ = answers.send(Answer::Changed(sent_for, session, done));
            engine.wake_host();
        });
        if started.is_err() {
            log("shared: could not start a thread for a change");
            self.failed.insert(id.to_string(), false);
            return self.refuse(Notice::ChangeRefused);
        }
        self.changing.insert(id.to_string());
        self.dirty = true;
        true
    }

    /// Nothing was done: say so over the lists.
    fn refuse(&mut self, notice: Notice) -> bool {
        self.notice = Some(notice);
        self.dirty = true;
        false
    }

    /// `true`: something the view draws may differ now. A read that says what is held already is no change (a redraw
    /// of the whole window is dear on a PC without a graphics card).
    fn take_in(&mut self, answer: Answer) -> bool {
        // The lists' revision: a read moves it only when the lists differ, and the files only the person can open and the
        // folders of a new request are not in them.
        if !matches!(
            answer,
            Answer::Read(..) | Answer::OnlyYours(..) | Answer::OnlyYoursSame(..) | Answer::Folders(..)
        ) {
            self.rev += 1;
        }
        let now = self.engine.session_turn();
        match answer {
            Answer::Read(number, result, kept, waiting, newer, routes) => {
                let drawn = (self.loaded(), self.unmade);
                let mut moved = false;
                if self.reading == Some(number) {
                    self.reading = None;
                }
                let again = std::mem::take(&mut self.again);
                // Only an answer makes the lists fresh: after a failed read they are old, and the next opening reads
                // again.
                self.read_at = result.is_ok().then(Instant::now);
                self.unreached = result.as_ref().is_err_and(|kind| kind.asks_again());
                let answered = result.as_ref().is_ok_and(|overview| overview.session == now);
                match result {
                    // Read for a session that is gone: dropped, never drawn.
                    Ok(overview) if overview.session != now => {}
                    Ok(overview) => {
                        moved |= self.routes != Some((overview.session, routes));
                        self.routes = Some((overview.session, routes));
                        let mut held = held_of(overview, Local::now());
                        mark_kept(&mut held, &kept, &waiting);
                        for row in &mut held.with_me {
                            row.newer_not_opened = newer.contains(&row.id);
                        }
                        // The date words are part of the lists: a day that moved counts as different.
                        moved |= self.held.as_ref() != Some(&held);
                        self.held = Some(held);
                        self.name_folders();
                        self.unmade = None;
                        self.loaded = Loaded::Ready;
                        self.shared_safety_after_read();
                    }
                    Err(kind) => {
                        if kind != AccountCallError::NotSignedIn {
                            log(format!("shared: the lists did not load ({kind})"));
                        }
                        let have = self.current().is_some();
                        match kind {
                            AccountCallError::NotSignedIn => {
                                moved = self.held.take().is_some();
                                self.loaded = Loaded::SignedOut;
                            }
                            AccountCallError::SessionEnded => {
                                moved = self.held.take().is_some();
                                self.loaded = Loaded::SessionEnded;
                            }
                            // Lists are shown: they stay, and the view says they may be old.
                            // A change Beebeeb refused keeps its own words.
                            _ if have => {
                                self.notice.get_or_insert(self.unmade.unwrap_or(Notice::RefreshFailed));
                            }
                            AccountCallError::Offline => self.loaded = Loaded::Offline,
                            _ => self.loaded = Loaded::Failed,
                        }
                    }
                }
                if moved {
                    self.rev += 1;
                }
                let mut settled = false;
                if again && self.engine.has_session() {
                    // This one may have begun before a change was made: the changes settle with the read that follows.
                    self.read();
                } else {
                    settled = !self.settling.is_empty();
                    self.settling.clear();
                    if std::mem::take(&mut self.by_hand) && answered {
                        settled |= !self.failed.is_empty();
                        self.failed.clear();
                    }
                }
                // A notice is the poll's to report (`pump`).
                return moved || settled || drawn != (self.loaded(), self.unmade);
            }
            Answer::Named => self.name_folders(),
            Answer::Changed(id, session, done) => {
                self.changing.remove(&id);
                if session != now {
                    return true;
                }
                match done {
                    // Beebeeb made this change: an earlier refusal is no longer what a failed read is about.
                    Ok(()) => {
                        self.unmade = None;
                        self.settling.insert(id);
                    }
                    Err(kind) => {
                        log(format!("shared: a change was not made ({kind})"));
                        // A share with people says people; a link's id names none.
                        let half = if self.held.as_ref().is_some_and(|held| held.people.iter().any(|share| share.id == id)) {
                            Notice::PeopleChangedPartly
                        } else {
                            Notice::ChangedPartly
                        };
                        self.failed.insert(id, kind == ShareChangeError::Partly);
                        // Lists asked for by hand before this answer are not about it.
                        self.by_hand = false;
                        self.notice = Some(match kind {
                            ShareChangeError::AlreadyAccepted => Notice::AlreadyAccepted,
                            ShareChangeError::RequestOpen => Notice::RequestStillOpen,
                            ShareChangeError::Partly => half,
                            ShareChangeError::NotInFinder => Notice::NotOnThisPc,
                            _ => Notice::ChangeRefused,
                        });
                        self.unmade = Some(match kind {
                            ShareChangeError::Partly => half,
                            ShareChangeError::NotInFinder => Notice::NotOnThisPc,
                            _ => Notice::ChangeRefused,
                        });
                    }
                }
                // Nothing was drawn ahead of the answer: the lists change when Beebeeb's are read again.
                self.read();
            }
            Answer::Invited(share, asked, answer) => {
                self.inviting.remove(&share);
                // Sent under another session or account: dropped, nothing opens and nothing is read for it.
                if asked != stamp(&self.engine) {
                    return true;
                }
                let result = invite_result(&answer);
                if let InviteAnswer::PeerKeyChanged { invite_id } = &answer {
                    self.shared_safety_key_changed(&share, invite_id);
                }
                if let InviteAnswer::Refused(kind) = answer {
                    log(format!("shared: an invitation was not sent ({kind})"));
                }
                // The person is on the share now (a changed key's invite stays too, and so does one that could not be
                // finished): the lists are Beebeeb's again.
                if result.sent()
                    || result == InviteResult::KeyChanged
                    || matches!(answer, InviteAnswer::Unfinished { .. })
                {
                    self.read();
                }
                self.invite_answers.push_back((share, result));
            }
            Answer::Folders(session, folders) => {
                // Not the read that is out: `forget` took its place already.
                if self.folders_reading != Some(session) {
                    return false;
                }
                self.folders_reading = None;
                if session != now {
                    return false;
                }
                self.folders_here = Some(folders);
            }
            Answer::OnlyYoursSame(session) => {
                if self.only_yours_dropped(session, now) {
                    return true;
                }
                // Asked for by a press meanwhile: that one always asks Beebeeb.
                if std::mem::take(&mut self.only_yours_again) {
                    self.only_yours_start(None);
                }
                return false;
            }
            Answer::OnlyYours(session, result, notes) => {
                if self.only_yours_dropped(session, now) {
                    return true;
                }
                self.only_yours_last =
                    if result.is_ok() { notes.map(|notes| (Instant::now(), notes)) } else { None };
                // Read after every finished check: one that says the same draws the same.
                let mut moved = self.only_yours_failed != result.is_err();
                self.only_yours_failed = result.is_err();
                self.only_yours_unreached = result.as_ref().is_err_and(|kind| kind.asks_again());
                // One that began before it was asked for again does not count.
                if std::mem::take(&mut self.only_yours_again) {
                    self.only_yours_start(None);
                } else {
                    self.only_yours_rev += 1;
                }
                match result {
                    Ok(folders) => {
                        if self.only_yours != folders {
                            self.only_yours = folders;
                            self.only_yours_mark += 1;
                            moved = true;
                        }
                    }
                    Err(kind) => {
                        if kind != AccountCallError::NotSignedIn {
                            log(format!("shared: the files only you can open did not load ({kind})"));
                        }
                    }
                }
                // Whether one of them is shared by itself is in the lists: one read, unless they are here or on their way.
                if !self.only_yours.is_empty() && self.current().is_none() && self.reading.is_none() {
                    self.read();
                }
                return moved;
            }
            Answer::Shared(root, session, done) => {
                // Forgotten with its session. A session that was only written again is still the same person's: the
                // question waits for this answer.
                if self.sharing.as_ref() != Some(&(root.clone(), session)) {
                    return true;
                }
                self.sharing = None;
                match &done {
                    Ok(shared) => {
                        // The shared ones leave the list of what only you can open; what could
                        // not be shared stays.
                        if let Some(folder) = self.only_yours.iter_mut().find(|f| f.root_id == root) {
                            let shared: HashSet<&String> = shared.shared.iter().collect();
                            folder.items.retain(|item| !shared.contains(&item.id));
                            if folder.items.is_empty() {
                                self.only_yours.retain(|f| f.root_id != root);
                            }
                        }
                        self.only_yours_mark += 1;
                        self.dirty = true;
                    }
                    Err(kind) => log(format!("shared: sharing did not end well ({kind})")),
                }
                self.shared_answer = Some((root, done, self.only_yours_rev));
                // A send whose answer is not "ok" may have changed nothing: the list of what
                // only you can open is read again, so what is shown is Beebeeb's.
                self.only_yours_read();
            }
            Answer::Waived(session, done) => {
                if session != now {
                    return true;
                }
                if let Err(kind) = done {
                    log(format!("shared: not now was not recorded ({kind})"));
                }
                self.only_yours_read();
            }
        }
        true
    }

    /// The read of the files only the person can open that was out for `session` is in. `true`: its answer does not
    /// count.
    fn only_yours_dropped(&mut self, session: SessionGeneration, now: SessionGeneration) -> bool {
        // Not the read that is out: `forget` took its place already.
        if self.only_yours_reading != Some(session) {
            return true;
        }
        self.only_yours_reading = None;
        // The session was written again meanwhile, for the same person: what came is dropped, and read again.
        if session != now {
            self.only_yours_again = false;
            self.only_yours_read();
            return true;
        }
        false
    }

    /// Lays the folder names that came after the lists over the rows still waiting for one, or whose name did not open.
    fn name_folders(&mut self) {
        let Some(held) = self.held.as_mut() else {
            return;
        };
        let names = self.engine.shared_folder_names_known(held.session);
        for row in held.with_me.iter_mut().filter(|row| [OPENING_SHARED_FOLDER, ENCRYPTED_ITEM].contains(&row.name.as_str())) {
            if let Some(name) = held.invites.get(&row.id).and_then(|invite| names.get(invite)) {
                row.name = name.clone();
            }
        }
    }

        /// The member `person` of `share` in the current lists, when it is a person and not the owner.
    fn person_at(&self, share: &str, person: &str) -> Option<SessionGeneration> {
        let held = self.current()?;
        held.members
            .get(share)?
            .iter()
            .any(|m| m.id == person && m.access.is_some())
            .then_some(held.session)
    }
}

#[cfg(test)]
impl<C: CredentialStores> EngineSharedSource<C> {
    fn busy(&self) -> bool {
        self.reading.is_some() || !self.changing.is_empty() || !self.inviting.is_empty() || self.shared_safety_busy()
    }
}

impl<C: CredentialStores> SharedSource for EngineSharedSource<C> {
    fn rev(&self) -> Option<u64> {
        self.current().map(|_| self.rev)
    }
    fn retry(&mut self) {
        self.read_at = None;
        self.by_hand = self.engine.has_session();
        self.opened();
    }
    fn invitations(&self) -> Vec<Invitation> {
        self.current().map(|h| h.invitations.clone()).unwrap_or_default()
    }
    fn with_me(&self) -> Vec<Row> {
        self.current().map(|h| h.with_me.clone()).unwrap_or_default()
    }
    fn people_shares(&self) -> Vec<PeopleShare> {
        self.current().map(|h| h.people.clone()).unwrap_or_default()
    }
    fn links(&self) -> Vec<LinkShare> {
        self.current().map(|h| h.links.clone()).unwrap_or_default()
    }
    fn requests(&self) -> Vec<Request> {
        self.current().map(|h| h.requests.clone()).unwrap_or_default()
    }
    fn members(&self, share: &str) -> Vec<Member> {
        let mut members = self
            .current()
            .and_then(|h| h.members.get(share).cloned())
            .unwrap_or_default();
        self.shared_safety_overlay(&mut members);
        members
    }

    fn safety_wired(&self) -> bool {
        true
    }
    fn safety_start(&mut self, share: &str, person: &str, ask: SafetyAsk) -> bool {
        self.shared_safety_start(share, person, ask)
    }
    fn safety_state(&self, share: &str, person: &str) -> SafetyState {
        self.shared_safety_state(share, person)
    }
    fn safety_clear(&mut self, share: &str, person: &str) {
        self.shared_safety_clear(share, person)
    }
    fn key_changed_person(&self, share: &str) -> Option<String> {
        self.shared_safety_key_changed_person(share)
    }

    /// Sent once per press, for an invitation of the current session's lists. Nothing is drawn as accepted before
    /// Beebeeb answered: the card goes when the lists are read again after it. `false`: no such invitation, or its
    /// answer is still on its way.
    fn accept(&mut self, id: &str) -> bool {
        let Some(session) = self
            .current()
            .filter(|held| held.invitations.iter().any(|i| i.id == id))
            .map(|held| held.session)
        else {
            return false;
        };
        self.change(session, id, ShareChange::Accept { invite_id: id.into() })
    }

    /// Sent once per press, for a person (never the owner) of a share in the current session's lists. The row keeps
    /// what Beebeeb last said until Beebeeb confirmed the change and the lists were read again.
    fn set_access(&mut self, share: &str, person: &str, access: Access) -> bool {
        let Some(session) = self.person_at(share, person) else {
            return false;
        };
        self.change(
            session,
            person,
            ShareChange::SetAccess {
                invite_id: person.into(),
                can_edit: access == Access::Edit,
            },
        )
    }

    fn access_changing(&self, person: &str) -> bool {
        self.changing.contains(person) || self.settling.contains(person)
    }
    fn access_failed(&self, person: &str) -> bool {
        self.failed.contains_key(person)
    }
    fn access_failed_partly(&self, person: &str) -> bool {
        self.failed.get(person) == Some(&true)
    }

    /// Sent once per press (the view confirmed it, DW-0512b), for a person (never the owner) of a share in the
    /// current session's lists. The person stays in the rows until Beebeeb confirmed it and the lists were read
    /// again: access Beebeeb did not take away is never drawn as taken away.
    fn remove_access(&mut self, share: &str, person: &str) -> bool {
        let Some(session) = self.person_at(share, person) else {
            return false;
        };
        self.change(
            session,
            person,
            ShareChange::RemoveMember {
                invite_id: person.into(),
            },
        )
    }

    /// Sent once per press, for an invitation of the current session's lists (the web's Decline: the invitation
    /// leaves the inbox). The card goes when the lists are read again after Beebeeb answered.
    fn decline(&mut self, id: &str) -> bool {
        let Some(session) = self
            .current()
            .filter(|held| held.invitations.iter().any(|i| i.id == id))
            .map(|held| held.session)
        else {
            return false;
        };
        self.change(session, id, ShareChange::Decline { invite_id: id.into() })
    }

    // w17-shared-links (`shared_links.rs`).
    fn copy_row_link(&mut self, id: &str) -> bool {
        self.shared_links_copy_row_link(id)
    }
    fn change_link(&mut self, share_id: &str, change: LinkEdit) -> bool {
        self.shared_links_change_link(share_id, change)
    }
    fn change_request_expiry(&mut self, id: &str, hours: Option<u32>) -> bool {
        self.shared_links_change_request_expiry(id, hours)
    }

    // `shared_offline.rs`: sent once per press for a row of "Shared with me".
    fn keep_offline(&mut self, id: &str) -> bool {
        self.shared_offline_keep_offline(id)
    }

    /// Sent once per press: a share with people (cancels every invite of it) or a link (revokes every live link of
    /// the item). Both stay in the rows until Beebeeb answered and the lists were read again.
    fn stop_sharing(&mut self, id: &str) -> bool {
        let Some(held) = self.current() else {
            return false;
        };
        let session = held.session;
        let change = if held.people.iter().any(|p| p.id == id) {
            let invite_ids: Vec<String> = held
                .members
                .get(id)
                .into_iter()
                .flatten()
                .filter(|m| m.access.is_some())
                .map(|m| m.id.clone())
                .collect();
            if invite_ids.is_empty() {
                return false;
            }
            ShareChange::CancelInvites { invite_ids }
        } else if let Some(share_ids) = held.link_shares.get(id) {
            let share_ids = share_ids.iter().map(|(id, _)| id.clone()).collect();
            match held.folder_links.contains(id) {
                true => ShareChange::RevokeFolderLinks { share_ids },
                false => ShareChange::RevokeLinks { share_ids },
            }
        } else {
            return false;
        };
        self.change(session, id, change)
    }

    // `shared_leave.rs`: Leave a share someone made with the person; where a row points.
    fn leave(&mut self, id: &str) -> bool {
        self.shared_leave(id)
    }

    fn can_leave(&self, id: &str) -> bool {
        self.routes().leave == Some(true) || self.current().is_some_and(|held| held.claimed.contains(id))
    }
    fn can_copy_link(&self, id: &str) -> bool {
        self.current().is_some_and(|held| !held.no_copy.contains(id))
    }
    fn can_change_link(&self, id: &str) -> bool {
        self.routes().link_change == Some(true) && self.current().is_some_and(|held| !held.folder_links.contains(id))
    }
    fn can_change_request_expiry(&self) -> bool {
        self.routes().request_expiry == Some(true)
    }

    fn target_of(&self, id: &str) -> Option<RowTarget> {
        self.shared_target_of(id)
    }

    /// Sent once per press, for an open request of the current session's lists.
    fn close_request(&mut self, id: &str) -> bool {
        let Some(session) = self
            .current()
            .filter(|held| {
                held.requests
                    .iter()
                    .any(|r| r.id == id && r.state == RequestState::Open)
            })
            .map(|held| held.session)
        else {
            return false;
        };
        self.change(session, id, ShareChange::CloseRequest { request_id: id.into() })
    }

    /// "Remove from my list": the server's HIDE (the row stays there with its key, so what arrived can still be
    /// opened), never the DELETE route that destroys the key. A request that is still open answers 409
    /// ("Close the request first."). The row leaves when the lists are read again after the answer.
    fn remove_request(&mut self, id: &str) -> bool {
        let Some(session) = self
            .current()
            .filter(|held| held.requests.iter().any(|r| r.id == id))
            .map(|held| held.session)
        else {
            return false;
        };
        self.change(session, id, ShareChange::HideRequest { request_id: id.into() })
    }

    /// Sent once per press, on a worker, under the session and account of the press. `share` is an item's id (one not
    /// shared with anyone yet too: the engine decides whether it is the account's own). `false`: nothing typed, an
    /// invitation for this share still on its way, no session, or no worker could start; nothing was sent.
    fn start_invite(&mut self, share: &str, email: &str) -> bool {
        let email = email.trim();
        if email.is_empty() || self.inviting.contains(share) || !self.engine.has_session() {
            return false;
        }
        let asked = stamp(&self.engine);
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let (sent_for, address) = (share.to_string(), email.to_string());
        let started = std::thread::Builder::new().name("shared-invite".into()).spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine.invite_for(asked.0, &sent_for, &address)
            }))
            .unwrap_or(InviteAnswer::Refused(InviteRefused::Failed));
            let _ = answers.send(Answer::Invited(sent_for, asked, answer));
            engine.wake_host();
        });
        if started.is_err() {
            log("shared: could not start a thread for an invitation");
            return false;
        }
        self.inviting.insert(share.to_string());
        self.dirty = true;
        true
    }

    fn invite_answer(&mut self) -> Option<(String, InviteResult)> {
        self.invite_answers.pop_front()
    }

    fn only_yours(&self) -> &[OnlyYours] {
        &self.only_yours
    }

    fn shared_by_itself(&self, id: &str) -> Option<bool> {
        self.current()?.shared_by_itself(id, chrono::Utc::now().timestamp())
    }

    fn only_yours_read(&mut self) -> bool {
        if !self.engine.has_session() {
            return false;
        }
        if self.only_yours_reading.is_some() {
            self.only_yours_again = true;
        } else {
            self.only_yours_start(None);
        }
        true
    }

    /// Beebeeb is asked only when something was noted here since the last good read, or a noted item was sent, moved or
    /// got its key record, or when that is older than [`CHECK_ANYWAY`].
    fn only_yours_check(&mut self) {
        if !self.engine.has_session() {
            return;
        }
        if self.only_yours_reading.is_some() {
            self.only_yours_again = true;
            return;
        }
        let quiet = self.only_yours_last.filter(|(at, _)| at.elapsed() < CHECK_ANYWAY).map(|(_, notes)| notes);
        self.only_yours_start(quiet);
    }

    fn only_yours_rev(&self) -> u64 {
        self.only_yours_rev
    }

    fn only_yours_reading(&self) -> bool {
        self.only_yours_reading.is_some()
    }

    fn only_yours_failed(&self) -> bool {
        self.only_yours_failed
    }

    fn only_yours_mark(&self) -> Option<u64> {
        Some(self.only_yours_mark)
    }

    /// One folder at a time.
    fn share_these(&mut self, root_id: &str, item_ids: &[String], shown: &OnlyYours) -> bool {
        if self.sharing.is_some() {
            return false;
        }
        let session = self.engine.session_turn();
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let (root, items, shown) = (root_id.to_string(), item_ids.to_vec(), shown.clone());
        let started = std::thread::Builder::new().name("shared-share-these".into()).spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                engine.share_these(session, &root, &items, &shown)
            }))
            // Something broke halfway: what went is not known here.
            .unwrap_or_else(|_| {
                Ok(Shared {
                    shared: Vec::new(),
                    not_shared: Vec::new(),
                    unknown: items,
                    incomplete: true,
                    dropped: true,
                })
            });
            let _ = answers.send(Answer::Shared(root, session, done));
            engine.wake_host();
        });
        if started.is_err() {
            log("shared: could not start a thread for sharing");
            return false;
        }
        self.sharing = Some((root_id.to_string(), session));
        self.dirty = true;
        true
    }

    fn only_yours_not_now(&mut self, root_id: &str, item_ids: &[String]) -> bool {
        let session = self.engine.session_turn();
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let (root, items) = (root_id.to_string(), item_ids.to_vec());
        let started = std::thread::Builder::new().name("shared-not-now".into()).spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.not_now(session, &root, &items)))
                .unwrap_or(Err(ShareRefused::Refused));
            let _ = answers.send(Answer::Waived(session, done));
            engine.wake_host();
        });
        if started.is_err() {
            log("shared: could not start a thread for not now");
            return false;
        }
        // The list here says so at once; the read after the answer says what was written down.
        if let Some(folder) = self.only_yours.iter_mut().find(|folder| folder.root_id == root_id) {
            let answered: HashSet<&String> = item_ids.iter().collect();
            for item in folder.items.iter_mut().filter(|item| answered.contains(&item.id)) {
                item.not_now = true;
            }
        }
        self.only_yours_mark += 1;
        self.dirty = true;
        true
    }

    fn take_shared_answer(&mut self) -> Option<(String, Result<Shared, ShareRefused>, u64)> {
        self.shared_answer.take()
    }

    /// Read on a worker, one at a time: a second press while one is out gets that one's answer.
    fn ask_folders(&mut self) {
        let session = self.engine.session_turn();
        self.folders_here = None;
        if self.folders_reading == Some(session) {
            return;
        }
        let (engine, answers) = (self.engine.clone(), self.answers.clone());
        let started = std::thread::Builder::new().name("shared-folders".into()).spawn(move || {
            let folders = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| top_folders(&engine)))
                .unwrap_or_default();
            let _ = answers.send(Answer::Folders(session, folders));
            engine.wake_host();
        });
        self.folders_reading = started.is_ok().then_some(session);
        if started.is_err() {
            log("shared: could not start a thread for the folders of a request");
        }
    }

    fn take_folders(&mut self) -> Option<Vec<(String, String)>> {
        self.folders_here.take()
    }

    fn create_request(&mut self, form: RequestForm) -> bool {
        self.shared_requests_create(form)
    }

    fn take_link(&mut self) -> Option<LinkText> {
        self.shared_links_take_link().or_else(|| self.shared_requests_take_link())
    }

    fn loaded(&self) -> Loaded {
        if !self.engine.has_session() {
            Loaded::SignedOut
        } else if self.current().is_some() {
            Loaded::Ready
        } else {
            self.loaded
        }
    }

    fn opened(&mut self) {
        if !self.engine.has_session() {
            return;
        }
        self.asked = true;
        self.only_yours_read();
        let fresh = self.current().is_some() && self.read_at.is_some_and(|at| at.elapsed() < FRESH_FOR);
        if !fresh {
            self.read();
        }
    }

    fn unreached(&self) -> bool {
        (self.unreached && self.wants_the_lists() && self.reading.is_none()) || (self.only_yours_unreached && self.only_yours_reading.is_none())
    }

    /// A finished check: the lists on the screen are read again, and those used behind another section once they are older
    /// than [`BEHIND_FOR`]. Lists that are not here yet are read once, so that the section opens on them; later the next
    /// opening reads.
    fn refresh(&mut self, shown: bool) {
        if !self.engine.has_session() {
            return;
        }
        if self.current().is_none() {
            // Beebeeb was just reached: one that answered with an error is left to the next opening.
            if self.reading.is_none() && matches!(self.loaded, Loaded::Loading | Loaded::Offline) {
                self.read();
            }
        } else if !self.wants_the_lists() {
            self.read_at = None;
        } else if shown || self.read_at.is_none_or(|at| at.elapsed() >= BEHIND_FOR) {
            self.read();
        }
    }

    fn pump(&mut self) -> Pumped {
        let mut changed = std::mem::take(&mut self.dirty);
        // The session moved on since the lists were read: they go now, on the window's side.
        if self.held.is_some() && self.current().is_none() {
            // Only written again: the question about files only the person can open, and a share on its way, go on. So
            // do lists somebody looked at: they are read again for the session as it is now.
            if self.engine.has_session() {
                let looked_at = self.asked;
                self.forget_the_lists();
                if looked_at {
                    self.asked = true;
                    self.read();
                }
            } else {
                self.forget();
            }
            self.dirty = false;
            changed = true;
        }
        while let Ok(answer) = self.inbox.try_recv() {
            changed |= self.take_in(answer);
        }
        changed |= self.shared_safety_pump();
        let notice = self.notice.take();
        let shared_answered = self.shared_answer.is_some();
        Pumped {
            changed: changed || notice.is_some() || !self.invite_answers.is_empty() || shared_answered,
            busy: self.reading.is_some()
                || !self.changing.is_empty()
                || !self.inviting.is_empty()
                || self.only_yours_reading.is_some()
                || self.sharing.is_some()
                || self.shared_safety_busy(),
            notice,
        }
    }

    fn forget(&mut self) {
        self.forget_the_lists();
        self.only_yours.clear();
        self.only_yours_mark += 1;
        self.only_yours_reading = None;
        self.only_yours_again = false;
        self.only_yours_rev = 0;
        self.only_yours_failed = false;
        self.only_yours_unreached = false;
        self.only_yours_last = None;
        self.folders_reading = None;
        self.folders_here = None;
        self.sharing = None;
        self.shared_answer = None;
    }
}

/// The account's top-level folders from this PC's copy of the list, by name; none when the list cannot be read yet.
/// Blocks: a worker's.
fn top_folders<C: CredentialStores>(engine: &Engine<C>) -> Vec<(String, String)> {
    use beebeeb_engine::drive_v2::model::{self, Sort};
    let read = |db: &beebeeb_engine::state_db::StateDb| {
        model::children_of(db, None, Sort::default(), 0, usize::MAX)
            .map(|(rows, _)| rows)
            .unwrap_or_default()
    };
    let rows = engine
        .local_state()
        .and_then(|state| state.with(read))
        .unwrap_or_default();
    rows.into_iter()
        .filter(|row| row.is_folder)
        .map(|row| (row.id, row.name))
        .collect()
}

/// A Mac: which of the kept ids Finder has not brought here yet, by the mark the Files list gives the same row. Elsewhere
/// none. Blocks: a worker's.
fn not_here_yet<C: CredentialStores>(engine: &Engine<C>, kept: &HashSet<String>) -> HashSet<String> {
    if !cfg!(all(target_os = "macos", not(test))) || kept.is_empty() {
        return HashSet::new();
    }
    let ids: Vec<String> = kept.iter().cloned().collect();
    // Not read: no copy is claimed.
    let Ok(marks) = super::files::FilesEngine::states_of(engine, &ids) else {
        return kept.clone();
    };
    ids.into_iter()
        .zip(marks)
        .filter(|(_, mark)| matches!(mark, Some(Some(word)) if word == "keeping"))
        .map(|(id, _)| id)
        .collect()
}

/// A with-me row whose id the engine named as kept on this PC is drawn as available offline, or as not on this Mac yet
/// while Finder has not brought it (`waiting`); every other row stays "no claim". Nothing here reads anything: the sets are
/// the engine's answers.
pub(crate) fn mark_kept(held: &mut Held, kept: &HashSet<String>, waiting: &HashSet<String>) {
    for row in &mut held.with_me {
        if kept.contains(&row.id) {
            row.pc = Some(if waiting.contains(&row.id) { PcState::Keeping } else { PcState::AvailableOffline });
        }
    }
}

/// The engine's overview as the view's lists. Nothing here reads anything.
pub(crate) fn held_of(overview: SharesOverview, now: DateTime<Local>) -> Held {
    let kind = |is_folder: bool, name: &str| kind_of(is_folder, mime_for_name(name));
    let date = |stamp: &str| seconds_of(stamp).map(|at| when(at, now)).unwrap_or_default();
    let (mut invitations, mut with_me) = (Vec::new(), Vec::new());
    let mut invites = HashMap::new();
    let mut claimed = HashSet::new();
    for item in overview.incoming {
        if item.claimed {
            claimed.insert(item.item_id.clone());
        }
        if !item.waiting {
            invites.insert(item.item_id.clone(), item.invite_id.clone());
        }
        let row = Row {
            id: item.item_id,
            kind: kind(item.is_folder, &item.name),
            date: if item.waiting {
                String::new()
            } else {
                date(&item.shared_at)
            },
            size: if item.is_folder {
                String::new()
            } else {
                crate::source::format_size(item.size_bytes.max(0))
            },
            extra: Extra::Person {
                initials: initial_of(&item.from_email),
                name: item.from_email.clone(),
                hue: 'e',
            },
            // Whether it is on this PC is not known here: no claim.
            pc: None,
            newer_not_opened: false,
            bytes: (!item.is_folder).then(|| item.size_bytes.max(0) as u64),
            at: seconds_of(&item.shared_at),
            name: item.name,
        };
        if item.waiting {
            let what = if item.is_folder { "folder" } else { "file" };
            invitations.push(Invitation {
                id: item.invite_id,
                name: row.name.clone(),
                kind: row.kind,
                from_line: format!("{} wants to share this {what}", item.from_email),
                row,
            });
        } else {
            with_me.push(row);
        }
    }
    let owner = overview.owner_email.unwrap_or_default();
    let (mut people, mut members) = (Vec::new(), HashMap::new());
    for share in overview.by_me {
        let mut rows = vec![Member {
            id: OWNER.into(),
            name: owner.clone(),
            initials: initial_of(&owner),
            hue: 'a',
            email: owner.clone(),
            access: None,
            you: true,
            invited: false,
            compared: false,
            pronoun: Pronoun::They,
        }];
        rows.extend(share.members.into_iter().map(member_of));
        let (names, avatars, pending) = people_line(&rows[1..]);
        people.push(PeopleShare {
            kind: kind(share.is_folder, &share.name),
            id: share.item_id.clone(),
            name: share.name,
            names,
            people: avatars,
            pending,
            contents: None,
        });
        members.insert(share.item_id, rows);
    }
    let mut link_shares = HashMap::new();
    let mut link_items = HashMap::new();
    let mut folder_links = HashSet::new();
    let mut bundles = HashSet::new();
    let mut no_copy = HashSet::new();
    let links = overview
        .links
        .into_iter()
        .map(|link| {
            let ends = |one: OneLink| (one.share_id, one.expires_at.as_deref().and_then(seconds_of));
            link_shares.insert(link.share_id.clone(), link.links.into_iter().map(ends).collect());
            link_items.insert(link.share_id.clone(), link.item_id.clone());
            if link.folder_link {
                folder_links.insert(link.share_id.clone());
            }
            if link.bundle {
                bundles.insert(link.share_id.clone());
            }
            let expiry = link.expires_at.as_deref().and_then(seconds_of);
            let expired = expiry.is_some_and(|at| at <= now.timestamp());
            if link.folder_link || link.bundle || expired {
                no_copy.insert(link.share_id.clone());
            }
            let mut line = match expiry {
                None => "No expiry".to_string(),
                Some(at) if expired => format!("Expired {}", day(at)),
                Some(at) => expires_in(at - now.timestamp()),
            };
            if link.has_password && !expired {
                line.push_str(", with password");
            }
            LinkShare {
                kind: kind(link.is_folder, &link.name),
                id: link.share_id,
                name: link.name,
                line,
                expired,
                has_password: link.has_password,
            }
        })
        .collect();
    let mut request_folders = HashMap::new();
    let requests = overview
        .requests
        .into_iter()
        .map(|r| {
            if let Some(folder) = &r.target_folder_id {
                request_folders.insert(r.id.clone(), folder.clone());
            }
            let expiry = r.expires_at.as_deref().and_then(seconds_of);
            let state = match expiry {
                _ if r.closed => RequestState::Closed,
                Some(at) if at <= now.timestamp() => RequestState::Expired,
                _ => RequestState::Open,
            };
            let mut line = match (r.files_received, r.max_files) {
                (0, _) => "No files".to_string(),
                (n, Some(max)) => format!("{n} of {max} files"),
                (1, None) => "1 file".to_string(),
                (n, None) => format!("{n} files"),
            };
            match (state, expiry) {
                (RequestState::Expired, Some(at)) => line.push_str(&format!(" \u{00B7} Expired {}", day(at))),
                (RequestState::Open, Some(at)) => line.push_str(&format!(" \u{00B7} Expires {}", day(at))),
                _ => {}
            }
            Request {
                id: r.id,
                title: r.title,
                line,
                state,
            }
        })
        .collect();
    Held {
        session: overview.session,
        invitations,
        with_me,
        people,
        members,
        links,
        link_shares,
        folder_links,
        bundles,
        no_copy,
        link_items,
        requests,
        invites,
        claimed,
        request_folders,
    }
}

/// The engine's answer as the view's, with the words a refusal shows (no key, address or name in any of them).
fn invite_result(answer: &InviteAnswer) -> InviteResult {
    match answer {
        InviteAnswer::Shared { .. } => InviteResult::HasAccess,
        InviteAnswer::Invited { .. } => InviteResult::Sent,
        InviteAnswer::AwaitingApproval { .. } => InviteResult::WaitingForApproval,
        InviteAnswer::PeerKeyChanged { .. } => InviteResult::KeyChanged,
        // A claimed invite that stays (its key never went over, and it could not be withdrawn): never "nothing was
        // shared" (review of desktop#424).
        InviteAnswer::Unfinished {
            approval_sent: true, ..
        } => InviteResult::Refused(UNFINISHED_UNCONFIRMED),
        InviteAnswer::Unfinished { .. } => InviteResult::Refused(UNFINISHED),
        InviteAnswer::Refused(kind) => InviteResult::Refused(refusal_words(*kind)),
    }
}

/// What the invite dialog says when they accepted, but the key never went over and the invite could not be withdrawn.
pub(crate) const UNFINISHED: &str = "They accepted, but Beebeeb couldn\u{2019}t finish sharing and the invitation is still open. They can\u{2019}t open anything yet. Cancel it in Shared, then invite them again.";

/// What the invite dialog says when the approval was sent and its answer was lost, and the invite could not be
/// withdrawn either: Beebeeb cannot say whether they can open it now.
pub(crate) const UNFINISHED_UNCONFIRMED: &str = "Beebeeb couldn\u{2019}t confirm whether they can open it yet. They may already be able to. Check Shared, and cancel it there if you didn\u{2019}t mean to share.";

/// What the invite dialog says for a refusal. Every one ends in what was (not) done.
pub(crate) fn refusal_words(kind: InviteRefused) -> &'static str {
    match kind {
        InviteRefused::AlreadyOnIt => "They\u{2019}re on this share already.",
        InviteRefused::NotYours => "Only items in your own files can be shared with people. Nothing was shared.",
        InviteRefused::FolderNeedsUpgrade => {
            "This folder\u{2019}s sharing needs an update this version can\u{2019}t make yet. Nothing was shared."
        }
        InviteRefused::FolderKeyUnverified => {
            "Beebeeb couldn\u{2019}t confirm this folder\u{2019}s key, so nothing was shared."
        }
        InviteRefused::InvalidEmail => "That isn\u{2019}t an email address Beebeeb can send to. Nothing was shared.",
        InviteRefused::SharedFoldersFlagUnknown => {
            "Couldn\u{2019}t check whether folder sharing is on. Nothing was shared. Try again in a moment."
        }
        InviteRefused::Offline => "Can\u{2019}t reach Beebeeb. Nothing was shared.",
        InviteRefused::SessionEnded => "Your session ended. Sign in again to share. Nothing was shared.",
        InviteRefused::Failed => "Couldn\u{2019}t send the invitation. Nothing was shared.",
    }
}

fn member_of(member: ShareMember) -> Member {
    Member {
        id: member.invite_id,
        name: member.email.clone(),
        initials: initial_of(&member.email),
        hue: 'e',
        access: Some(if member.can_edit { Access::Edit } else { Access::View }),
        you: false,
        invited: !member.accepted,
        // The engine's trust read is laid over it when the lists are handed out (`shared_safety.rs`).
        compared: false,
        pronoun: Pronoun::They,
        email: member.email,
    }
}

/// A share's row in By me from its people (the owner left out): their names, their avatars, and whether nobody has
/// accepted yet.
fn people_line(others: &[Member]) -> (String, Vec<Person>, bool) {
    (
        others.iter().map(|m| m.name.as_str()).collect::<Vec<_>>().join(", "),
        others
            .iter()
            .map(|m| Person {
                initials: m.initials.clone(),
                hue: m.hue,
            })
            .collect(),
        others.iter().all(|m| m.invited),
    )
}

/// The initial of an address: its first letter or digit.
fn initial_of(email: &str) -> String {
    email
        .chars()
        .find(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_default()
}

/// A day as the board writes it in a line: "3 Oct".
fn day(seconds: i64) -> String {
    DateTime::from_timestamp(seconds, 0)
        .map(|at| at.with_timezone(&Local).format("%-d %b").to_string())
        .unwrap_or_default()
}

fn expires_in(seconds: i64) -> String {
    match (seconds + 86_399) / 86_400 {
        ..=1 => "Expires within a day".to_string(),
        days => format!("Expires in {days} days"),
    }
}
