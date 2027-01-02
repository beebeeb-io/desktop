//! Task 2530: the question a problem's way out asks before anything changes (Sync history › Problems, DW-0428's row):
//! the two-versions answers the engine listed for the row (Keep both first, the default; Keep the other; Keep this
//! PC's), or Remove from the list's one confirmation. NOT ON THE BOARD (design deviation, flagged in `FRAMES.md`): it is
//! drawn from the kit as the Files two-versions card (DW-0429) and the Remove-all ask are, with words of its own.
//!
//! Nothing changes until an answer is pressed; Cancel, Esc and a press outside change nothing. Each answer is one
//! [`super::Ui::settle`]: the source asks the engine on its worker, for the session of the press, and says what it did.

use rune::{El, el};

use super::Asking;
use super::source::Exit;
use crate::State;
use crate::theme::scale::space;
use crate::theme::tokens::{Theme, type_};
use crate::ui::settings_dialog::{self, Weight};
use crate::ui::{banner, button, dialog, kit};

/// Remove from the list's question (the contract's words).
pub const REMOVE_TITLE: &str = "Remove this change?";
pub const REMOVE_WORDS: &str = concat!(beebeeb_engine::device_word_cap!(), " no longer has its bytes. The file on Beebeeb stays as it is.");

/// 0.9.4: the same of a delete that was not done: its item is here and in Beebeeb.
pub const REMOVE_DELETE_WORDS: &str = "It stays in Beebeeb as it is.";

/// The two-versions question's title.
pub const KEEP_TITLE: &str = "Two versions";

/// 0.9.4: the title of the question about a file that is not sent: it is no version of anything.
pub const NEW_FILE_TITLE: &str = "Upload as a new file?";

/// 0.9.5: the title of the question about a file that is only partly here.
pub const DOWNLOAD_TITLE: &str = "Download again?";

/// What each answer does, said before it is pressed: one line per answer the row offers.
pub fn keep_line(exit: Exit) -> Option<&'static str> {
    Some(match exit {
        Exit::KeepBoth => {
            concat!("Keep both saves ", beebeeb_engine::device_word!(), "'s version as a new file next to the original, or in Files when you can't add to that folder any more.")
        }
        Exit::KeepOther => {
            concat!("Keeping the other one keeps the version in Beebeeb and puts ", beebeeb_engine::device_word!(), "'s version in a folder outside Beebeeb. Settings, Sync and ", beebeeb_engine::file_manager!(), ", shows it.")
        }
        Exit::KeepThisPcs => concat!("Keeping ", beebeeb_engine::device_word!(), "'s sends it as the newest version; the other stays in the file's history."),
        Exit::UploadAsNew => {
            concat!("A copy with ", beebeeb_engine::device_word!(), "'s name and the time added goes up as a new file. This one goes once the copy is there. Nothing in Beebeeb is replaced.")
        }
        Exit::DownloadAgain => {
            concat!("The part of this file on ", beebeeb_engine::device_word!(), " goes, with any change in it, and the file in Beebeeb takes its place.")
        }
        Exit::TryAgain | Exit::RemoveFromList => return None,
    })
}

/// An answer's words on its button.
pub fn label(exit: Exit) -> &'static str {
    match exit {
        Exit::KeepBoth => "Keep both",
        Exit::KeepOther => "Keep the other",
        Exit::KeepThisPcs => concat!("Keep ", beebeeb_engine::device_word!(), "'s"),
        Exit::UploadAsNew => "Upload as a new file",
        Exit::DownloadAgain => "Download again",
        Exit::RemoveFromList => "Remove from the list",
        Exit::TryAgain => "Try again",
    }
}

fn press(exit: Exit) -> banner::Handler {
    match exit {
        Exit::KeepBoth => |s: &mut State, _| s.this_pc.settle(Exit::KeepBoth),
        Exit::KeepOther => |s: &mut State, _| s.this_pc.settle(Exit::KeepOther),
        Exit::KeepThisPcs => |s: &mut State, _| s.this_pc.settle(Exit::KeepThisPcs),
        Exit::UploadAsNew => |s: &mut State, _| s.this_pc.settle(Exit::UploadAsNew),
        Exit::DownloadAgain => |s: &mut State, _| s.this_pc.settle(Exit::DownloadAgain),
        Exit::RemoveFromList => |s: &mut State, _| s.this_pc.settle(Exit::RemoveFromList),
        Exit::TryAgain => |s: &mut State, _| {
            s.this_pc.ask_cancelled();
        },
    }
}

/// The card, over the window. Keys: `dialog-settle`, the answers `settle-<n>` in the order drawn, `settle-cancel`.
pub fn ask(asking: &Asking, t: &Theme) -> El {
    let remove = asking.exits == [Exit::RemoveFromList];
    let download = asking.exits == [Exit::DownloadAgain];
    let (name, title, body) = if remove {
        ("Remove this change", REMOVE_TITLE, Vec::new())
    } else {
        let lines = asking
            .exits
            .iter()
            .filter_map(|exit| keep_line(*exit))
            .enumerate()
            .map(|(i, line)| {
                kit::label(format!("settle-text-{i}"), line, type_::CAPTION, t.text_tertiary)
                    .wrap()
                    .w_full()
            })
            .collect();
        if asking.exits == [Exit::UploadAsNew] {
            ("Upload as a new file", NEW_FILE_TITLE, lines)
        } else if download {
            ("Download again", DOWNLOAD_TITLE, lines)
        } else {
            ("Two versions", KEEP_TITLE, lines)
        }
    };
    let mut foot = rune::col().key("settle-foot").w_full().gap(space::S8);
    for (i, exit) in asking.exits.iter().enumerate() {
        let words = label(*exit);
        // The first answer is the default (Keep both when listed), as the two-versions question draws it; the others
        // are outlined. Remove from the list and Download again are the only answer of their question, and never the default:
        // a stray Enter removes nothing.
        let b = if i == 0 {
            let b = settings_dialog::button(i, words, Weight::Primary, t).w_full();
            if remove || download { b } else { b.default_button() }
        } else {
            button::outline_button(&format!("btn-{i}"), words, None, t).w_full()
        };
        foot = foot.child(banner::pressable(b.key(format!("settle-{i}")), press(*exit)));
    }
    foot = foot.child(banner::pressable(
        settings_dialog::button(asking.exits.len(), "Cancel", Weight::Quiet, t)
            .w_full()
            .key("settle-cancel"),
        |s: &mut State, _| {
            s.this_pc.ask_cancelled();
        },
    ));
    let undone = asking.problem.starts_with(beebeeb_engine::drive_v2::status::REFUSED_DELETE);
    let sub = if remove && undone {
        REMOVE_DELETE_WORDS.to_string()
    } else if remove {
        REMOVE_WORDS.to_string()
    } else {
        asking.name.clone()
    };
    let card = dialog::card(
        name,
        if remove { 400.0 } else { 460.0 },
        title,
        Some(if remove {
            dialog::Sub::Wrap(&sub)
        } else {
            dialog::Sub::Truncate(&sub)
        }),
        body,
        foot,
        t,
    );
    // A modal's keys are heard on the modal itself (Esc says no), not on the window under it.
    el().key("dialog-settle")
        .pin(Some(0.0), Some(32.0), Some(0.0), Some(0.0))
        .child(dialog::scrim(0.0, card, t))
        .on_key(super::on_key)
        // A press outside the card does nothing; the way out is Cancel or Esc.
        .modal(false, |s: &mut State| {
            s.this_pc.ask_cancelled();
        })
}
