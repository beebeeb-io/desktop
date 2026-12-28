//! Slice A5 (plan40 batch 1): approving a sign-in from another device (DW-A12 to DW-A17): the request a code names, the
//! approval that seals the keys to the other device, and the denial.
//!
//! There are two ways, told apart by the length of the typed code, and the rules and the crypto of both are core's.
//!
//! A code of 12 (`beebeeb_core::auth_flow::account_signin`): only its first 4 characters are sent, with the lookup.
//! The other 8 stay on the two devices, which check them against each other through Beebeeb before there is anything
//! to review; that takes a few requests and waits for the other device, so a lookup can take a minute. The approval
//! asks no password: core proves the account's key for this one request (`proof/start`) and sends the master key
//! sealed to the other device (`approve`). A second lookup with the same code is a second guess and ends the request:
//! a found request is kept and used again ([`FoundRequest::again`]), and a lookup that is out is waited for.
//!
//! A code of 8 (`beebeeb_core::auth_flow::device`), which older versions and the command line show. The lookup is
//! `Approval::lookup` (`GET /api/v1/auth/cli-pubkey`, on the session). The approval is `PendingApproval::approve`: a
//! password step-up of purpose `cli_device_approval` bound to the code, then `POST /api/v1/auth/cli-session` (the
//! claim, answered with the new device's session token) and `POST /api/v1/auth/cli-authorize` (the relay of
//! `{session_token, master_key_b64}`, sealed by core to the other device's key: Beebeeb sees ciphertext only). The
//! denial is `Approval::deny` (`POST /api/v1/auth/cli-deny`).
//!
//! This file only sends core's requests on the session's token and says how each ended. The `device_link` routes are
//! another channel and are not used.
//!
//! Session-bound like its neighbours (`*_for(session)`): every call is asked for the session the host read at its
//! press. The token (and for the approval the master key) is copied only while the session in memory is that one and
//! the screen is not locked, asked as a person's call (`person_session`): a locked screen, a closed vault, another
//! session or none sends nothing. The approval asks again right before the claim leaves and again right before the
//! relay leaves: a lock or a sign-out during the step-up claims nothing, and one during the claim's round trip
//! relays nothing (the keys stay on this PC). The way of 12 asks before each of its requests too.
//!
//! The point of no return of a code of 8 is the RELAY, not the claim. Until the relay leaves, the keys have not left
//! this PC whatever else happened: a claim whose answer was lost minted at most a session that nobody can use (the other
//! device only gets its token inside the sealed relay). So every failure before the relay leaves is "nothing was
//! approved". Once it has left, only a 2xx (approved), a 404 (the request was gone: not delivered) or a 401 (the
//! session was refused at the door: not taken) says how it ended; no answer, a server error or anything else is
//! [`ApproveError::Unknown`]. Of a code of 12 it is `approve`, the request that carries the sealed keys: before it
//! left nothing was approved, after it no answer or a server error is [`ApproveError::Unknown`].
//!
//! Every method BLOCKS on the handle's runtime: call it from a worker thread. Each request is bounded by the client's
//! own 30 s. Of a code of 8 the lookup and the denial are one request each; the lookup of a code of 12 goes on for
//! [`LONG_WAITS`] at most (and the request that is out then), and its denial waits for an approval that is on its way.
//!
//! Must not: send a character of a code of 12 after the fourth; log the code, the password, a token, the master key,
//! the request's facts or a server's words; format a core request (its `Debug` prints the path, and the lookup's path
//! carries the code); keep the password or the key after the call (both are `Zeroizing` and dropped here).

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_core::auth_flow::account_signin::{Approval as LongApproval, ApprovalStep, DenyReason, EndReason};
use beebeeb_core::auth_flow::device::{Approval, ApproveStep, PendingApproval};
use beebeeb_core::auth_flow::{AuthFlowError, HttpRequest, HttpResponse, normalize_device_code};
use beebeeb_core::kdf::MasterKey;
use zeroize::Zeroizing;

use crate::account::SessionGeneration;
use crate::app::lock_api::PersonRefused;
use crate::app::{CredentialStores, Engine};
use crate::auth_transport;
use crate::session::Session;

