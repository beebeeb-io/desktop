//! Approving a sign-in from another device (DW-A11 to DW-A17): the code typed here (DW-A12), the
//! review of what the server knows about the request (DW-A13), the wait on Windows Hello
//! (DW-A14), and the three ends: approved (DW-A15), denied (DW-A16), expired or already handled
//! (DW-A17). DW-A11 is Windows' own toast: this file has its words ([`notification`]) and what a
//! click on it opens ([`notification_clicked`]); Windows draws it.
//!
//! The code. It is what lets another device receive the account's keys, so it is handled as a
//! secret that the screen shows as typed: ONE secure, revealed `TextEdit` (`Approve::code`),
//! drawn by Rune's secure text input alone. It is in no element label, no accessibility text and
//! no `String` of this file; it reaches the source as a borrowed `&str` and is never written to
//! a log or to the fixture's `wire`. It is wiped when the flow ends (`Approve::default()` drops it).
//!
//! Windows Hello. `begin_approval` asks the source to ask Windows; the answer comes back through
//! [`poll`], and only while the wait it answers is still open.
//!
//! The password (D-P40-10: core requires the account's password step-up for an approval, after Windows Hello). Typed
//! on the review in its own secure field (`Approve::password`, the passkey pane's widget), handed to the source once
//! at Approve as a borrowed `Password` and wiped from the field at once; the source keeps one wiped copy while
//! Windows Hello is up and uses it only after Windows said "verified". It is wiped with the flow, like the code.

use crate::State;
use crate::theme::tokens::Theme;
use crate::ui::account_form::{self as fm, Field};
use crate::ui::account_set::{self as set, Look, Size};
use crate::ui::au;
use crate::ui::au_entry;
use crate::ui::dialog::{self, Dialog as Card, Foot, Head};
use crate::ui::kit;
use crate::ui::settings_grid as grid;
use crate::ui::skin::{self, Skin};
use rune::{El, TextEdit, Tx, col, el, row};

use super::source::{AccountSource, Password};
use super::{AccountUi, Dialog, Pane, icons};

/// The code field's own key (focus, tests).
pub const CODE_KEY: &str = "acct-approve-code";
/// The password field's own key on the review (focus, tests).
pub const PASSWORD_KEY: &str = "acct-approve-password";
/// A code is eight characters, shown as XXXX-XXXX.
const CODE_CHARS: usize = 8;
const DIALOG_W: f32 = 440.0;

pub use super::request::{Reported, SignInRequest};

/// What looking up a code found.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Lookup {
    Found(SignInRequest),
    /// Wrong, expired or already used: the server does not say which, and neither does the screen.
    NotFound,
    Offline,
    /// Beebeeb did not look the code up (too many tries, a session it no longer accepts, an answer this app does
    /// not read): nothing was approved.
    Refused,
}

/// How an approval ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Approval {
    /// The code was claimed and the keys were relayed.
    Approved,
    /// Windows Hello failed or was cancelled: nothing was claimed, nothing was relayed.
    Cancelled,
    Expired,
    /// Another device answered first.
    AlreadyHandled,
    /// The server could not be reached and the claim was provably NOT sent: nothing was
    /// approved. A source that cannot prove that answers `Unknown`.
    Offline,
    /// The keys were sent and the result is not known (the connection went after Windows Hello).
    /// A source that can check may answer `Approved` for the same request later; the engine's
    /// cannot (Beebeeb has no route to ask), so the words never say it keeps checking.
    Unknown,
    /// The password is not the account's (or was empty): nothing was claimed.
    WrongPassword,
    /// Windows Hello is not set up on this PC, or no prompt could be shown: nothing was sent.
    NoHello,
    /// Beebeeb refused before the keys left (too many tries, a session it no longer accepts, an
    /// answer this app does not read): nothing was approved.
    Refused,
}

/// How a denial ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Denial {
    Denied,
    Expired,
    AlreadyHandled,
    /// This PC's own approval went through before the denial: that device is signed in.
    ApprovedHere,
    /// The server could not be reached: the denial was not sent, the request is still open.
    Offline,
}

/// The codes of the fixture's waiting sign-in requests: the board's (DW-A12, DW-A13), one that
/// runs out when it is answered, one another device answered first, one where Windows Hello is
/// cancelled, and one from a country the account never signed in from.
pub const BOARD_REQUEST_CODE: &str = "K7QM-4WTD";
pub const EXPIRED_REQUEST_CODE: &str = "T2XP-8RED";
pub const HANDLED_REQUEST_CODE: &str = "H4ND-L3D7";
pub const CANCELLED_REQUEST_CODE: &str = "C4NC-3LED";
pub const UNUSUAL_REQUEST_CODE: &str = "N3WP-L4C3";
/// The server cannot be reached for the lookup; and for the approval, after Windows Hello.
pub const OFFLINE_REQUEST_CODE: &str = "0FFL-1NE0";
pub const DROPPED_REQUEST_CODE: &str = "DR0P-5NET";
/// The connection goes after Windows Hello, with the claim sent: the result is not known. For
/// the second one a later check finds it approved.
pub const UNKNOWN_REQUEST_CODE: &str = "UNKN-0WN0";
pub const FOUND_LATER_REQUEST_CODE: &str = "L4T3-R0K0";

/// The board's waiting request (DW-A13): Drive on Anna's iPhone, asked from Germany.
pub fn board_request(id: &str, country: &str, unusual_place: bool) -> SignInRequest {
    SignInRequest::bounded(Reported {
        id,
        product: "Drive",
        device: "Anna's iPhone",
        app: "Drive 1.0",
        country,
        address: if unusual_place { "198.51.100.23" } else { "203.0.113.47" },
        asked_at: "09:41:12",
        unusual_place,
    })
}

