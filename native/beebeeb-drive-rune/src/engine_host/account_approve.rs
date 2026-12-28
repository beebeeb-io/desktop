//! Approving a sign-in from another device (DW-A12 to DW-A17), on the real engine. Part of
//! [`EngineAccountSource`] (`account.rs`). The rules and the crypto are core's, run by the engine
//! (`beebeeb_engine::app::bindings::approve_sign_in`); this file binds them to the window.
//!
//! Two ways, by the code the other device shows. A code of 8 takes the account's password too, and its request is asked
//! of Beebeeb again for a second try. A code of 12 takes no password (core proves the account's key), and it is asked
//! once: a request found with it is used again, and a lookup that is out is joined by a second press of the same code.
//!
//! In order:
//! - The code page and the review (DW-A12, DW-A13): `find_sign_in_request` asks the engine for the request a code names
//!   ([`Engine::find_sign_in_request_for`]); the page's press does it on a worker (`account_approve_look_up`) and the
//!   window's poll takes the answer in: within the engine client's 30 s, or about a minute for a code of 12, which
//!   waits for the other device. A code this PC already holds is answered from that request with no network, and the
//!   review never asks Beebeeb whether a typed code is its own (`account_approve_is_code_of`): Beebeeb counts every
//!   miss as a guess. Each request found gets an id of this PC's own (`req-<n>`), never derived from the code.
//! - Approve (DW-A14): the press stamps the session and the account. Nothing is asked while a person's call may not
//!   run (a locked screen, a closed vault, another session: [`Engine::sign_in_approval_allowed_for`]) or, with a code
//!   of 8, for an empty password. Windows Hello is asked FIRST, with its own line ([`APPROVE_REASON`]); the password
//!   and the code wait in wiped buffers while the prompt is up, and nothing leaves this PC before Windows says "verified". Then a worker
//!   runs the engine's approval ([`Engine::approve_sign_in_for`]: core's step-up, the claim, and the relay that core
//!   seals to the other device's key; with a code of 12 the proof of the key and the sealed keys). Windows
//!   Hello not set up on this PC: no approval (it says so).
//! - `approval_answer` hands each ending out once, with its request's id; an ending, or a Windows Hello answer, that
//!   comes under another session or account is dropped, and a prompt still up for one is taken away. One exception:
//!   an approval whose keys left (approved, or not known) and that ended under another turn of the SAME account (a
//!   lock while it ran) is kept, and said as a toast once the window is open again on an account page: the review it
//!   was for ended with the lock, and the other device is signed in all the same. A sign-out, a closed vault or
//!   another account wipes it unsaid (as `account_twofactor.rs` does with backup codes).
//! - A retry with a code of 8 after an approval that did not get as far as the claim asks Beebeeb for the code's
//!   request again, and goes on only when that request is the one the review shows (Beebeeb's facts, the expiry included, are the same);
//!   another one ends the review as expired, with no prompt and nothing sent.
//!   `cancel_approval` while Windows Hello is up takes the prompt away, wipes the password and claims nothing; once
//!   Windows said "verified" the approval is on its way and cannot be recalled.
//! - Deny (DW-A16): core's denial, on a worker as the lookup (`account_approve_deny`). When Beebeeb says the request is
//!   gone while this PC's own approval of it is on its way, the approval's ending says which it was. Expiry (DW-A17):
//!   `sign_in_request_gone` reads the request's own expiry, with no network; a timer wakes the window when it passes.
//!
//! Must not: log the code, the password, a request's facts or a server's words (only fixed words); keep the password
//! after the prompt answered; send anything before Windows Hello verified.

use std::collections::VecDeque;
use std::sync::Mutex;

use beebeeb_engine::app::bindings::approve_sign_in::{
    ApproveError, DenyHandle, FoundRequest, RequestFacts, same_long_code,
};
use beebeeb_engine::signin::gate::GateState;
use zeroize::Zeroizing;

use crate::engine_host::hello::{HelloCancel, HelloPrompter, HelloResult, NoHello, WindowHello};
use crate::frames::account::approve::Reported;

use super::*;

/// The line Windows shows in its prompt for an approval.
pub const APPROVE_REASON: &str = "Sign in a new device";
/// How many requests found by code are held at most, for one session and account: the newest.
const HELD_AT_MOST: usize = 4;
/// How long a Deny waits for this PC's own approval of the same request to answer, when Beebeeb says the request
/// is gone (the approval's requests are bounded by the engine client's 30 s each).
const APPROVAL_SETTLES_WITHIN: Duration = Duration::from_secs(35);
/// The products a request can name; anything else is drawn as this app's product (`SignInRequest::bounded`).
const PRODUCTS: [&str; 5] = ["Drive", "Pass", "VPN", "Chat", "Mail"];
/// The toast after the unlock, for an approval that went through while the window's review had ended (a lock).
pub const APPROVED_LATE: &str = "The sign-in you approved went through. That device is signed in.";
/// The toast after the unlock, for an approval whose keys left with no answer that said how it ended.
pub const UNKNOWN_LATE: &str =
    "Couldn't confirm the sign-in you approved. Devices and sessions shows whether that device is signed in.";