/// How long a lookup with a code of 12 waits for the other device.
const LONG_WAITS: Duration = Duration::from_secs(60);
/// Characters of the longer code, without its dashes.
const LONG_CODE_CHARS: usize = 12;

/// Why a call about a sign-in request did not end as asked. Fixed answers: never a server's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproveError {
    /// No session in memory, or not the session of the press: nothing was approved. Asked before the first
    /// request and again before the claim and the relay, so a claim may have left (a session nobody can use); the
    /// keys did not.
    NotSignedIn,
    /// A session is in memory behind a locked screen or a closed vault: nothing was approved (as
    /// [`ApproveError::NotSignedIn`], a claim may have left; the keys did not).
    Locked,
    /// Beebeeb no longer accepts this session. Nothing was approved.
    SessionEnded,
    /// No waiting request with that code: wrong, expired or already used (Beebeeb says not which).
    NotFound,
    /// The request ran out before the approval reached it. Nothing was approved.
    Expired,
    /// Another device answered the request first. Nothing was approved from this PC.
    AlreadyHandled,
    /// The typed code did not match: the other device shows a new one. Nothing was approved.
    WrongCode,
    /// The password was empty or not the account's: nothing was claimed.
    WrongPassword,
    /// Too many tries; seconds to wait. Nothing was claimed.
    RateLimited(u64),
    /// Beebeeb could not be reached before the keys left: nothing was approved.
    Offline,
    /// Beebeeb refused, or answered something this client does not read, before the keys left: nothing was
    /// approved.
    Refused,
    /// The keys left (the relay was sent) and no answer said how it ended: the other device MAY be signed in.
    Unknown,
}

/// What Beebeeb knows about a waiting request, as plain text. `requested_at`, `expires_at` (RFC 3339), `address` and
/// `country` are measured by Beebeeb; `device_name`, `client`, `client_version` and `os` are what the requesting
/// device says about itself (hints, never proof). `same_network`: whether Beebeeb saw both devices on one network
/// (`None`: it did not say, as for every code of 8). Printed without its values.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct RequestFacts {
    pub requested_at: String,
    pub expires_at: String,
    pub address: String,
    pub country: Option<String>,
    pub device_name: Option<String>,
    pub client: Option<String>,
    pub client_version: Option<String>,
    pub os: Option<String>,
    pub same_network: Option<bool>,
}

// By hand: a device's name and a network address must not reach a log through `{:?}`.
impl fmt::Debug for RequestFacts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RequestFacts { .. }")
    }
}

/// A waiting request, found by its code and held for review: core's own flow (which keeps the code inside). No `Debug`
/// and no `Clone`: the code is never printed or copied. An approval consumes it; one with a code of 12 is kept for
/// another press with [`Self::again`]. A denial needs only its [`DenyHandle`].
pub struct FoundRequest {
    way: Way,
}

// Few of them exist at a time, and none is copied: no box for the larger one.
#[allow(clippy::large_enum_variant)]
enum Way {
    Short(PendingApproval),
    Long(Arc<LongRequest>),
}

/// A request with a code of 12: it stays usable for a second press, so it is shared, not consumed.
struct LongRequest {
    /// 12 characters, upper case, no dashes.
    code: Zeroizing<String>,
    facts: RequestFacts,
    /// Unix seconds.
    runs_out: i64,
    /// Held by an approval or a denial for as long as it is on its way: only a worker takes it.
    run: Mutex<LongApproval>,
}

impl LongRequest {
    fn matches(&self, typed: &str) -> bool {
        long_code(typed).is_some_and(|code| code.as_str() == self.code.as_str())
    }
}

/// `typed` as a code of 12: white space and dashes dropped, upper case; `None` for anything else.
fn long_code(typed: &str) -> Option<Zeroizing<String>> {
    // Room for every character, so the text never moves while it is made.
    let mut code = Zeroizing::new(String::with_capacity(typed.len()));
    for c in typed.chars().filter(|c| !c.is_whitespace() && *c != '-') {
        if !c.is_ascii_alphanumeric() {
            return None;
        }
        code.push(c.to_ascii_uppercase());
    }
    (code.len() == LONG_CODE_CHARS).then_some(code)
}

/// Whether two typed texts are one and the same code of 12. No network.
pub fn same_long_code(one: &str, other: &str) -> bool {
    match (long_code(one), long_code(other)) {
        (Some(one), Some(other)) => one.as_str() == other.as_str(),
        _ => false,
    }
}