/// What the fixture's server finds for `code`.
pub fn board_lookup(code: &str) -> Lookup {
    let (id, country, unusual) = match code {
        BOARD_REQUEST_CODE => ("req-iphone", "Germany", false),
        EXPIRED_REQUEST_CODE => ("req-expired", "Germany", false),
        HANDLED_REQUEST_CODE => ("req-handled", "Germany", false),
        CANCELLED_REQUEST_CODE => ("req-cancelled", "Germany", false),
        UNUSUAL_REQUEST_CODE => ("req-unusual", "Brazil", true),
        DROPPED_REQUEST_CODE => ("req-dropped", "Germany", false),
        UNKNOWN_REQUEST_CODE => ("req-unknown", "Germany", false),
        FOUND_LATER_REQUEST_CODE => ("req-found-later", "Germany", false),
        OFFLINE_REQUEST_CODE => return Lookup::Offline,
        _ => return Lookup::NotFound,
    };
    Lookup::Found(board_request(id, country, unusual))
}

/// What went wrong with the last press. Nothing was approved in any of these.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Problem {
    NotFound,
    Offline,
    WrongPassword,
    NoHello,
    Refused,
}

const NOT_FOUND: &str = "We could not find a waiting request with that code. Check it on the other device.";
const OFFLINE: &str = "Beebeeb can't be reached. Nothing was approved.";
const WRONG_PASSWORD: &str = "That is not your account's password. Nothing was approved.";
const NO_HELLO: &str = concat!("Approving needs ", beebeeb_engine::unlock_name!(), ", which is not set up on ", beebeeb_engine::device_word!(), ". Nothing was approved.");
const REFUSED: &str = "Beebeeb did not take this request. Nothing was approved. Try again in a few minutes.";

/// What the approval flow holds between presses.
pub struct Approve {
    /// The code as typed (secure, shown).
    pub code: TextEdit,
    /// The account's password, typed on the review (secure, never shown). Emptied at Approve.
    pub password: TextEdit,
    /// The request under review.
    pub request: Option<SignInRequest>,
    /// The typed code is this request's code: Approve is live.
    pub matches: bool,
    /// The code was typed (or changed) on the review itself, after its facts showed. Only then
    /// is Enter Approve: a review that opens with the code already typed takes no Enter.
    pub typed_here: bool,
    pub problem: Option<Problem>,
    /// Windows Hello is up and its answer has not come.
    pub waiting: bool,
    /// The typed code is being looked up: Continue waits. An edit of the code drops the wait.
    pub looking: bool,
    /// Deny was pressed and Beebeeb has not answered: the dialog takes no press.
    pub denying: bool,
    /// A scene: draw the field as the board draws one that holds the keyboard.
    pub pictured: bool,
    /// How long the field's text was after the last edit (a Backspace on the hyphen).
    len_before: usize,
}

impl Default for Approve {
    fn default() -> Self {
        let mut code = TextEdit::new("").secure().revealed(true);
        // Room for XXXX-XXXX, so tidying the text in place never moves it.
        code.text.reserve(16);
        Self {
            code,
            password: super::form::secure(),
            request: None,
            matches: false,
            typed_here: false,
            problem: None,
            waiting: false,
            looking: false,
            denying: false,
            pictured: false,
            len_before: 0,
        }
    }
}

impl Approve {
    /// Beebeeb was asked and has not answered: the window looks again soon.
    pub(super) fn asks(&self) -> bool {
        self.looking || self.denying
    }
}

/// Whether `pane` is one of this file's.
fn ours(pane: Pane) -> bool {
    matches!(pane, Pane::ApproveCode | Pane::ApproveReview)
}

/// The page that shows now was just opened (`super::go`): the code page starts empty with the
/// keyboard in its field; any page that is not this flow's ends the flow.
pub fn arrive(ui: &mut AccountUi) {
    if ui.pane == Pane::ApproveReview && ui.dialog.is_some() {
        return;
    }
    leave(ui);
    if ui.pane == Pane::ApproveCode {
        ui.approve.code.focused = true;
    }
}

/// End the flow: a prompt that is still up is dismissed, and the code is wiped.
pub fn leave(ui: &mut AccountUi) {
    if ui.approve.waiting
        && let (Some(request), Some(source)) = (ui.approve.request.as_ref(), ui.source.as_mut())
    {
        source.cancel_approval(request.id());
    }
    ui.approve = Approve::default();
}

/// Put the typed characters in the code's shape, in place: capitals and digits, eight of them, a
/// hyphen after the fourth. A Backspace that removed the hyphen removes the character before it.
fn tidy(a: &mut Approve) {
    let text = &mut a.code.text;
    let lost_hyphen = a.len_before == 5 && text.len() == 4 && !text.contains('-');
    text.retain(|c| c.is_ascii_alphanumeric());
    text.make_ascii_uppercase();
    if lost_hyphen {
        text.pop();
    }
    text.truncate(CODE_CHARS);
    if text.len() >= 4 {
        text.insert(4, '-');
    }
    a.len_before = text.len();
    a.code.anchor = text.len();
    a.code.focus = text.len();
}

/// Whether the field holds a whole code.
fn whole(a: &Approve) -> bool {
    a.code.text.len() == CODE_CHARS + 1
}

