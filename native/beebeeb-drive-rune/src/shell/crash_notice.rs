//! drive-complete-138b: after a crash, the next start says so. "Beebeeb closed unexpectedly last time", over the
//! window whatever it shows, once the vault is open, with "Send a report" and "Dismiss".
//!
//! - **Send a report** opens Report a problem (DW-0782) with the crash record attached: the dialog shows the
//!   record's text before anything is saved, and "Save and write email" puts it into the support bundle
//!   (`log_file::crash::attach_to_bundle`); the record file is deleted once it is in a saved bundle.
//! - **Dismiss** deletes the record file; nothing of it is said again.
//!
//! The record is the one found at start (`log_file::crash::remember_pending`), before this run could write one. Its
//! text is reduced by shape on reading: a version, `main`/`other` and `<file>.rs:<line>`, never a name, path,
//! email, key or token.

use rune::{Cx, El, Tx, el, row};

use crate::State;
use crate::log_file::crash::{self, CrashRecord};
use crate::theme::tokens;
use crate::ui::toast::{self, Lead};
use crate::ui::{banner, global_icons, kit};

pub const WORDS: &str = "Beebeeb closed unexpectedly last time";

/// The poll: the record found at start comes into the window once.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if let Some(record) = crash::take_at_start() {
        // Said once: the file goes now (Send a report keeps the text in memory), so it never comes back next start.
        let _ = std::fs::remove_file(&record.path);
        s.crash = Some(record);
        SHOWN_AT.set(None);
        return true;
    }
    // It waits for what stands before it, and for the window (a start at login opens none): its time starts at the first
    // poll that finds it shown, however long ago the poll before that was (an idle window polls seldom).
    if !shows(s) || !s.shell.main_is_visible() {
        SHOWN_AT.set(None);
        return false;
    }
    // Auto-hide: it does not stand over content for minutes.
    let left = match SHOWN_AT.get() {
        None => {
            SHOWN_AT.set(Some(std::time::Instant::now()));
            AUTO_HIDE
        }
        Some(at) => AUTO_HIDE.saturating_sub(at.elapsed()),
    };
    if left.is_zero() {
        s.crash = None;
        return true;
    }
    // The poll that hides it is asked for: an idle window has none for up to a minute.
    tx.wake_after(left);
    false
}

/// How long the notice stands before it hides by itself.
pub const AUTO_HIDE: std::time::Duration = std::time::Duration::from_secs(20);

thread_local! {
    /// When the notice came into view; `None` while it waits or there is none (the window's loop runs on one thread).
    static SHOWN_AT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// Send a report: Report a problem opens with the record attached (deleted once a bundle holding it is saved).
pub fn send(s: &mut State) {
    if let Some(record) = s.crash.take() {
        s.settings.crash_record = Some(record);
        crate::frames::settings::go(s, "DW-0782");
    }
}

/// Dismiss: the record is deleted, and nothing of it is said again.
pub fn dismiss(s: &mut State) {
    if let Some(record) = s.crash.take() {
        record.clear();
    }
}

/// Whether the notice is drawn now: there is one, the vault is open, and neither a toast nor a late password answer
/// shows. It waits for them, so two of these never stand over the lowest rows together.
fn shows(s: &State) -> bool {
    s.crash.is_some()
        && s.shell.app.gate() == crate::shell::app::GateState::Ready
        && s.live_toast().is_none()
        && !crate::frames::account::late::shows(s)
}

/// Over the window, whatever it shows, while the vault is open. One parent whether it shows or not, so the frame
/// behind keeps its identity when the notice comes and goes.
pub fn over(s: &State, cx: &mut Cx<State>, behind: El) -> El {
    let window = el().key("window-with-crash-notice").w_full().h_full().child(behind);
    if !shows(s) {
        return window;
    }
    let t = tokens::theme(crate::theme::dark(cx));
    let send_button = el()
        .key("crash-notice-send")
        .role("button")
        .label("Send a report")
        .h(24.0)
        .px(8.0)
        .radius(12.0)
        .fill(t.selection)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .center()
        .child(kit::label(
            "crash-notice-send-text",
            "Send a report",
            toast::ACTION,
            t.text,
        ));
    let dismiss_button = el()
        .key("crash-notice-dismiss")
        .role("button")
        .label("Dismiss")
        .size(24.0, 24.0)
        .radius(12.0)
        .hover(t.hover)
        .press(t.press)
        .focusable(true)
        .center()
        .child(kit::glyph(
            "crash-notice-dismiss-icon",
            &global_icons::CLOSE,
            12.0,
            t.text_secondary,
        ));
    let action = row()
        .key("crash-notice-buttons")
        .center_y()
        .gap(3.0)
        .child(banner::pressable(send_button, |s: &mut State, _: &mut Tx| send(s)))
        .child(banner::pressable(dismiss_button, |s: &mut State, _: &mut Tx| dismiss(s)));
    window.child(
        // One toast line above a toast's own place, where the late password answer stands: the two never show together
        // (`shows`).
        row()
            .key("crash-notice-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pb(84.0)
            .justify_center()
            .items_end()
            .child(toast::toast_with("crash-notice", WORDS, Lead::None, Some(action), &t)),
    )
}

/// What the Report a problem dialog shows of an attached record: its text, as it will be in the bundle.
pub fn attached_text(record: &CrashRecord) -> String {
    crash::reduce(&record.text)
}