impl FoundRequest {
    /// What Beebeeb knows about the request.
    pub fn facts(&self) -> RequestFacts {
        let pending = match &self.way {
            Way::Short(pending) => pending,
            Way::Long(long) => return long.facts.clone(),
        };
        let facts = pending.facts();
        RequestFacts {
            requested_at: facts.requested_at.clone(),
            expires_at: facts.expires_at.clone(),
            address: facts.ip.clone(),
            country: facts.country.clone(),
            device_name: facts.device_name.clone(),
            client: facts.client.clone(),
            client_version: facts.client_version.clone(),
            os: facts.os.clone(),
            same_network: None,
        }
    }

    /// Whether `typed` is this request's code, in any of the shapes a person types it (core's rule, DW-A13). No
    /// network.
    pub fn code_matches(&self, typed: &str) -> bool {
        match &self.way {
            Way::Short(pending) => pending.code_matches(typed),
            Way::Long(long) => long.matches(typed),
        }
    }

    /// Seconds until the request runs out at `now_unix` (negative once it has), or `None` when Beebeeb's time does
    /// not read. No network.
    pub fn seconds_left(&self, now_unix: i64) -> Option<i64> {
        match &self.way {
            Way::Short(pending) => pending.facts().seconds_left(now_unix),
            Way::Long(long) => Some(long.runs_out.saturating_sub(now_unix)),
        }
    }

    /// What a later Deny needs: the code, wiped on drop. Kept by a host when the request itself goes to an
    /// approval.
    pub fn deny_handle(&self) -> DenyHandle {
        match &self.way {
            Way::Short(pending) => DenyHandle {
                code: Zeroizing::new(pending.code().to_owned()),
                long: None,
            },
            Way::Long(long) => DenyHandle {
                code: Zeroizing::new(String::new()),
                long: Some(long.clone()),
            },
        }
    }

    /// Whether an approval of this request takes the account's password: with a code of 8 only.
    pub fn wants_password(&self) -> bool {
        matches!(self.way, Way::Short(_))
    }

    /// The same request once more, for a second press after an approval that did not get through. `None` for a code of
    /// 8: its approval consumes it, and Beebeeb is asked for it again.
    pub fn again(&self) -> Option<FoundRequest> {
        match &self.way {
            Way::Short(_) => None,
            Way::Long(long) => Some(FoundRequest {
                way: Way::Long(long.clone()),
            }),
        }
    }
}

/// The code of a request that may still be denied. No `Debug`, no `Clone`, no accessor: it only goes back to
/// [`Engine::deny_sign_in_for`], and answers whether a typed code is its code.
pub struct DenyHandle {
    /// A code of 8; empty when `long` holds the request.
    code: Zeroizing<String>,
    long: Option<Arc<LongRequest>>,
}

impl DenyHandle {
    /// Whether `typed` is this request's code, in any of the shapes a person types it (core's own normalisation). No
    /// network: a host answers a code it already holds from here.
    pub fn code_matches(&self, typed: &str) -> bool {
        match &self.long {
            Some(long) => long.matches(typed),
            None => normalize_device_code(typed).is_some_and(|code| code.as_str() == self.code.as_str()),
        }
    }
}

/// Where an approval stands: the relay is the one request after which the keys may have reached the device.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Leg {
    StepUp,
    Claim,
    Relay,
}

impl<C: CredentialStores> Engine<C> {
    /// Whether a person's approval may be asked for under `session` now: the session in memory is that one, the
    /// screen is not locked and Beebeeb still accepts it. No network, never waits on a session step: a host asks this
    /// on the window's thread BEFORE it raises Windows Hello, so a locked app raises no prompt.
    pub fn sign_in_approval_allowed_for(&self, session: SessionGeneration) -> Result<(), ApproveError> {
        self.approval_copy(session, |_| ())
    }