/// A request found by its code, for the session and account of the lookup.
struct Held {
    id: String,
    made_for: Stamp,
    shown: SignInRequest,
    /// Core's request: taken by the approval when Windows Hello verified. One with a code of 12 stays here beside it.
    found: Option<FoundRequest>,
    /// The code, for a Deny (a worker borrows it) and for answering the same code again without asking Beebeeb.
    deny: Arc<DenyHandle>,
    /// When the request runs out (Unix seconds), when Beebeeb's time read.
    expires_at: Option<i64>,
    /// What Beebeeb said about the request at the lookup the review shows: a retry's lookup must say the same.
    facts: RequestFacts,
}

/// An approval that was begun. Until Windows Hello has answered it holds what the approval needs; once Windows said
/// "verified" it holds nothing (the worker has it).
struct Begun {
    id: String,
    made_for: Stamp,
    /// The number of the Windows Hello prompt it asks (a retry's lookup before it has the same one): an answer of an
    /// earlier prompt (one taken away, for the same request) is never this one's.
    prompt: u64,
    waiting: Option<Waiting>,
}

/// What waits for Windows Hello: the typed code, the password and the prompt's way out. Wiped on drop.
struct Waiting {
    typed: Zeroizing<String>,
    password: Zeroizing<Vec<u8>>,
    cancel: Option<HelloCancel>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        // A prompt that is still up when what it guards goes: taken away (never from inside its own answer: the
        // answer only sends down the channel).
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

/// A denial that is out.
struct Denying {
    id: String,
    made_for: Stamp,
    /// Since when Beebeeb says the request is gone, while this PC's own approval of it is still on its way.
    gone: Option<Instant>,
}

/// What the prompt's thread and the workers send back.
enum Inner {
    Found {
        serial: u64,
        made_for: Stamp,
        result: Result<FoundRequest, ApproveError>,
    },
    /// The request of a retry, asked for again; `prompt` as in [`Begun`].
    Again {
        id: String,
        made_for: Stamp,
        prompt: u64,
        result: Result<FoundRequest, ApproveError>,
    },
    Denied {
        id: String,
        made_for: Stamp,
        result: Result<(), ApproveError>,
    },
    Hello {
        id: String,
        made_for: Stamp,
        prompt: u64,
        result: HelloResult,
    },
    Approved {
        id: String,
        made_for: Stamp,
        result: Result<(), ApproveError>,
    },
}

/// What this file keeps between a press and its answer. The adapter holds one (`EngineAccountSource::account_approve`).
pub(super) struct ApproveCalls {
    held: Vec<Held>,
    next_id: u64,
    /// Counts the Windows Hello prompts asked.
    prompts: u64,
    begun: Option<Begun>,
    /// Endings to hand out, oldest first, each with the stamp it was made under.
    ready: VecDeque<(Stamp, String, Approval)>,
    /// Requests this PC's own approval got through: a Deny after it says so.
    approved_here: Vec<(Stamp, String)>,
    /// An approval whose keys left (`Approved` or `Unknown`) that ended under another turn of the same account: said
    /// as a toast once the window is open again (`account_approve_tell_late`). Wiped unsaid for another account, a
    /// sign-out or a closed vault.
    late: Option<(Stamp, Approval)>,
    /// The number of the lookup that was started last.
    lookups: u64,
    /// The look-ups that are out: the number, the stamp and the typed code of each.
    asking: Vec<(u64, Stamp, Zeroizing<String>)>,
    /// The look-up whose answer the page waits for, and that answer until the page takes it.
    awaited: u64,
    looked: Option<Lookup>,
    /// The denial that is out, and how the last one ended until the page takes it.
    denying: Option<Denying>,
    denied: Option<(String, Denial)>,
    hello: Box<dyn HelloPrompter>,
    tx: mpsc::Sender<Inner>,
    rx: mpsc::Receiver<Inner>,
}

impl Default for ApproveCalls {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            held: Vec::new(),
            next_id: 0,
            prompts: 0,
            begun: None,
            ready: VecDeque::new(),
            approved_here: Vec::new(),
            late: None,
            lookups: 0,
            asking: Vec::new(),
            awaited: 0,
            looked: None,
            denying: None,
            denied: None,
            // No prompt until the shell hands one over (`with_approval_window`): no approval either.
            hello: Box::new(NoHello),
            tx,
            rx,
        }
    }
}