/// The field changed: its shape, and whether it is now the code of the request under review.
pub fn edited(s: &mut State, _tx: &mut Tx) {
    let ui = &mut s.account;
    ui.approve.pictured = false;
    ui.approve.problem = None;
    ui.approve.looking = false;
    tidy(&mut ui.approve);
    ui.approve.typed_here = ui.dialog == Some(Dialog::ApproveReview);
    recheck(ui);
}

/// DW-A13's rule: "Approve stays disabled until the typed code matches the request found".
fn recheck(ui: &mut AccountUi) {
    let a = &mut ui.approve;
    a.matches = false;
    let (Some(request), Some(source)) = (a.request.as_ref(), ui.source.as_mut()) else {
        return;
    };
    if whole(a) {
        a.matches = source.is_code_of(request.id(), &a.code.text);
    }
}

/// Continue on DW-A12: look the code up, and open the review.
fn look_up(ui: &mut AccountUi) -> Option<&'static str> {
    ui.approve.pictured = false;
    if ui.approve.looking {
        return None;
    }
    if !whole(&ui.approve) {
        ui.approve.problem = Some(Problem::NotFound);
        return None;
    }
    let source = ui.source.as_mut()?;
    match source.look_up_sign_in(&ui.approve.code.text) {
        Some(lookup) => looked_up(ui, lookup),
        None => {
            ui.approve.problem = None;
            ui.approve.looking = true;
            None
        }
    }
}

/// The code that was typed was looked up.
fn looked_up(ui: &mut AccountUi, lookup: Lookup) -> Option<&'static str> {
    match lookup {
        Lookup::Found(request) => {
            ui.approve.request = Some(request);
            ui.approve.matches = true;
            ui.approve.problem = None;
            ui.approve.code.focused = false;
            Some("DW-A13")
        }
        Lookup::NotFound => {
            ui.approve.problem = Some(Problem::NotFound);
            None
        }
        Lookup::Offline => {
            ui.approve.problem = Some(Problem::Offline);
            None
        }
        Lookup::Refused => {
            ui.approve.problem = Some(Problem::Refused);
            None
        }
    }
}

/// The words of Windows' toast for a waiting request (DW-A11): `(title, body)`. No code and no
/// key is in it, and no Approve or Deny: approving needs the code and Windows Hello.
// Phase 2 (the engine's push, the shell's toast) calls this; until then only the tests do.
#[allow(dead_code)]
pub fn notification(request: &SignInRequest) -> (String, String) {
    (
        format!("Allow {} on {}?", request.product(), request.device()),
        format!(
            "Sign-in request from {}. Open to review it. Don't approve it if it wasn't you.",
            request.country()
        ),
    )
}

/// The toast of the request `request` was clicked (DW-A11's one action): the review of that
/// request opens, its code field empty. `false`: that request waits no more.
// Phase 2 (the shell's toast activation) calls this; until then only the tests do.
#[allow(dead_code)]
pub fn notification_clicked(s: &mut State, request: &str) -> bool {
    let Some(request) = s
        .account
        .source
        .as_ref()
        .and_then(|source| source.waiting_sign_in_request(request))
    else {
        return false;
    };
    super::go(s, "DW-A52");
    s.account.pane = Pane::ApproveReview;
    s.account.dialog = Some(Dialog::ApproveReview);
    s.account.approve = Approve::default();
    s.account.approve.request = Some(request);
    s.account.approve.code.focused = true;
    true
}

/// Approve on DW-A13: Windows Hello is asked (DW-A14). The keys leave only after it succeeds.
pub(super) fn approve(s: &mut State) {
    let ui = &mut s.account;
    if !ui.approve.matches || ui.approve.waiting || ui.approve.denying {
        return;
    }
    let (Some(request), Some(source)) = (ui.approve.request.as_ref(), ui.source.as_mut()) else {
        return;
    };
    // The account password, from the review's own field (the passkey pane's widget). It leaves the field here: the
    // source keeps one wiped copy while Windows Hello is up.
    let password = Password::from_field(&ui.approve.password.text);
    source.begin_approval(request.id(), &ui.approve.code.text, password);
    ui.approve.password = super::form::secure();
    ui.approve.waiting = true;
    ui.approve.problem = None;
    ui.approve.code.focused = false;
    ui.dialog = Some(Dialog::ApproveHello);
}

#[cfg(test)]
pub fn look_up_for_tests(s: &mut State) -> Option<&'static str> {
    look_up(&mut s.account)
}
/// Tests outside this lane press Approve through these.
#[cfg(test)]
pub fn press_approve(s: &mut State) {
    approve(s);
}
#[cfg(test)]
pub fn press_approve_tx(s: &mut State, _tx: &mut Tx) {
    approve(s);
}

/// Deny (the button, and Esc): the request ends with nothing shared. A prompt that is up goes first.
fn deny(s: &mut State) {
    let ui = &mut s.account;
    if ui.approve.denying {
        return;
    }
    let (Some(request), Some(source)) = (ui.approve.request.as_ref(), ui.source.as_mut()) else {
        return;
    };
    if ui.approve.waiting {
        source.cancel_approval(request.id());
        ui.approve.waiting = false;
    }
    let ended = source.deny_in_review(request.id());
    // A denial needs no password: what was typed goes with the press.
    ui.approve.password = super::form::secure();
    match ended {
        Some(ended) => denied_as(ui, ended),
        None => ui.approve.denying = true,
    }
}

/// Beebeeb answered the denial.
fn denied_as(ui: &mut AccountUi, ended: Denial) {
    let end = match ended {
        Denial::Denied => Dialog::ApproveDenied,
        Denial::Expired => Dialog::ApproveExpired { handled: false },
        Denial::AlreadyHandled => Dialog::ApproveExpired { handled: true },
        Denial::ApprovedHere => Dialog::ApproveTooLate,
        Denial::Offline => Dialog::ApproveUnsure { denying: true },
    };
    finish(ui, end);
}