    /// The waiting request `code` names, for the session of the press: a code of 12 by [`Self::find_long`], a code of 8
    /// with `GET /api/v1/auth/cli-pubkey`. A code that is in neither shape sends nothing and is
    /// [`ApproveError::NotFound`]. Beebeeb counts every miss as a guess: a host answers a code it already holds from that [`FoundRequest`] ([`FoundRequest::code_matches`]),
    /// never by asking again, and does not ask for a code of 12 that is being looked up ([`same_long_code`]). BLOCKS,
    /// for a code of 12 up to a minute.
    pub fn find_sign_in_request_for(
        &self,
        session: SessionGeneration,
        code: &str,
    ) -> Result<FoundRequest, ApproveError> {
        if let Some(code) = long_code(code) {
            return self.find_long(session, code);
        }
        let (lookup, request) = Approval::lookup(code).map_err(|_| ApproveError::NotFound)?;
        let token = self.approval_copy(session, |current| Zeroizing::new(current.token.clone()))?;
        let response = self
            .send_approval_call(&token, request)
            .map_err(|_| ApproveError::Offline)?;
        if response.status == 401 {
            self.note_approval_session_refused(session);
            return Err(ApproveError::SessionEnded);
        }
        let pending = lookup.on_response(response).map_err(|error| match error {
            AuthFlowError::RequestNotFound => ApproveError::NotFound,
            AuthFlowError::RateLimited { retry_after_secs } => ApproveError::RateLimited(retry_after_secs),
            _ => ApproveError::Refused,
        })?;
        Ok(FoundRequest {
            way: Way::Short(pending),
        })
    }

    /// [`Self::find_sign_in_request_for`] for a code of 12: core's lookup, then its check of the typed code with the
    /// other device. A request that got no answer after the lookup is sent again as core gives it, which is the same
    /// guess. Every request goes on the session of the press.
    fn find_long(&self, session: SessionGeneration, code: Zeroizing<String>) -> Result<FoundRequest, ApproveError> {
        let (mut run, mut next) = LongApproval::from_typed(&code).map_err(|_| ApproveError::NotFound)?;
        let until = Instant::now() + LONG_WAITS;
        let asked_at = chrono::Utc::now().timestamp();
        // Beebeeb answered the lookup.
        let mut found = false;
        let facts = loop {
            // Whether the last request got no answer.
            let unreached;
            let token = self.approval_copy(session, |current| Zeroizing::new(current.token.clone()))?;
            let wait = match self.send_approval_call(&token, next) {
                Err(()) if !found => return Err(ApproveError::Offline),
                Err(()) => {
                    unreached = true;
                    2
                }
                Ok(response) if response.status == 401 => {
                    self.note_approval_session_refused(session);
                    return Err(ApproveError::SessionEnded);
                }
                Ok(response) => {
                    unreached = false;
                    match run.on_response(response) {
                        Ok(ApprovalStep::Send(request)) => {
                            found = true;
                            next = request;
                            continue;
                        }
                        Ok(ApprovalStep::WaitForDevice { secs }) => {
                            found = true;
                            secs.clamp(1, 5)
                        }
                        Ok(ApprovalStep::Review(facts)) => break facts,
                        Ok(ApprovalStep::Ended(EndReason::WrongCode)) => return Err(ApproveError::WrongCode),
                        Ok(ApprovalStep::Ended(EndReason::Expired)) => return Err(ApproveError::NotFound),
                        Ok(_) => return Err(ApproveError::Refused),
                        Err(AuthFlowError::RequestNotFound) => return Err(ApproveError::NotFound),
                        Err(AuthFlowError::AlreadyHandled) => return Err(ApproveError::AlreadyHandled),
                        Err(AuthFlowError::RateLimited { retry_after_secs }) if !found => {
                            return Err(ApproveError::RateLimited(retry_after_secs));
                        }
                        // The check goes on from where it was.
                        Err(_) if found && run.poll().is_ok() => 2,
                        Err(_) => return Err(ApproveError::Refused),
                    }
                }
            };
            if Instant::now() >= until {
                return Err(if unreached {
                    ApproveError::Offline
                } else {
                    ApproveError::NotFound
                });
            }
            std::thread::sleep(Duration::from_secs(wait));
            next = run.poll().map_err(|_| ApproveError::Refused)?;
        };
        let client = facts
            .client_label
            .strip_prefix("Beebeeb ")
            .unwrap_or(&facts.client_label)
            .to_owned();
        let shown = RequestFacts {
            requested_at: facts.measured.at.clone().unwrap_or_default(),
            expires_at: String::new(),
            address: facts.measured.address.clone().unwrap_or_default(),
            country: facts.measured.country.clone(),
            device_name: Some(facts.device_name.clone()),
            client: Some(client),
            client_version: Some(facts.version.clone()).filter(|version| !version.is_empty()),
            os: None,
            same_network: facts.measured.same_network,
        };
        Ok(FoundRequest {
            way: Way::Long(Arc::new(LongRequest {
                code,
                facts: shown,
                runs_out: asked_at.saturating_add(i64::try_from(facts.expires_in).unwrap_or(i64::MAX)),
                run: Mutex::new(run),
            })),
        })
    }