impl ApproveCalls {
    /// Everything that is not of the session and account `now`: dropped. A prompt still up for another session is
    /// taken away (dropping its `Waiting`), and its password wiped.
    fn forget_other(&mut self, now: &Stamp) {
        self.held.retain(|held| held.made_for == *now);
        if self.begun.as_ref().is_some_and(|begun| begun.made_for != *now) {
            self.begun = None;
        }
        self.asking.retain(|(_, made_for, _)| made_for == now);
        self.ready.retain(|(made_for, _, _)| made_for == now);
        self.approved_here.retain(|(made_for, _)| made_for == now);
    }

    fn held(&self, id: &str, now: &Stamp) -> Option<&Held> {
        self.held.iter().find(|held| held.id == id && held.made_for == *now)
    }

    fn say(&mut self, made_for: Stamp, id: &str, answer: Approval) {
        self.ready.push_back((made_for, id.to_owned(), answer));
    }

    /// Takes an ending of this PC's approval of `id` that is ready: `Approved` (or not known) means a Deny came too
    /// late.
    fn took_approved(&mut self, id: &str, now: &Stamp) -> bool {
        let before = self.ready.len();
        self.ready.retain(|(made_for, of, answer)| {
            !(made_for == now && of == id && matches!(answer, Approval::Approved | Approval::Unknown))
        });
        let here = self
            .approved_here
            .iter()
            .any(|(made_for, of)| made_for == now && of == id);
        self.ready.len() != before || here
    }
}

/// Whether an ending made under `made_for` is still kept to be said under `now`: the same account (named), and its
/// session open (`open`: in memory and not held as ended). A screen lock keeps it; a sign-out, a closed vault or
/// another account does not.
pub(super) fn keeps_late(made_for: &Stamp, now: &Stamp, open: bool) -> bool {
    open && made_for.1.is_some() && made_for.1 == now.1
}

/// How an approval's ending reads on the screen.
fn approval_of(result: Result<(), ApproveError>) -> Approval {
    match result {
        Ok(()) => Approval::Approved,
        Err(ApproveError::Expired | ApproveError::NotFound) => Approval::Expired,
        Err(ApproveError::AlreadyHandled) => Approval::AlreadyHandled,
        Err(ApproveError::WrongPassword) => Approval::WrongPassword,
        Err(ApproveError::Offline) => Approval::Offline,
        Err(ApproveError::Unknown) => Approval::Unknown,
        // This PC refused before the keys left (a lock, a sign-out, another sign-in; before the claim or, after it,
        // before the relay): nothing was approved. Back to the review.
        Err(ApproveError::NotSignedIn | ApproveError::Locked) => Approval::Cancelled,
        Err(
            ApproveError::SessionEnded | ApproveError::RateLimited(_) | ApproveError::Refused | ApproveError::WrongCode,
        ) => Approval::Refused,
    }
}

/// The product `client` names: the client itself ("drive"), or its first word ("Drive for Mac").
fn product_of(client: Option<&str>) -> Option<&'static str> {
    let first = client?.trim().split(' ').next()?;
    PRODUCTS
        .into_iter()
        .find(|product| product.eq_ignore_ascii_case(first))
}

/// The request as the screen may show it: every string bounded by `SignInRequest::bounded`. The country is the
/// two-letter code Beebeeb measured (as Devices and sessions shows it), never more; the time is this PC's. `long`: found
/// with a code of 12, which any app of Beebeeb can show; without a known product the request is for Beebeeb itself.
fn shown_of(id: &str, facts: &RequestFacts, long: bool) -> SignInRequest {
    let client = facts.client.as_deref().map(str::trim).unwrap_or_default();
    let known: Option<&str> = product_of(Some(client));
    // The product's own name when the client is just that, else all it says ("Drive for Mac").
    let app_name = known
        .filter(|product| product.eq_ignore_ascii_case(client))
        .unwrap_or(client);
    let product = known.or(long.then_some("Beebeeb"));
    let app = match facts.client_version.as_deref() {
        Some(version) if !app_name.is_empty() => format!("{app_name} {version}"),
        _ => app_name.to_owned(),
    };
    let device = facts
        .device_name
        .clone()
        .or_else(|| facts.os.clone())
        .unwrap_or_default();
    let country = facts
        .country
        .as_deref()
        .map(|code| code.trim().to_ascii_uppercase())
        .filter(|code| code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()))
        .unwrap_or_default();
    let asked_at = chrono::DateTime::parse_from_rfc3339(&facts.requested_at)
        .map(|at| at.with_timezone(&chrono::Local).format("%H:%M:%S").to_string())
        .unwrap_or_default();
    SignInRequest::bounded(Reported {
        id,
        product: product.unwrap_or_default(),
        device: &device,
        app: &app,
        country: &country,
        address: &facts.address,
        asked_at: &asked_at,
        // Beebeeb does not say whether the account was seen in that country before: never claimed.
        unusual_place: false,
    })
}