/// Show how the request ended. The code is wiped; the request's name stays for the words.
fn finish(ui: &mut AccountUi, end: Dialog) {
    let request = ui.approve.request.take();
    ui.approve = Approve::default();
    ui.approve.request = request;
    ui.dialog = Some(end);
}

/// Windows Hello's answer, and a request that ran out under review. An answer is applied only
/// by the wait it answers. `true`: something changed.
pub fn poll(s: &mut State) -> bool {
    let ui = &mut s.account;
    let Some(source) = ui.source.as_mut() else {
        return false;
    };
    // An answer names its request. One that is not for the wait that is open (a prompt that was
    // left, a lock, a request that is not the one on screen) is taken and dropped, whatever shows.
    let answer = source.approval_answer();
    let looked = source.lookup_answer();
    let denied = source.denial_answer();
    if !ours(ui.pane) {
        return false;
    }
    // Only the page that still waits for its lookup takes the answer; the source holds the request either way.
    if ui.pane == Pane::ApproveCode
        && ui.approve.looking
        && let Some(lookup) = looked
    {
        ui.approve.looking = false;
        if let Some(frame) = looked_up(ui, lookup) {
            super::go(s, frame);
        }
        return true;
    }
    if ui.approve.denying {
        // The denial says how the request ended: nothing else does while it is out.
        let ended = denied.filter(|(id, _)| ui.approve.request.as_ref().is_some_and(|shown| shown.id() == id));
        let Some((_, ended)) = ended else {
            return false;
        };
        ui.approve.denying = false;
        denied_as(ui, ended);
        return true;
    }
    if ui.dialog == Some(Dialog::ApproveUnsure { denying: false }) {
        // The result was not known. Only "approved", for this request, settles it: any other
        // late word cannot say whether this PC's claim went through.
        let settled = matches!((&answer, ui.approve.request.as_ref()),
            (Some((id, Approval::Approved)), Some(shown)) if *id == shown.id());
        if settled {
            finish(ui, Dialog::ApproveApproved);
        }
        return settled;
    }
    if ui.approve.waiting && ui.dialog == Some(Dialog::ApproveHello) {
        let Some((id, answer)) = answer else {
            return false;
        };
        if ui.approve.request.as_ref().is_none_or(|shown| shown.id() != id) {
            return false;
        }
        ui.approve.waiting = false;
        match answer {
            Approval::Approved => finish(ui, Dialog::ApproveApproved),
            Approval::Expired => finish(ui, Dialog::ApproveExpired { handled: false }),
            Approval::AlreadyHandled => finish(ui, Dialog::ApproveExpired { handled: true }),
            // Back to the review; nothing was sent.
            Approval::Cancelled => ui.dialog = Some(Dialog::ApproveReview),
            // Provably not sent: back to the review, which says so.
            Approval::Offline => {
                ui.approve.problem = Some(Problem::Offline);
                ui.dialog = Some(Dialog::ApproveReview);
            }
            Approval::WrongPassword => {
                ui.approve.problem = Some(Problem::WrongPassword);
                ui.dialog = Some(Dialog::ApproveReview);
            }
            Approval::NoHello => {
                ui.approve.problem = Some(Problem::NoHello);
                ui.dialog = Some(Dialog::ApproveReview);
            }
            Approval::Refused => {
                ui.approve.problem = Some(Problem::Refused);
                ui.dialog = Some(Dialog::ApproveReview);
            }
            Approval::Unknown => finish(ui, Dialog::ApproveUnsure { denying: false }),
        }
        return true;
    }
    if ui.dialog == Some(Dialog::ApproveReview)
        && let Some(request) = ui.approve.request.as_ref()
        && let Some(gone) = source.sign_in_request_gone(request.id())
    {
        let handled = gone == Denial::AlreadyHandled;
        finish(ui, Dialog::ApproveExpired { handled });
        return true;
    }
    false
}

/// Esc on this flow's dialogs. On the review it is Deny (the board); on a result it is the
/// result's one button. `false`: not this file's to answer.
pub fn on_escape(s: &mut State) -> bool {
    match s.account.dialog {
        Some(Dialog::ApproveReview | Dialog::ApproveHello) => deny(s),
        Some(
            Dialog::ApproveApproved
            | Dialog::ApproveDenied
            | Dialog::ApproveTooLate
            | Dialog::ApproveUnsure { denying: false },
        ) => super::go(s, "DW-A55"),
        Some(Dialog::ApproveExpired { .. } | Dialog::ApproveUnsure { denying: true }) => super::go(s, "DW-A51"),
        _ => return false,
    }
    true
}

fn field_key(s: &mut State, ev: &rune::KeyEvent, tx: &mut Tx) -> bool {
    ev.key == rune::Key::Escape && super::on_key(s, ev, tx)
}