    /// WRITES, and lets another device in: approve `request` for the session of the press. `typed_code` must be the
    /// request's code (core refuses otherwise, before anything is sent); `password` is the account's, for core's
    /// step-up (purpose `cli_device_approval`, bound to the code), and is not read for a code of 12
    /// ([`FoundRequest::wants_password`]). The host has raised Windows Hello and had it
    /// verified BEFORE this call: nothing here asks it.
    ///
    /// The master key is read from the session in memory only, under `session` and an open screen; it is sealed by
    /// core to the other device's key, and only the sealed payload leaves. `Ok`: Beebeeb took it and the other
    /// device receives its keys. See the module's doc for what each `Err` says was (not) sent. BLOCKS.
    pub fn approve_sign_in_for(
        &self,
        session: SessionGeneration,
        request: FoundRequest,
        typed_code: &str,
        password: Zeroizing<Vec<u8>>,
    ) -> Result<(), ApproveError> {
        let pending = match request.way {
            Way::Short(pending) => pending,
            Way::Long(long) => {
                drop(password);
                return self.approve_long(session, &long, typed_code);
            }
        };
        if password.is_empty() {
            return Err(ApproveError::WrongPassword);
        }
        let (token, master_key) = self.approval_copy(session, |current| {
            (
                Zeroizing::new(current.token.clone()),
                Zeroizing::new(current.master_key),
            )
        })?;
        let started = pending.approve(typed_code, &password, &master_key);
        // Core holds its own wiped copies from here on.
        drop(master_key);
        drop(password);
        // A typed code that is not the request's, or a code core cannot step up for: nothing was sent.
        let (mut run, mut next) = started.map_err(|_| ApproveError::Refused)?;
        let mut leg = Leg::StepUp;
        let mut first_leg = true;
        loop {
            if leg != Leg::StepUp {
                // A lock, a sign-out or another sign-in during the step-up: the claim does not leave. During the
                // claim's round trip: the relay (the point of no return) does not leave, and nothing was approved.
                self.approval_copy(session, |_| ())?;
            }
            let sent = self.send_approval_call(&token, next);
            let response = match sent {
                Ok(response) => response,
                Err(_) if leg == Leg::Relay => return Err(ApproveError::Unknown),
                Err(_) => return Err(ApproveError::Offline),
            };
            // The first leg of the step-up carries no proof of the password: a 401 there is about the session.
            // A 401 on the claim or the relay is about the session too: refused at the door, nothing was taken.
            if response.status == 401 && (first_leg || leg != Leg::StepUp) {
                self.note_approval_session_refused(session);
                return Err(ApproveError::SessionEnded);
            }
            first_leg = false;
            let status = response.status;
            match run.on_response(response) {
                Ok(ApproveStep::Approved) => return Ok(()),
                Ok(ApproveStep::Send(request)) => {
                    leg = match (leg, request.path.as_str()) {
                        (_, path) if path.ends_with("/cli-session") => Leg::Claim,
                        (_, path) if path.ends_with("/cli-authorize") => Leg::Relay,
                        (current, _) => current,
                    };
                    next = request;
                }
                Err(error) => return Err(Self::approval_error(leg, status, error)),
            }
        }
    }