impl<C: CredentialStores + 'static> EngineAccountSource<C> {
    /// The source with its own Windows Hello prompter for approvals (tests: a fake one).
    pub fn with_approval_hello(mut self, hello: Box<dyn HelloPrompter>) -> Self {
        self.account_approve.hello = hello;
        self
    }

    /// The source with the main window's Windows Hello prompt for approvals, with its own line
    /// ([`APPROVE_REASON`]).
    pub fn with_approval_window(self, window: Arc<Mutex<Option<rune::WindowHandle>>>) -> Self {
        self.with_approval_hello(Box::new(WindowHello::for_reason(window, APPROVE_REASON)))
    }

    /// The approval's two pages answer while a session is open (`pane_state` asks this first).
    pub(super) fn account_approve_pane_state(&self, pane: Pane) -> Option<PaneState> {
        if !matches!(pane, Pane::ApproveCode | Pane::ApproveReview) {
            return None;
        }
        Some(if !self.engine.has_session() {
            PaneState::SignedOut
        } else if self.refused() {
            PaneState::SessionEnded
        } else {
            PaneState::Ready
        })
    }

    /// Takes in what the prompt's thread and the worker sent: a "verified" starts the approval, every other ending
    /// is made ready to hand out. Anything of another session or account is dropped.
    fn account_approve_take_in(&mut self) {
        let now = stamp(&self.engine);
        let open = self.open();
        self.account_approve.forget_other(&now);
        while let Ok(inner) = self.account_approve.rx.try_recv() {
            match inner {
                Inner::Found {
                    serial,
                    made_for,
                    result,
                } => {
                    // Held whichever press asked for it: the same code is not asked of Beebeeb again.
                    let lookup = self.account_approve_found(made_for, result);
                    self.account_approve.asking.retain(|(asked, _, _)| *asked != serial);
                    if serial == self.account_approve.awaited {
                        self.account_approve.looked = Some(lookup);
                    }
                }
                Inner::Again {
                    id,
                    made_for,
                    prompt,
                    result,
                } => self.account_approve_again((id, made_for, prompt), result),
                Inner::Denied { id, made_for, result } => self.account_approve_denied(&id, &made_for, result),
                Inner::Hello {
                    id,
                    made_for,
                    prompt,
                    result,
                } => self.account_approve_hello_answered(&now, (id, made_for, prompt), result),
                Inner::Approved { id, made_for, result } => {
                    let calls = &mut self.account_approve;
                    if calls
                        .begun
                        .as_ref()
                        .is_some_and(|b| b.id == id && b.made_for == made_for)
                    {
                        calls.begun = None;
                    }
                    let answer = approval_of(result);
                    if made_for != now {
                        // The keys left while the turn moved (a lock while it ran): the other device is signed in
                        // (or may be) whatever the window shows now. Kept for the same account, said after the
                        // unlock; any other ending approved nothing and goes unsaid.
                        if matches!(answer, Approval::Approved | Approval::Unknown) && keeps_late(&made_for, &now, open)
                        {
                            calls.late = Some((made_for, answer));
                        }
                        continue;
                    }
                    if answer == Approval::Approved {
                        calls.approved_here.push((made_for.clone(), id.clone()));
                    }
                    // A request that was answered, ran out or may have been answered is used up: the same code is
                    // asked of Beebeeb again. One that was not claimed stays for another try.
                    if matches!(
                        answer,
                        Approval::Approved | Approval::Expired | Approval::AlreadyHandled | Approval::Unknown
                    ) {
                        calls.held.retain(|held| held.id != id);
                    }
                    calls.say(made_for, &id, answer);
                }
            }
        }
        self.account_approve_tell_late(&now);
    }

    /// A late approval kept through a lock: wiped for another account, a sign-out or a closed vault; said once, as a
    /// toast, when the window is open (the gate is Ready) on an account page, so it is seen.
    fn account_approve_tell_late(&mut self, now: &Stamp) {
        let open = self.open();
        let Some((made_for, _)) = self.account_approve.late.as_ref() else {
            return;
        };
        if !keeps_late(made_for, now, open) {
            self.account_approve.late = None;
            return;
        }
        if self.engine.gate() != GateState::Ready || self.showing.is_none() {
            return;
        }
        let Some((_, answer)) = self.account_approve.late.take() else {
            return;
        };
        self.say(match answer {
            Approval::Approved => Said::done(APPROVED_LATE),
            _ => Said::failed(UNKNOWN_LATE, None, false),
        });
    }

    /// `of`: the request, the stamp and the prompt the answer is for.
    fn account_approve_hello_answered(&mut self, now: &Stamp, of: (String, Stamp, u64), result: HelloResult) {
        let (id, made_for, prompt) = of;
        let calls = &mut self.account_approve;
        let Some(begun) = calls
            .begun
            .as_mut()
            .filter(|begun| begun.id == id && begun.made_for == made_for && begun.prompt == prompt)
        else {
            return;
        };
        // The prompt has answered: nothing is left to take away.
        let Some(mut waiting) = begun.waiting.take() else {
            // Cancelled meanwhile (`cancel_approval` wiped it): nothing was claimed.
            calls.begun = None;
            return;
        };
        waiting.cancel = None;
        if made_for != *now {
            calls.begun = None;
            return;
        }
        match result {
            HelloResult::Verified => {
                let found = calls
                    .held
                    .iter_mut()
                    .find(|held| held.id == id && held.made_for == made_for)
                    .and_then(|held| {
                        let found = held.found.take();
                        // A request with a code of 12 stays for a second press: the code is not asked again.
                        held.found = found.as_ref().and_then(FoundRequest::again);
                        found
                    });
                let Some(found) = found else {
                    calls.begun = None;
                    calls.say(made_for, &id, Approval::Expired);
                    return;
                };
                let (engine, tx) = (self.engine.clone(), calls.tx.clone());
                let (session, mine, of) = (made_for.0, made_for.clone(), id.clone());
                let started = std::thread::Builder::new()
                    .name("account-approve-sign-in".into())
                    .spawn(move || {
                        let mut waiting = waiting;
                        let password = std::mem::replace(&mut waiting.password, Zeroizing::new(Vec::new()));
                        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            engine.approve_sign_in_for(session, found, &waiting.typed, password)
                        }))
                        // A worker that panicked may have sent anything: not known, never "nothing was approved".
                        .unwrap_or(Err(ApproveError::Unknown));
                        let _ = tx.send(Inner::Approved {
                            id: of,
                            made_for: mine,
                            result,
                        });
                        engine.wake_host();
                    })
                    .is_ok();
                if !started {
                    log("account: could not start a thread for an approval");
                    calls.begun = None;
                    calls.say(made_for, &id, Approval::Offline);
                }
            }
            HelloResult::Cancelled | HelloResult::Failed | HelloResult::Fallback => {
                calls.begun = None;
                calls.say(made_for, &id, Approval::Cancelled);
            }
            HelloResult::Unavailable => {
                calls.begun = None;
                calls.say(made_for, &id, Approval::NoHello);
            }
        }
    }

    /// The code a press on the code page looks up. `None`: Beebeeb is asked on a worker, and the answer comes through
    /// [`Self::account_approve_lookup_answer`]. A code of 12 that is being looked up is not asked again: the page waits
    /// for the look-up that is out.
    pub(super) fn account_approve_look_up(&mut self, code: &str) -> Option<Lookup> {
        if let Some(known) = self.account_approve_known(code) {
            return Some(known);
        }
        let made_for = stamp(&self.engine);
        let calls = &mut self.account_approve;
        calls.looked = None;
        if let Some((serial, _, _)) = calls
            .asking
            .iter()
            .find(|(_, asked_for, asked)| *asked_for == made_for && same_long_code(asked, code))
        {
            calls.awaited = *serial;
            return None;
        }
        calls.lookups += 1;
        let serial = calls.lookups;
        calls.awaited = serial;
        calls
            .asking
            .push((serial, made_for.clone(), Zeroizing::new(code.to_owned())));
        let (engine, tx) = (self.engine.clone(), calls.tx.clone());
        // A copy that is wiped with the worker.
        let code = Zeroizing::new(code.to_owned());
        let started = std::thread::Builder::new()
            .name("account-approve-lookup".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.find_sign_in_request_for(made_for.0, &code)
                }))
                .unwrap_or(Err(ApproveError::Offline));
                let _ = tx.send(Inner::Found {
                    serial,
                    made_for,
                    result,
                });
                engine.wake_host();
            });
        if started.is_err() {
            log("account: could not start a thread for a lookup");
            self.account_approve.asking.retain(|(asked, _, _)| *asked != serial);
            return Some(Lookup::Offline);
        }
        None
    }

    /// The answer of the lookup the page waits for, once.
    pub(super) fn account_approve_lookup_answer(&mut self) -> Option<Lookup> {
        self.account_approve_take_in();
        self.account_approve.looked.take()
    }

    /// Whether `code` is the code of the held request `request`: no network, and no guess at Beebeeb.
    pub(super) fn account_approve_is_code_of(&self, request: &str, code: &str) -> bool {
        self.account_approve
            .held(request, &stamp(&self.engine))
            .is_some_and(|held| held.deny.code_matches(code))
    }

    /// What is answered without asking Beebeeb: a code this PC already holds, or no open session.
    fn account_approve_known(&mut self, code: &str) -> Option<Lookup> {
        let now = stamp(&self.engine);
        self.account_approve.forget_other(&now);
        // A code this PC already holds: its request, with no network.
        if let Some(held) = self
            .account_approve
            .held
            .iter()
            .find(|held| held.deny.code_matches(code))
        {
            return Some(Lookup::Found(held.shown.clone()));
        }
        (!self.open()).then_some(Lookup::Refused)
    }

    pub(super) fn account_approve_find_sign_in_request(&mut self, code: &str) -> Lookup {
        if let Some(known) = self.account_approve_known(code) {
            return known;
        }
        let now = stamp(&self.engine);
        let result = self.engine.find_sign_in_request_for(now.0, code);
        self.account_approve_found(now, result)
    }

    /// A lookup's answer, for the press made under `now`: the request found is held for the review.
    fn account_approve_found(&mut self, now: Stamp, result: Result<FoundRequest, ApproveError>) -> Lookup {
        let found = match result {
            Ok(found) => found,
            Err(ApproveError::NotFound | ApproveError::AlreadyHandled | ApproveError::Expired) => {
                return Lookup::NotFound;
            }
            Err(ApproveError::WrongCode) => return Lookup::WrongCode,
            Err(ApproveError::Offline) => return Lookup::Offline,
            Err(_) => return Lookup::Refused,
        };
        // The answer is for the press's session and account only.
        if stamp(&self.engine) != now {
            return Lookup::Refused;
        }
        let calls = &mut self.account_approve;
        calls.next_id += 1;
        let id = format!("req-{}", calls.next_id);
        let facts = found.facts();
        let mut shown = shown_of(&id, &facts, !found.wants_password());
        if !found.wants_password() {
            shown = shown.without_password();
        }
        if facts.same_network == Some(false) {
            shown = shown.from_another_network();
        }
        let unix_now = Utc::now().timestamp();
        let left = found.seconds_left(unix_now);
        calls.held.push(Held {
            id: id.clone(),
            made_for: now,
            shown: shown.clone(),
            deny: Arc::new(found.deny_handle()),
            found: Some(found),
            expires_at: left.map(|left| unix_now + left),
            facts,
        });
        // The oldest go first, never the one an approval is on.
        while calls.held.len() > HELD_AT_MOST {
            let busy = calls.begun.as_ref().map(|begun| begun.id.clone());
            let Some(oldest) = calls.held.iter().position(|held| Some(&held.id) != busy.as_ref()) else {
                break;
            };
            calls.held.remove(oldest);
        }
        // The review learns that the request ran out on the window's next poll: wake it then.
        if let Some(left) = left.filter(|left| (0..=600).contains(left)) {
            // A weak handle: a sleeping timer keeps no engine alive.
            let engine = Arc::downgrade(&self.engine);
            let woke = std::thread::Builder::new()
                .name("account-approve-expiry".into())
                .spawn(move || {
                    std::thread::sleep(Duration::from_secs(left as u64 + 1));
                    if let Some(engine) = engine.upgrade() {
                        engine.wake_host();
                    }
                });
            if woke.is_err() {
                log("account: could not start a thread for a request's expiry");
            }
        }
        // DW-A11: a request reached this PC.
        #[cfg(windows)]
        crate::shell::platform::windows_toast::show_sign_in_request();
        Lookup::Found(shown)
    }

    pub(super) fn account_approve_waiting_sign_in_request(&self, request: &str) -> Option<SignInRequest> {
        let now = stamp(&self.engine);
        let held = self.account_approve.held(request, &now)?;
        let gone = held.expires_at.is_some_and(|at| at <= Utc::now().timestamp());
        (self.open() && !gone).then(|| held.shown.clone())
    }

    /// The password is copied once into a wiped buffer and kept only while Windows Hello is up; it is never logged.
    pub(super) fn account_approve_begin_approval(&mut self, request: &str, code: &str, password: Password<'_>) {
        let now = stamp(&self.engine);
        self.account_approve.forget_other(&now);
        // One approval at a time. This request's own approval already on its way (the window left and came back):
        // its ending answers this press. Another request's: this one is not started, and says so.
        if let Some(begun) = self.account_approve.begun.as_ref() {
            if begun.id != request {
                self.account_approve.say(now, request, Approval::Refused);
                self.engine.wake_host();
            }
            return;
        }
        // A locked screen, a closed vault or another session first: no prompt, nothing sent (a lock is also a new
        // turn of the session, so the request it held is gone by now).
        let refused = match self.engine.sign_in_approval_allowed_for(now.0) {
            Err(error) => Some(approval_of(Err(error))),
            Ok(()) => match self.account_approve.held(request, &now) {
                None => Some(Approval::Expired),
                Some(held) if !held.deny.code_matches(code) => Some(Approval::Expired),
                Some(held) if held.shown.wants_password() && password.is_empty() => Some(Approval::WrongPassword),
                Some(_) => None,
            },
        };
        if let Some(answer) = refused {
            self.account_approve.say(now, request, answer);
            self.engine.wake_host();
            return;
        }
        // A request with a code of 8 whose last approval did not get as far as the claim was consumed by it: Beebeeb is
        // asked for it again, on a worker (a code that is live is no guess). That answer is approved only when it is the request the
        // review shows: what Beebeeb says about it now (the device, the place, the expiry) must be what it said then.
        let consumed = self
            .account_approve
            .held(request, &now)
            .is_some_and(|held| held.found.is_none());
        let calls = &mut self.account_approve;
        calls.prompts += 1;
        let prompt = calls.prompts;
        calls.begun = Some(Begun {
            id: request.to_owned(),
            made_for: now.clone(),
            prompt,
            waiting: Some(Waiting {
                typed: Zeroizing::new(code.to_owned()),
                password: Zeroizing::new(password.for_opaque().to_vec()),
                cancel: None,
            }),
        });
        if !consumed {
            self.account_approve_ask_hello();
            return;
        }
        let (engine, tx, id) = (self.engine.clone(), calls.tx.clone(), request.to_owned());
        let (code, made_for) = (Zeroizing::new(code.to_owned()), now.clone());
        let started = std::thread::Builder::new()
            .name("account-approve-again".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.find_sign_in_request_for(made_for.0, &code)
                }))
                .unwrap_or(Err(ApproveError::Offline));
                let _ = tx.send(Inner::Again {
                    id,
                    made_for,
                    prompt,
                    result,
                });
                engine.wake_host();
            });
        if started.is_err() {
            log("account: could not start a thread for a lookup");
            self.account_approve.begun = None;
            self.account_approve.say(now, request, Approval::Offline);
            self.engine.wake_host();
        }
    }

    /// Beebeeb's answer about the request of a retry (`of`: the request, the stamp and the number of the approval that
    /// was begun). Windows Hello is asked only when it is still the one the review shows.
    fn account_approve_again(&mut self, of: (String, Stamp, u64), result: Result<FoundRequest, ApproveError>) {
        let (id, made_for, prompt) = of;
        let calls = &mut self.account_approve;
        // Cancelled meanwhile, its password wiped, or of a session that is over: nothing is asked.
        let waits = calls.begun.as_ref().is_some_and(|begun| {
            begun.id == id && begun.made_for == made_for && begun.prompt == prompt && begun.waiting.is_some()
        });
        if !waits {
            return;
        }
        let ended = match result {
            Ok(found) => {
                let held = calls
                    .held
                    .iter_mut()
                    .find(|held| held.id == id && held.made_for == made_for);
                match held {
                    Some(held) if held.facts == found.facts() => {
                        held.found = Some(found);
                        None
                    }
                    // Not the request on screen: the review ends, and the code is asked again from the start.
                    _ => {
                        calls
                            .held
                            .retain(|held| !(held.id == id && held.made_for == made_for));
                        Some(Approval::Expired)
                    }
                }
            }
            Err(error) => Some(approval_of(Err(error))),
        };
        match ended {
            Some(answer) => {
                calls.begun = None;
                calls.say(made_for, &id, answer);
            }
            None => self.account_approve_ask_hello(),
        }
    }

    /// Windows Hello for the approval that was begun, first of all. Its answer only goes down the channel; the approval
    /// starts on the window's thread.
    fn account_approve_ask_hello(&mut self) {
        let calls = &mut self.account_approve;
        let Some(begun) = calls.begun.as_ref() else {
            return;
        };
        let (request, now, prompt) = (begun.id.clone(), begun.made_for.clone(), begun.prompt);
        let (tx, engine, id, mine) = (calls.tx.clone(), self.engine.clone(), request.clone(), now.clone());
        let asked = calls.hello.start(Box::new(move |result| {
            let _ = tx.send(Inner::Hello {
                id,
                made_for: mine,
                prompt,
                result,
            });
            engine.wake_host();
        }));
        match asked {
            Ok(cancel) => {
                if let Some(waiting) = calls.begun.as_mut().and_then(|begun| begun.waiting.as_mut()) {
                    waiting.cancel = Some(cancel);
                }
            }
            Err(()) => {
                calls.begun = None;
                calls.say(now, &request, Approval::NoHello);
                self.engine.wake_host();
            }
        }
    }

    pub(super) fn account_approve_approval_answer(&mut self) -> Option<(String, Approval)> {
        self.account_approve_take_in();
        let now = stamp(&self.engine);
        let calls = &mut self.account_approve;
        // The ending of a request that is being denied says how the denial ended: it waits for that.
        while let Some(at) = calls
            .ready
            .iter()
            .position(|(_, id, _)| calls.denying.as_ref().is_none_or(|denying| denying.id != *id))
        {
            let (made_for, id, answer) = calls.ready.remove(at)?;
            if made_for == now {
                return Some((id, answer));
            }
        }
        None
    }

    pub(super) fn account_approve_cancel_approval(&mut self, request: &str) {
        let calls = &mut self.account_approve;
        // Windows Hello is up: the prompt goes (dropping `Waiting` takes it away) and the password is wiped. Its
        // answer, when it comes, finds nothing to approve. Once it said "verified" nothing is recalled.
        let up = calls
            .begun
            .as_ref()
            .is_some_and(|begun| begun.id == request && begun.waiting.is_some());
        if up {
            calls.begun = None;
        }
    }

    /// Deny. `None`: Beebeeb is told on a worker, and how it ended comes through
    /// [`Self::account_approve_denial_answer`].
    pub(super) fn account_approve_deny(&mut self, request: &str) -> Option<Denial> {
        self.account_approve_take_in();
        let now = stamp(&self.engine);
        if self.account_approve.took_approved(request, &now) {
            return Some(Denial::ApprovedHere);
        }
        let Some(deny) = self.account_approve.held(request, &now).map(|held| held.deny.clone()) else {
            return Some(Denial::Expired);
        };
        if !self.open() {
            // Nothing was sent: the request is still open.
            return Some(Denial::Offline);
        }
        let calls = &mut self.account_approve;
        calls.denied = None;
        calls.denying = Some(Denying {
            id: request.to_owned(),
            made_for: now.clone(),
            gone: None,
        });
        let (engine, tx, id) = (self.engine.clone(), calls.tx.clone(), request.to_owned());
        let started = std::thread::Builder::new()
            .name("account-approve-deny".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    engine.deny_sign_in_for(now.0, &deny)
                }))
                .unwrap_or(Err(ApproveError::Offline));
                let _ = tx.send(Inner::Denied {
                    id,
                    made_for: now,
                    result,
                });
                engine.wake_host();
            });
        if started.is_err() {
            log("account: could not start a thread for a refusal");
            self.account_approve.denying = None;
            return Some(Denial::Offline);
        }
        None
    }

    /// Beebeeb's answer to a denial.
    fn account_approve_denied(&mut self, id: &str, made_for: &Stamp, result: Result<(), ApproveError>) {
        let calls = &mut self.account_approve;
        if result.is_ok() {
            calls.held.retain(|held| held.id != id);
        }
        let Some(denying) = calls
            .denying
            .as_mut()
            .filter(|denying| denying.id == id && denying.made_for == *made_for)
        else {
            return;
        };
        let ended = match result {
            Ok(()) => Denial::Denied,
            Err(ApproveError::NotFound) => {
                // Gone. This PC's own approval of it may be on its way: `account_approve_gone` says which it was.
                denying.gone = Some(Instant::now());
                return;
            }
            // Not sent, or not taken: the request is still open.
            Err(_) => Denial::Offline,
        };
        calls.denying = None;
        calls.denied = Some((id.to_owned(), ended));
    }

    /// The request of the denial that is out is gone at Beebeeb: how it ended, once this PC's own approval of it has
    /// ended (waited for [`APPROVAL_SETTLES_WITHIN`] at most), or at once when none is on its way.
    fn account_approve_gone(&mut self) {
        let calls = &mut self.account_approve;
        let Some(denying) = calls.denying.as_ref() else {
            return;
        };
        let Some(since) = denying.gone else {
            return;
        };
        let in_flight = calls
            .begun
            .as_ref()
            .is_some_and(|begun| begun.id == denying.id && begun.waiting.is_none());
        if in_flight && since.elapsed() < APPROVAL_SETTLES_WITHIN {
            return;
        }
        let Some(Denying { id, made_for, .. }) = calls.denying.take() else {
            return;
        };
        calls.held.retain(|held| held.id != id);
        let ended = if calls.took_approved(&id, &made_for) {
            Denial::ApprovedHere
        } else {
            Denial::Expired
        };
        calls.denied = Some((id, ended));
    }

    /// How the denial that was started last ended, once, with the id of its request.
    pub(super) fn account_approve_denial_answer(&mut self) -> Option<(String, Denial)> {
        self.account_approve_take_in();
        self.account_approve_gone();
        self.account_approve.denied.take()
    }

    pub(super) fn account_approve_deny_sign_in(&mut self, request: &str) -> Denial {
        if let Some(ended) = self.account_approve_deny(request) {
            return ended;
        }
        // The worker always answers, and the wait for an approval on its way is bounded.
        loop {
            if let Some((_, ended)) = self.account_approve_denial_answer() {
                return ended;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub(super) fn account_approve_sign_in_request_gone(&mut self, request: &str) -> Option<Denial> {
        let now = stamp(&self.engine);
        let held = self.account_approve.held(request, &now)?;
        held.expires_at
            .is_some_and(|at| at <= Utc::now().timestamp())
            .then_some(Denial::Expired)
    }
}

#[cfg(test)]
#[path = "account_approve_tests.rs"]
mod tests;