/// The code field as the end of a row (a 28 high well, as the board draws it). It is the ONLY place the typed code is
/// drawn: Rune's secure text input, the gate's value node (a borrowed `&str`, never copied) and its width. `inert`: the
/// copy under a dialog, which takes no keys, no focus and no edit.
fn code_well(a: &Approve, label: &'static str, index: usize, input_key: &'static str, error: bool, inert: bool, t: &Theme) -> El {
    let key = format!("field-{index}");
    let style = au::type_au::FIELD_MONO;
    let chars = a.code.text.chars().count();
    let width = if chars > 0 {
        kit::note_text(&format!("{key}-value"), &format!("{key}-value-box"), &a.code.text, style, t.text);
        au_entry::mono_width(chars, style)
    } else {
        0.0
    };
    let input = rune::text_input(&a.code, style)
        .key(input_key)
        .label(label)
        .single_line()
        .color(t.text)
        .caret(t.accent_deep, t.selection)
        .invalid(error)
        .grow(1.0)
        .min_w(0.0);
    let input = if inert {
        input
            .on_edit(|s: &mut State| &mut s.account.form.sink)
            .disabled(true)
            .focusable(false)
    } else {
        input
            .on_edit(|s: &mut State| &mut s.account.approve.code)
            .on_input_change(edited)
            .on_input_key(field_key)
    };
    let mut well = row()
        .key(key.clone())
        .w_full()
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center_y()
        .radius(6.0)
        .border_layout();
    well = if error {
        well.fill(t.field)
            .border(1.0, t.red)
            .box_shadow(kit::ring(3.5, t.red.alpha(0.16)))
    } else if a.pictured {
        well.fill(t.card)
            .border(1.0, t.accent_deep)
            .box_shadow(kit::ring(3.0, t.accent.alpha(0.30)))
    } else {
        well.fill(t.field)
            .border(1.0, rune::Color::TRANSPARENT)
            .box_shadow(kit::ring_inset(t.separator))
            .focus_within_ring(1.0, -1.0, t.accent_deep)
    };
    let mut typed = row().grow(1.0).min_w(0.0).h_full().center_y().child(input).child(
        el().key(format!("{key}-value-box"))
            .a11y_hidden()
            .absolute(0.0, 0.0)
            .w(width)
            .h_full(),
    );
    if a.pictured && !error {
        // The board's caret on a headless render (no keyboard focus there).
        typed = typed.child(
            el().key(format!("{key}-caret"))
                .a11y_hidden()
                .absolute(width + 1.0, 3.5)
                .w(1.5)
                .h(17.0)
                .fill(t.accent_deep),
        );
    }
    if error || a.pictured || inert {
        well.child(typed)
    } else {
        // The 3px ring follows real focus too: it is the wrap's, around the well's own 1px line.
        el()
            .w_full()
            .radius(6.0)
            .focus_within_ring(3.0, 0.0, t.accent.alpha(0.30))
            .child(well.child(typed))
    }
}

fn problem_words(problem: Option<Problem>) -> Option<&'static str> {
    problem.map(|p| match p {
        Problem::NotFound => NOT_FOUND,
        Problem::Offline => OFFLINE,
        Problem::WrongPassword => WRONG_PASSWORD,
        Problem::NoHello => NO_HELLO,
        Problem::Refused => REFUSED,
    })
}

const CODE_TITLE: &str = "Code on the other device";

/// The code's row: the scan symbol, its words and the field at the end (index 0 of its view).
fn code_row(a: &Approve, key: &str, title: &'static str, desc: Option<&str>, error: bool, t: &Theme) -> El {
    let mut r = grid::Row::new(&icons::SCAN, title, grid::End::Field(code_well(a, title, 0, CODE_KEY, error, false, t)));
    if let Some(d) = desc {
        r = r.description(d);
    }
    grid::row(key, r, t)
}

/// A line under a card in the error's ink, in line with the group titles.
fn red_note(key: &str, words: &str, t: &Theme) -> El {
    kit::label(key, words, grid::grid::ROW_DESC, crate::theme::tokens::red_text(t.dark))
        .role("alert")
        .wrap()
        .w_full()
        .px(grid::grid::GROUP_INSET)
}

/// DW-A12: type the code the other device shows.
pub fn code_pane(a: &Approve, t: &Theme) -> El {
    code_page(a, false, t)
}

/// The code page; `inert`: the one under a dialog, whose field is a picture of the typed code.
fn code_page(a: &Approve, inert: bool, t: &Theme) -> El {
    let error = if inert { None } else { problem_words(a.problem) };
    let r = if inert {
        let r = grid::Row::new(
            &icons::SCAN,
            CODE_TITLE,
            grid::End::Field(code_well(a, CODE_TITLE, 9, "acct-approve-code-behind", false, true, t)),
        )
        .description("Eight characters, shown as XXXX-XXXX.");
        grid::row("row-code", r, t)
    } else {
        code_row(a, "row-code", CODE_TITLE, Some("Eight characters, shown as XXXX-XXXX."), error.is_some(), t)
    };
    let note = if error.is_some() { None } else { Some("Or scan its QR code with your iPhone instead.") };
    let mut card = col().key("approve-card").w_full().gap(8.0).child(grid::group("group-code", None, vec![r], note, t));
    if let Some(words) = error {
        card = card.child(red_note("field-0-msg", words, t));
    }
    let mut go_on = set::button(if inert { "btn-behind" } else { "btn-0" }, "Continue", None, Look::Primary, Size::Medium, a.looking, t);
    if !inert && !a.looking {
        go_on = go_on.default_button().on_press(super::act(look_up));
    }
    grid::page(
        grid::Header::new("Sign in a new device")
            .description("Type the code the new device is showing. Only approve a device of your own.")
            .back(grid::Back {
                label: "Security",
                go: |s: &mut State| {
                    super::go(s, "DW-A52");
                },
            }),
        vec![card, grid::buttons_under("approve-actions", go_on, Vec::new(), t)],
        t,
    )
}