    /// [`Self::approve_sign_in_for`] for a code of 12: core proves the account's key for this request, then sends the
    /// master key sealed to the other device. After an ending in which the keys did not leave, the request can be
    /// approved again. Core's copy of the key goes with every return.
    fn approve_long(
        &self,
        session: SessionGeneration,
        long: &LongRequest,
        typed_code: &str,
    ) -> Result<(), ApproveError> {
        if !long.matches(typed_code) {
            return Err(ApproveError::Refused);
        }
        let (token, key) = self.approval_copy(session, |current| {
            (
                Zeroizing::new(current.token.clone()),
                MasterKey::from_bytes(current.master_key),
            )
        })?;
        let account = self.long_account_id(&token)?;
        let mut run = long.run.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // A request that was answered, or whose keys left before: not approved a second time.
        let mut next = run.approve(&key, &account).map_err(|_| ApproveError::Expired)?;
        drop(key);
        // The request in `next` carries the sealed keys.
        let mut carries_keys = false;
        loop {
            // A lock, a sign-out or another sign-in meanwhile: the next request does not leave.
            if let Err(error) = self.approval_copy(session, |_| ()) {
                run.cancel();
                return Err(error);
            }
            let response = match self.send_approval_call(&token, next) {
                Ok(response) => response,
                Err(()) if carries_keys => return Err(ApproveError::Unknown),
                Err(()) => {
                    run.cancel();
                    return Err(ApproveError::Offline);
                }
            };
            if response.status == 401 {
                run.cancel();
                self.note_approval_session_refused(session);
                return Err(ApproveError::SessionEnded);
            }
            let status = response.status;
            match run.on_response(response) {
                Ok(ApprovalStep::Approved { .. }) => return Ok(()),
                Ok(ApprovalStep::Send(request)) => {
                    carries_keys = true;
                    next = request;
                }
                Ok(ApprovalStep::Ended(EndReason::Expired)) => return Err(ApproveError::Expired),
                Ok(_) => return Err(ApproveError::Refused),
                Err(AuthFlowError::AlreadyHandled) => return Err(ApproveError::AlreadyHandled),
                Err(_) if carries_keys && status >= 500 => return Err(ApproveError::Unknown),
                Err(AuthFlowError::RateLimited { retry_after_secs }) => {
                    return Err(ApproveError::RateLimited(retry_after_secs));
                }
                Err(_) if status >= 500 => return Err(ApproveError::Offline),
                // Taken, with an answer this client does not read.
                Err(_) if carries_keys && (200..300).contains(&status) => return Err(ApproveError::Unknown),
                Err(_) => return Err(ApproveError::Refused),
            }
        }
    }

    /// The account's id as core binds it in the proof of a code of 12: the session's own, or Beebeeb's answer when this
    /// session has none yet.
    fn long_account_id(&self, token: &str) -> Result<String, ApproveError> {
        if let Some(id) = self.own_account_id() {
            return Ok(id);
        }
        let base = self.config.api_base.trim_end_matches('/');
        let profile = self
            .runtime
            .block_on(crate::app::fetch_profile(&self.client, base, token))
            .map_err(|_| ApproveError::Offline)?;
        match crate::app::share_invite_api::canonical(&profile.user_id) {
            Some(id) => Ok(id.to_owned()),
            None => Err(ApproveError::Refused),
        }
    }

    /// End the request with nothing shared (`POST /api/v1/auth/cli-deny`, or `deny` of a code of 12; no step-up: denying
    /// grants nothing), for the session of the press. `Ok`: Beebeeb confirmed the denial and the other device was told. A 404 is
    /// [`ApproveError::NotFound`]: the request is gone (it ran out, was answered, or another account claimed it).
    /// BLOCKS.
    pub fn deny_sign_in_for(&self, session: SessionGeneration, handle: &DenyHandle) -> Result<(), ApproveError> {
        if let Some(long) = &handle.long {
            return self.deny_long(session, long);
        }
        let (denial, request) = Approval::deny(&handle.code).map_err(|_| ApproveError::NotFound)?;
        let token = self.approval_copy(session, |current| Zeroizing::new(current.token.clone()))?;
        let response = self
            .send_approval_call(&token, request)
            .map_err(|_| ApproveError::Offline)?;
        if response.status == 401 {
            self.note_approval_session_refused(session);
            return Err(ApproveError::SessionEnded);
        }
        denial.on_response(response).map_err(|error| match error {
            AuthFlowError::RequestNotFound => ApproveError::NotFound,
            AuthFlowError::RateLimited { retry_after_secs } => ApproveError::RateLimited(retry_after_secs),
            _ => ApproveError::Refused,
        })
    }

