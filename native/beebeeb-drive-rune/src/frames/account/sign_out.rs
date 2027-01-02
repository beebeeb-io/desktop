//! The two sign-out confirms (DW-A57 "Sign out of Drive?", DW-A57a "Sign out of all Beebeeb apps"), moved here
//! UNCHANGED from the Security page, which no longer has the rows that open them (set-02). set-03 puts the rows on
//! Account and restyles the confirms; until then `go("DW-A57")` and `go("DW-A57a")` still open them, over Security.

use crate::theme::tokens::Theme;
use crate::ui::account_set::{self as set, Look, Size};
use crate::State;
use rune::El;

use super::source::{SecurityFacts, SignOutAnswer};
use super::Dialog;

/// A confirm was just asked for over the page (`go`): one this source cannot act on does not open at all, so
/// nothing that is not drawn holds the keyboard.
pub fn arrive(ui: &mut super::AccountUi) {
    // A confirm that opens starts clean: what an earlier one said (a refusal) is not this one's.
    if ui.signing_out.waiting.is_none() {
        ui.signing_out = SigningOut::default();
    }
    let facts = ui.source.as_deref().map(|s| s.security_facts());
    let may = |all: bool| {
        facts
            .as_ref()
            .is_some_and(|f| if all { f.can_sign_out_all } else { f.can_sign_out })
    };
    if (matches!(ui.dialog, Some(Dialog::SignOutApp)) && !may(false))
        || (matches!(ui.dialog, Some(Dialog::SignOutAllApps)) && !may(true))
    {
        ui.dialog = None;
    }
}

/// What stays on this computer after a sign-out and can be read by whoever uses it. On Windows a sign-out disconnects
/// the sync folder and leaves every file in it that was downloaded as an ordinary file (and the copies an Open made).
#[cfg(not(target_os = "macos"))]
macro_rules! stays_readable {
    () => {
        concat!(
            "Files you downloaded or opened stay on ",
            beebeeb_engine::device_word!(),
            " and can be opened without signing in."
        )
    };
}
/// A Mac's sign-out removes the Finder location; macOS keeps the files whose changes were not sent yet. A save made in
/// the app stays with the app and is sent after the next sign-in.
#[cfg(target_os = "macos")]
macro_rules! stays_readable {
    () => {
        "Files in Finder with changes that were not sent yet stay on this Mac and can be opened without signing in. What you saved in Beebeeb itself and was not sent yet is sent when you sign in again."
    };
}

/// What "Sign out of Drive" says it does, word for word what the sign-out does: this computer only (the account's other
/// devices keep their sessions), what stays readable here (`stays_readable`), and that the key is asked for again (a
/// sign-out removes the key this computer kept, so the next sign-in asks for the master key, the 12 words). Drive is the one app here:
/// no other product is promised. Pinned in `tests_security.rs`.
pub(super) const SIGN_OUT_THIS_APP_WORDS: &str = concat!(
    "This signs out ",
    beebeeb_engine::device_word!(),
    " only. Your other devices stay signed in. ",
    stays_readable!(),
    " To use Beebeeb here again, sign in and enter your master key (12 words)."
);

/// What either confirm adds while this computer keeps unsaved changes of closed files: the sign-out deletes them.
pub(crate) const KEPT_CHANGES_GO: &str = concat!(
    " Unsaved changes kept on ",
    beebeeb_engine::device_word!(),
    " are deleted."
);

/// A sign-out confirm was asked for: read once whether this computer keeps unsaved changes ([`KEPT_CHANGES_GO`]).
pub(super) fn read_kept(s: &mut State) {
    if matches!(s.account.dialog, Some(Dialog::SignOutApp | Dialog::SignOutAllApps)) {
        s.account.signing_out.kept = !crate::frames::viewers::office_over::recovery_pending(s).is_empty();
    }
}

/// The same for "Sign out of all Beebeeb apps" (drawn only where a source can do it; the engine's cannot).
pub(super) const SIGN_OUT_ALL_APPS_WORDS: &str = concat!(
    "Drive and Pass on ",
    beebeeb_engine::device_word!(),
    " are signed out. ",
    stays_readable!(),
    " To use them again, sign in and enter your master key (12 words). Your other devices stay signed in."
);