/// The password on the review: its own row in its own card, the field at the end; the keys-sharing words under it
/// (a wrong password replaces them with its error).
fn password_group(a: &Approve, t: &Theme) -> El {
    let wrong = a.problem == Some(Problem::WrongPassword);
    let field = fm::bare_field(
        1,
        &Field {
            label: "Password",
            icon: None,
            message: if wrong { Some(WRONG_PASSWORD) } else { None },
            error: wrong,
            input_key: PASSWORD_KEY,
        },
        &a.password,
        |s: &mut State| &mut s.account.approve.password,
        t,
    );
    let r = grid::row(
        "row-password",
        grid::Row::new(&icons::PADLOCK, "Password", grid::End::Field(field)).description("To confirm it's you"),
        t,
    );
    let words = concat!(
        "Used only after ",
        beebeeb_engine::unlock_name!(),
        " confirms it. Approving shares the keys that unlock your Drive and Pass data with that device, encrypted for it alone. Beebeeb can't read them."
    );
    if wrong {
        col().key("approve-password-group")
            .w_full()
            .gap(8.0)
            .child(grid::group("group-password", None, vec![r], None, t))
            .child(red_note("field-1-msg", WRONG_PASSWORD, t))
    } else {
        grid::group("group-password", None, vec![r], Some(words), t)
    }
}

/// What `shell` draws: the words, the body and the two buttons of one dialog.
struct ShellSpec<'a> {
    alert: bool,
    name: &'a str,
    title: &'a str,
    sub: Option<&'a str>,
    body: Vec<El>,
    cancel: Option<El>,
    action: El,
}

/// A dialog of this flow (`.au-scrim` + `.wn-dlg`, 440 wide) on the skin's own sheet: attached under the title bar on
/// macOS, centred on Windows. A dialog taller than the window scrolls in its body; the head and the buttons stay in
/// view. Modal: Tab stays inside, the pane behind takes no press, Esc is this flow's Esc.
fn shell(spec: ShellSpec, t: &Theme) -> El {
    let ShellSpec { alert, name, title, sub, body, cancel, action } = spec;
    let skin = skin::current();
    let foot = match cancel {
        Some(cancel) => skin.dialog_buttons(cancel, action),
        None => vec![action],
    };
    let d = Card {
        alert,
        attached: skin == Skin::Mac,
        side: Some(dialog::SETTINGS_SIDE),
        scroll: true,
        head: Head::Title {
            title,
            sub: sub.map(dialog::Sub::Wrap),
        },
        body,
        foot: Foot::Row(foot),
        ..Card::new("dlg", name, DIALOG_W)
    };
    let card = dialog::dialog(d, t);
    let scrim = match skin {
        Skin::Windows => dialog::scrim(0.0, card, t),
        // A column, so a card taller than the window shrinks (its body scrolls) instead of running off the window.
        Skin::Mac => col()
            .key("scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .items_center()
            .fill(crate::ui::settings_dialog::scrim_color(t))
            .child(card),
    };
    scrim.modal(false, |s: &mut State| {
        on_escape(s);
    })
}

fn foot_button(index: usize, label: &str, look: Look, dimmed: bool, t: &Theme) -> El {
    super::forms::button(index, label, look, dimmed, t).0
}

/// The question at the head of the review: the product and the device as it named itself.
fn question(request: &SignInRequest) -> String {
    format!("Allow {} on {}?", request.product(), request.device())
}

const REVIEW_SUB: &str = "Someone asked to sign in to your Beebeeb account. Only approve it if that was you.";

/// The review's buttons as (Deny, Approve): Approve is the only amber; Deny is not styled as destructive.
fn review_foot(a: &Approve, waiting: bool, t: &Theme) -> (El, El) {
    let live = a.matches && !waiting && !a.denying;
    let mut yes = foot_button(0, "Approve", Look::Primary, !a.matches || a.denying, t);
    if live {
        // Approve never holds the keyboard when the review opens, and it is the default (the board: "Enter is
        // Approve only when the code matches") only once the code was typed here, under the facts. A review that
        // opens with the code typed on DW-A12 takes no Enter: a second or a repeating Enter must not reach Windows
        // Hello.
        yes = yes.on_press(approve);
        if a.typed_here {
            yes = yes.default_button();
        }
    }
    let mut no = foot_button(1, "Deny", Look::Plain, a.denying, t);
    if waiting && !a.denying {
        // While Windows Hello is up Deny is the one thing this dialog can do.
        no = no.autofocus();
    }
    if !a.denying {
        no = no.on_press(deny);
    }
    (no, yes)
}

/// DW-A13: everything the server knows about the request, the code, Approve and Deny.
fn review(a: &Approve, request: &SignInRequest, t: &Theme) -> El {
    let fact = |list: usize, index: usize, icon: &'static rune::Icon, label: &str, value: String| {
        grid::row(
            &format!("fact-{list}-{index}"),
            grid::Row::new(icon, label, grid::End::Value(value)),
            t,
        )
    };
    let mut body = Vec::new();
    if request.unusual_place() {
        body.push(grid::notice(
            "notice-unusual",
            grid::Notice {
                tone: grid::NoticeTone::Error,
                text: format!(
                    "Unusual place. Beebeeb has not seen a sign-in from {} on this account before. Don't approve it unless that is you.",
                    request.country()
                ),
                action: None,
            },
            t,
        ));
    }
    if let Some(words) = match a.problem {
        Some(problem @ (Problem::Offline | Problem::NoHello | Problem::Refused)) => problem_words(Some(problem)),
        _ => None,
    } {
        body.push(grid::notice(
            "notice-problem",
            grid::Notice {
                tone: grid::NoticeTone::Error,
                text: words.to_owned(),
                action: None,
            },
            t,
        ));
    }
    let mut measured = grid::group(
        "group-measured",
        Some("Measured by Beebeeb"),
        vec![
            fact(1, 0, &icons::GLOBE, "Country", request.country().to_owned()),
            fact(1, 1, &icons::ACTIVITY, "Network address", request.address().to_owned()),
            fact(1, 2, &icons::CLOCK, "Asked at", request.asked_at().to_owned()),
        ],
        None,
        t,
    );
    if a.matches && !a.typed_here {
        // The review opened with the code already typed: the keyboard starts on the facts, where Enter does
        // nothing, never on Approve.
        measured = measured.focusable(true).autofocus();
    }
    body.push(measured);
    body.push(grid::group(
        "group-reported",
        Some("Reported by that device (it can be wrong)"),
        vec![
            fact(2, 0, &icons::DEVICE_PHONE, "Name", request.device().to_owned()),
            fact(2, 1, &icons::FOLDER, "App", request.app().to_owned()),
            code_row(a, "row-dlg-code", "Code shown on that screen", None, false, t),
        ],
        None,
        t,
    ));
    body.push(password_group(a, t));
    let (deny_b, approve_b) = review_foot(a, false, t);
    shell(
        ShellSpec {
            alert: false,
            name: "dialog",
            title: &question(request),
            sub: Some(REVIEW_SUB),
            body,
            cancel: Some(deny_b),
            action: approve_b,
        },
        t,
    )
}