    /// [`Self::deny_sign_in_for`] for a code of 12. Waits for an approval of the same request that is on its way.
    fn deny_long(&self, session: SessionGeneration, long: &LongRequest) -> Result<(), ApproveError> {
        let token = self.approval_copy(session, |current| Zeroizing::new(current.token.clone()))?;
        let mut run = long.run.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let request = run.deny(DenyReason::Refused).map_err(|_| ApproveError::NotFound)?;
        let response = self
            .send_approval_call(&token, request)
            .map_err(|_| ApproveError::Offline)?;
        if response.status == 401 {
            self.note_approval_session_refused(session);
            return Err(ApproveError::SessionEnded);
        }
        match run.on_response(response) {
            Ok(ApprovalStep::Ended(EndReason::Denied)) => Ok(()),
            Ok(_) | Err(AuthFlowError::AlreadyHandled) => Err(ApproveError::NotFound),
            Err(AuthFlowError::RateLimited { retry_after_secs }) => Err(ApproveError::RateLimited(retry_after_secs)),
            Err(_) => Err(ApproveError::Refused),
        }
    }

    /// What core's refusal on `leg` (answered with `status`) says was (not) sent.
    fn approval_error(leg: Leg, status: u16, error: AuthFlowError) -> ApproveError {
        match (leg, error) {
            (Leg::StepUp, AuthFlowError::InvalidCredentials | AuthFlowError::InvalidInput(_)) => {
                ApproveError::WrongPassword
            }
            (_, AuthFlowError::RateLimited { retry_after_secs }) if leg != Leg::Relay => {
                ApproveError::RateLimited(retry_after_secs)
            }
            (Leg::Claim, AuthFlowError::AlreadyHandled) => ApproveError::AlreadyHandled,
            (Leg::Claim, AuthFlowError::RequestNotFound) => ApproveError::Expired,
            // Core reads the relay's 404 as "the request was gone": it was not delivered.
            (Leg::Relay, AuthFlowError::Expired) => ApproveError::Expired,
            // The keys left: anything but a 2xx or a 404 does not say they did not arrive.
            (Leg::Relay, _) => ApproveError::Unknown,
            // Before the relay: a server error or an answer this client cannot read. Nothing was approved.
            _ if (500..600).contains(&status) => ApproveError::Offline,
            _ => ApproveError::Refused,
        }
    }

    /// `take` of the session in memory, when it is the one `session` names and a person's call may run (the screen is
    /// not locked, the vault is open) and Beebeeb still accepts it.
    fn approval_copy<T>(
        &self,
        session: SessionGeneration,
        take: impl FnOnce(&Session) -> T,
    ) -> Result<T, ApproveError> {
        let held = match self.person_session(|current, generation| (generation == session).then(|| take(current))) {
            Ok(Some(held)) => held,
            Ok(None) => return Err(ApproveError::NotSignedIn),
            Err(PersonRefused::ScreenLocked | PersonRefused::VaultClosed) => return Err(ApproveError::Locked),
            Err(PersonRefused::NoSession) => {
                let present = self.auth_present.lock().map(|present| *present).unwrap_or(false);
                return Err(if present {
                    ApproveError::Locked
                } else {
                    ApproveError::NotSignedIn
                });
            }
        };
        if self.acct.auth_health.is_expired() {
            drop(held);
            return Err(ApproveError::SessionEnded);
        }
        Ok(held)
    }

    /// One of core's requests on the session's token. Neither the request nor the answer is logged or formatted.
    fn send_approval_call(&self, token: &str, request: HttpRequest) -> Result<HttpResponse, ()> {
        let base = self.config.api_base.trim_end_matches('/').to_string();
        self.runtime
            .block_on(auth_transport::send_to(&base, &self.client, Some(token), request))
            .map_err(|_| ())
    }

    /// A 401 counts in the engine's run of them, only while the session is still the one of the press.
    fn note_approval_session_refused(&self, session: SessionGeneration) {
        let _ = self.acct.while_session_is(&self.writes, session, |_| {
            self.acct
                .auth_health
                .note_result(Some(&anyhow::anyhow!("401 Unauthorized")));
        });
    }
}

#[cfg(test)]
#[path = "approve_sign_in_tests.rs"]
mod tests;