/// The same for "Sign out of all Beebeeb apps", naming the apps that are signed in on this computer ("Drive and VPN",
/// "Drive, Pass and VPN"): never an app that is not.
pub(super) fn all_apps_words(apps: &[&str]) -> String {
    let named = match apps {
        [] => "Drive".to_string(),
        [one] => (*one).to_string(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    };
    format!(
        concat!(
            "{} on ",
            beebeeb_engine::device_word!(),
            " are signed out. ",
            stays_readable!(),
            " To use them again, sign in and enter your master key (12 words). Your other devices stay signed in."
        ),
        named
    )
}

/// The confirm that is open over the page, if any: only for what the source can do (one that cannot sign out
/// draws none).
pub fn over(
    facts: &SecurityFacts,
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> Option<El> {
    over_with(facts, SIGN_OUT_ALL_APPS_WORDS, dialog, signing, unsaved_name, t)
}

/// [`over`] for the Account page: the all-apps confirm names the apps `apps` that are signed in.
pub fn over_for(
    facts: &SecurityFacts,
    apps: &[&str],
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> Option<El> {
    over_with(facts, &all_apps_words(apps), dialog, signing, unsaved_name, t)
}

fn over_with(
    facts: &SecurityFacts,
    all_words: &str,
    dialog: Option<&Dialog>,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> Option<El> {
    match dialog {
        Some(Dialog::SignOutApp) if facts.can_sign_out => Some(sign_out_confirm(
            "Sign out of Drive?",
            SIGN_OUT_THIS_APP_WORDS,
            "Sign out",
            false,
            signing,
            unsaved_name,
            t,
        )),
        Some(Dialog::SignOutAllApps) if facts.can_sign_out_all => Some(sign_out_confirm(
            concat!("Sign out of all Beebeeb apps on ", beebeeb_engine::device_word!(), "?"),
            all_words,
            "Sign out of all",
            true,
            signing,
            unsaved_name,
            t,
        )),
        _ => None,
    }
}

/// Where a sign-out asked from the confirm stands. Nothing of a sign-out is drawn before its answer: the
/// window leaves for the sign-in screen only on `SignOutAnswer::Done`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SigningOut {
    /// Sent, not answered yet: all apps (`true`) or this one. The confirm waits and takes no press.
    pub waiting: Option<bool>,
    /// It was refused: the confirm says why, and that nothing was signed out.
    pub refused: Option<&'static str>,
    /// An open editor holds unsaved changes: the confirm asks Save, Discard and sign out, or Cancel.
    pub unsaved: bool,
    /// Save was pressed: the confirm waits for the editor's save, then signs out. A save that did not land says so.
    pub saving: bool,
    /// The question is for "Sign out of all" (not this app only).
    pub all: bool,
    /// This computer keeps unsaved changes, which the sign-out deletes: the confirm says so.
    pub kept: bool,
}

/// What the confirm says when the save it waited for did not land.
pub(super) const NOT_SAVED: &str = "The changes were not saved. Nothing was signed out.";

/// What the confirm says while its sign-out is out.
pub(super) const SIGNING_OUT: &str = concat!(
    "Nothing is signed out until Beebeeb has answered. If it takes longer than 20 seconds, Beebeeb finishes on ",
    beebeeb_engine::device_word!(),
    " by itself."
);

/// Take in how a sign-out ended: done leaves for the sign-in screen (with the Continue as card after one app,
/// DW-A02; without it after all of them, DW-A03); refused stays on the confirm and says why.
pub(super) fn settle_sign_out(s: &mut State, all: bool, answer: SignOutAnswer) {
    match answer {
        SignOutAnswer::Done => {
            s.account.signing_out = SigningOut::default();
            s.account.dialog = None;
            super::go(s, if all { "DW-A03" } else { "DW-A02" });
        }
        SignOutAnswer::Refused(why) => {
            s.account.signing_out = SigningOut {
                refused: Some(why),
                ..SigningOut::default()
            };
            // The confirm may have been closed while it waited (Close): the refusal is said where it can be read.
            s.account.dialog = Some(if all {
                Dialog::SignOutAllApps
            } else {
                Dialog::SignOutApp
            });
        }
        SignOutAnswer::Unsaved => {
            // The editor's name, read where the open document is (nothing else says which one holds the changes).
            s.account.unsaved_name = crate::frames::viewers::unsaved_guard::name(s);
            s.account.signing_out = SigningOut {
                unsaved: true,
                all,
                ..SigningOut::default()
            };
        }
        SignOutAnswer::Pending => s.account.signing_out.waiting = Some(all),
    }
}

/// [`settle_sign_out`] for an answer that came later. Unsaved edits were typed while it was out, and it had stopped
/// sync: that starts again. The question is up over Settings; anywhere else the document says it, and what was typed
/// stays there.
pub(super) fn settle_late(s: &mut State, all: bool, answer: SignOutAnswer) {
    let unsaved = matches!(answer, SignOutAnswer::Unsaved);
    settle_sign_out(s, all, answer);
    if !unsaved {
        return;
    }
    s.shell.start_sync();
    if matches!(s.shell.app.screen(), crate::shell::app::Screen::Settings(_)) {
        // The confirm may have been closed while it waited.
        s.account.dialog = Some(if all { Dialog::SignOutAllApps } else { Dialog::SignOutApp });
        return;
    }
    s.account.signing_out = SigningOut::default();
    s.account.dialog = None;
    let words = format!("Not signed out: {} has unsaved changes.", s.account.unsaved_name);
    if let Some(ui) = s.viewer.ui.as_mut() {
        ui.toast = Some(words);
    }
}

/// The sign-out met an open editor with changes no save has landed: the shared question (`unsaved_guard`) with
/// Save (saves, then signs out), Discard and sign out (the only way they are dropped) and Cancel (Enter).
fn unsaved_confirm(title: &str, name: &str, saving: bool, t: &Theme) -> El {
    use crate::frames::viewers::unsaved_guard as guard;
    guard::question(
        title,
        &guard::words(name, saving),
        saving,
        "Discard and sign out",
        |s: &mut State, _tx: &mut rune::Tx| {
            // Save is the editor's own save; the sign-out follows when it landed (`follow_save`).
            let all = s.account.signing_out.all;
            if guard::save_open_editor(s) {
                s.account.signing_out = SigningOut {
                    saving: true,
                    all,
                    ..SigningOut::default()
                };
            } else {
                s.account.signing_out = SigningOut {
                    refused: Some(NOT_SAVED),
                    ..SigningOut::default()
                };
            }
        },
        |s: &mut State, _tx: &mut rune::Tx| {
            let all = s.account.signing_out.all;
            let Some(source) = s.account.source.as_mut() else {
                return;
            };
            let answer = if all {
                source.sign_out_all_apps()
            } else {
                source.sign_out_discarding_unsaved()
            };
            settle_sign_out(s, all, answer);
        },
        |s: &mut State, _tx: &mut rune::Tx| {
            s.account.signing_out = SigningOut::default();
            s.account.dialog = None;
        },
        t,
    )
}

/// While Save waits for the editor: when its save landed the sign-out goes on (the engine asks again, and
/// refuses if anything is still unsaved); a save that did not land says so and signs out nothing. `true`: changed.
pub(super) fn follow_save(s: &mut State, tx: &mut rune::Tx) -> bool {
    if !s.account.signing_out.saving {
        return false;
    }
    // A text editor's save answers later too: followed the same way, or what it holds would go with the session.
    let state = match s.viewer.ui.as_ref() {
        Some(ui) if ui.editor.is_some() => Some(match crate::frames::viewers::unsaved_guard::save_state(s) {
            None => (true, true),
            Some(done) => (false, !done),
        }),
        // Words typed in a cell go to the editor first, and its save is asked after that.
        ui => ui.and_then(|ui| {
            let typing = crate::frames::office::edit::sheet::holds_typed(ui);
            ui.office.edit.as_ref().map(|e| (e.saving || e.save_waits(), e.unsaved() || typing))
        }),
    };
    match state {
        Some((true, _)) => {
            tx.wake_after(std::time::Duration::from_millis(100));
            false
        }
        Some((false, true)) => {
            s.account.signing_out = SigningOut {
                refused: Some(NOT_SAVED),
                ..SigningOut::default()
            };
            true
        }
        // Saved (or the editor is gone): the engine decides whether anything is still unsaved.
        _ => {
            let all = s.account.signing_out.all;
            s.account.signing_out = SigningOut::default();
            let Some(source) = s.account.source.as_mut() else {
                return true;
            };
            let answer = if all {
                source.sign_out_all_apps()
            } else {
                source.sign_out_this_app()
            };
            settle_sign_out(s, all, answer);
            true
        }
    }
}

/// DW-A57 and DW-A57a: the scope sentence is read before the buttons; Enter is Cancel. While the sign-out is
/// out the confirm says so and neither button takes a press; it closes only with the answer.
fn sign_out_confirm(
    title: &str,
    words: &str,
    action: &str,
    all: bool,
    signing: &SigningOut,
    unsaved_name: &str,
    t: &Theme,
) -> El {
    if signing.unsaved || signing.saving {
        return unsaved_confirm(title, unsaved_name, signing.saving, t);
    }
    let waiting = signing.waiting.is_some();
    // While it is out the confirm is the busy one: "Signing out of Drive", the 20-second sentence, Close and a
    // disabled "Signing out\u{2026}". Close hides the confirm; the sign-out goes on and ends as it ends.
    let busy_title = if all {
        "Signing out of all Beebeeb apps"
    } else {
        "Signing out of Drive"
    };
    let title = if waiting { busy_title } else { title };
    let with_kept = format!("{words}{KEPT_CHANGES_GO}");
    let words = match (waiting, signing.refused) {
        (true, _) => SIGNING_OUT,
        (false, Some(why)) => why,
        (false, None) if signing.kept => &with_kept,
        (false, None) => words,
    };
    let action = if waiting { "Signing out\u{2026}" } else { action };
    let mut act = set::button("btn-1", action, None, Look::Danger, Size::Medium, waiting, t)
        .label(format!("{action}, destructive"));
    let mut cancel = set::button(
        "btn-2",
        if waiting { "Close" } else { "Cancel" },
        None,
        Look::Plain,
        Size::Medium,
        false,
        t,
    )
    .default_button();
    if waiting {
        cancel = cancel.on_press(|s: &mut State| s.account.dialog = None);
    } else {
        act = act.on_press(move |s: &mut State| {
            // Either sign-out ends this app's editors: the window asks first, the engine again before it ends them.
            if crate::frames::viewers::unsaved_guard::holds(s) {
                settle_sign_out(s, all, SignOutAnswer::Unsaved);
                return;
            }
            let Some(source) = s.account.source.as_mut() else {
                return;
            };
            let answer = if all {
                source.sign_out_all_apps()
            } else {
                source.sign_out_this_app()
            };
            settle_sign_out(s, all, answer);
        });
        cancel = cancel.on_press(|s: &mut State| s.account.dialog = None);
    }
    let foot = vec![(act, false), (cancel, true)];
    set::dialog(title, 440.0, title, words, Vec::new(), foot, t).modal(false, |s: &mut State| s.account.dialog = None)
}

/// dc-005: what a sign-out keeps and removes, with counts. Sealed staged copies stay encrypted on this PC and open
/// again after sign-in; unsaved Office recovery copies are removed. `waiting`: uploads not sent yet.
#[cfg_attr(not(test), allow(dead_code))]
pub fn sign_out_counts_words(waiting: u64, sealed: u64, office_recovery: u64) -> String {
    let plural = |n: u64, one: &str, many: &str| {
        if n == 1 {
            format!("1 {one}")
        } else {
            format!("{n} {many}")
        }
    };
    let mut out = Vec::new();
    if waiting > 0 {
        out.push(format!(
            concat!(
                "{} not sent yet stay on ",
                beebeeb_engine::device_word!(),
                " and send after you sign in again."
            ),
            plural(waiting, "change is", "changes are")
        ));
    }
    if sealed > 0 {
        out.push(format!(
            concat!(
                "{} stay encrypted on ",
                beebeeb_engine::device_word!(),
                " and open again after you sign in."
            ),
            plural(sealed, "saved copy", "saved copies")
        ));
    }
    if office_recovery > 0 {
        out.push(format!(
            "{} of unsaved Office work will be removed.",
            plural(office_recovery, "recovery copy", "recovery copies")
        ));
    }
    out.join(" ")
}

#[cfg(test)]
mod sign_out_counts_words_tests {
    use super::sign_out_counts_words;

    #[test]
    fn says_each_count_and_what_is_removed() {
        assert_eq!(sign_out_counts_words(0, 0, 0), "");
        let w = sign_out_counts_words(1, 2, 1);
        assert!(w.contains("1 change is not sent yet"), "{w}");
        assert!(w.contains("2 saved copies stay encrypted"), "{w}");
        assert!(
            w.contains("1 recovery copy of unsaved Office work will be removed"),
            "{w}"
        );
    }
}