/// DW-A14: Windows Hello is asking (Windows draws its prompt over this). What approving shares is said under the code:
/// it is encryption state.
fn hello(a: &Approve, request: &SignInRequest, t: &Theme) -> El {
    let body = vec![grid::group(
        "group-hello",
        None,
        vec![code_row(a, "row-dlg-code", "Code shown on that screen", None, false, t)],
        Some("Approving shares your keys with that device. It receives the keys that unlock your Drive and Pass data, encrypted for it alone. Beebeeb can't read them."),
        t,
    )];
    let (deny_b, approve_b) = review_foot(a, true, t);
    shell(
        ShellSpec {
            alert: false,
            name: "dialog",
            title: &question(request),
            sub: Some(REVIEW_SUB),
            body,
            cancel: Some(deny_b),
            action: approve_b,
        },
        t,
    )
}

/// A footer button of a result: its label and what a press does.
type Button<'a> = (&'a str, fn(&mut State));

/// A result: what happened in one sentence, an optional notice, and its buttons: the way on (plain) and the primary one
/// (amber), in the skin's order. The primary is the Enter button.
fn result(
    title: &str,
    words: &str,
    body: Vec<El>,
    plain: Option<Button<'_>>,
    primary: Button<'_>,
    t: &Theme,
) -> El {
    result_out(title, words, body, plain, primary, false, t)
}

/// [`result`], whose primary button waits for its answer while `out`.
fn result_out(
    title: &str,
    words: &str,
    body: Vec<El>,
    plain: Option<Button<'_>>,
    primary: Button<'_>,
    out: bool,
    t: &Theme,
) -> El {
    let cancel = plain.map(|(label, go)| foot_button(1, label, Look::Plain, false, t).on_press(go));
    let mut action = foot_button(0, primary.0, Look::Primary, out, t);
    if !out {
        action = action.default_button().on_press(primary.1);
    }
    shell(ShellSpec { alert: true, name: title, title, sub: Some(words), body, cancel, action }, t)
}

fn to_devices(s: &mut State) {
    super::go(s, "DW-A55");
}
fn to_security(s: &mut State) {
    super::go(s, "DW-A52");
}
fn to_account(s: &mut State) {
    super::go(s, "DW-A51");
}

/// DW-A15: approved, and where to undo it (a normal sign-out of that session: no Undo here).
fn approved(request: &SignInRequest, t: &Theme) -> El {
    result(
        "Approved",
        &format!(
            "{} is signed in on {}. You can sign that device out any time in Devices and sessions.",
            request.product(),
            request.device()
        ),
        Vec::new(),
        Some(("See devices and sessions", to_devices)),
        ("Done", to_security),
        t,
    )
}

/// DW-A16: denied, what was and was not done, and what to check if it was not them.
fn denied(request: &SignInRequest, t: &Theme) -> El {
    let notice = grid::notice(
        "notice-denied",
        grid::Notice {
            tone: grid::NoticeTone::Error,
            text: "Didn't start this? Someone may have your email. Change your password, and check Devices and sessions.".into(),
            action: None,
        },
        t,
    );
    result(
        "Denied",
        &format!("Nothing was signed in on {} and no keys were shared.", request.device()),
        vec![notice],
        Some(("Check devices and sessions", to_devices)),
        ("Done", to_security),
        t,
    )
}

/// DW-A17: the request ran out, or another device answered it first.
fn expired(handled: bool, t: &Theme) -> El {
    let (title, words) = if handled {
        (
            "Already handled",
            concat!("Another of your devices answered this request. Nothing was approved from ", beebeeb_engine::device_word!(), "."),
        )
    } else {
        (
            "This request expired",
            "Requests last 5 minutes. Nothing was approved. If it was you, ask for a new code on the other device.",
        )
    };
    result(title, words, Vec::new(), None, ("Done", to_account), t)
}

/// No board frame of its own before this one. The server could not be reached, so this PC cannot say how the request
/// ended, and says exactly that: never "nothing was approved". `out`: "Try again" was pressed and is not answered yet.
fn unsure(denying: bool, request: &SignInRequest, out: bool, t: &Theme) -> El {
    if denying {
        return result_out(
            "Not denied",
            "Beebeeb can't be reached, so the request is still open. It closes by itself 5 minutes after it was asked.",
            Vec::new(),
            Some(("Close", to_account)),
            ("Try again", |s: &mut State| deny(s)),
            out,
            t,
        );
    }
    result(
        "Result not known",
        &format!(
            concat!("Beebeeb could not be reached after the keys were sent, so ", beebeeb_engine::device_word!(), " does not know whether {} was signed in. A new session in Devices and sessions means it was."),
            request.device()
        ),
        Vec::new(),
        Some(("Done", to_security)),
        ("Check devices and sessions", to_devices),
        t,
    )
}

/// Deny came after this PC's own approval had gone through: say what happened and where to undo it.
fn too_late(request: &SignInRequest, t: &Theme) -> El {
    result(
        "Already approved",
        &format!(
            concat!(beebeeb_engine::device_word_cap!(), "'s approval reached Beebeeb before the denial. {} is signed in on {}. Sign that device out in Devices and sessions if that was a mistake."),
            request.product(),
            request.device()
        ),
        Vec::new(),
        Some(("Done", to_security)),
        ("See devices and sessions", to_devices),
        t,
    )
}

/// The page under this flow's dialogs (the code page, its field a picture of the typed code), and the dialog that is
/// open.
pub fn review_pane(_source: &dyn AccountSource, a: &Approve, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    let over = match (dialog, a.request.as_ref()) {
        (Some(Dialog::ApproveReview), Some(request)) => Some(review(a, request, t)),
        (Some(Dialog::ApproveHello), Some(request)) => Some(hello(a, request, t)),
        (Some(Dialog::ApproveApproved), Some(request)) => Some(approved(request, t)),
        (Some(Dialog::ApproveDenied), Some(request)) => Some(denied(request, t)),
        (Some(Dialog::ApproveExpired { handled }), _) => Some(expired(*handled, t)),
        (Some(Dialog::ApproveUnsure { denying }), Some(request)) => Some(unsure(*denying, request, a.denying, t)),
        (Some(Dialog::ApproveTooLate), Some(request)) => Some(too_late(request, t)),
        _ => None,
    };
    (code_page(a, true, t), over)
}

/// The board's frames of this flow as scenes: `fill` is what the code field holds.
pub fn scene(s: &mut State, frame: &'static str) {
    use super::source::BoardAccount;
    let mut account = BoardAccount::new();
    if frame == "DW-A14" {
        account = account.holding_hello();
    }
    s.account.source = Some(Box::new(account));
    super::go(s, "DW-A12");
    let typed = if frame == "DW-A12" {
        &BOARD_REQUEST_CODE[..5]
    } else {
        BOARD_REQUEST_CODE
    };
    super::form::type_in(&mut s.account.approve.code, typed);
    s.account.approve.len_before = typed.len();
    if frame == "DW-A12" {
        // A headless render has no keyboard focus: the board's focused field is drawn as shapes.
        s.account.approve.pictured = true;
        s.account.approve.code.focused = false;
        return;
    }
    if let Some(next) = look_up(&mut s.account) {
        super::go(s, next);
    }
    match frame {
        "DW-A13" => {
            // The board's review holds a typed password (twelve masked characters), no field in focus.
            super::form::type_in(&mut s.account.approve.password, "............");
            s.account.approve.password.focused = false;
        }
        "DW-A14" => approve(s),
        "DW-A15" => {
            approve(s);
            poll(s);
        }
        "DW-A16" => deny(s),
        "DW-A17" => finish(&mut s.account, Dialog::ApproveExpired { handled: false }),
        _ => {}
    }
}

/// The design frames of this page as scenes (`scenes/approve.rs`): `name` is the frame without its size and theme.
pub fn scene_named(s: &mut State, name: &str) {
    use super::source::BoardAccount;
    // Which request the frame shows, and how far its flow has gone.
    let (code, flow) = match name {
        "A-approve" => (BOARD_REQUEST_CODE, "code"),
        "A-approve-error" => ("K7QM-4WTB", "error"),
        "A-approve-unusual" => (UNUSUAL_REQUEST_CODE, "review"),
        _ => (BOARD_REQUEST_CODE, name),
    };
    s.account.source = Some(Box::new(BoardAccount::new()));
    super::go(s, "DW-A12");
    super::form::type_in(&mut s.account.approve.code, code);
    s.account.approve.len_before = code.len();
    if matches!(flow, "code" | "error") {
        if flow == "code" {
            // A headless render has no keyboard focus: the board's focused field is drawn as shapes.
            s.account.approve.pictured = true;
            s.account.approve.code.focused = false;
        } else {
            look_up(&mut s.account);
            s.account.approve.code.focused = false;
        }
        return;
    }
    if let Some(next) = look_up(&mut s.account) {
        super::go(s, next);
    }
    // The review holds a typed password (twelve masked characters), no field in focus.
    super::form::type_in(&mut s.account.approve.password, "............");
    s.account.approve.password.focused = false;
    match flow {
        "A-approve-done" => {
            approve(s);
            poll(s);
        }
        "A-approve-denied" => deny(s),
        "A-approve-expired" => finish(&mut s.account, Dialog::ApproveExpired { handled: false }),
        "A-approve-handled" => finish(&mut s.account, Dialog::ApproveExpired { handled: true }),
        "A-approve-not-denied" => finish(&mut s.account, Dialog::ApproveUnsure { denying: true }),
        "A-approve-unknown" => finish(&mut s.account, Dialog::ApproveUnsure { denying: false }),
        "A-approve-too-late" => finish(&mut s.account, Dialog::ApproveTooLate),
        _ => {}
    }
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
