//! The way to support that needs no email app (fa2-support, item 14): on a Mac with no mail account, and for anyone who
//! writes from webmail, an email app that opens ends in "Add Account" and no draft. So Report a problem, Get help and
//! the Diagnostics page that exported a bundle all show the same two rows:
//!
//! - the address, as text a person can select and read out, with **Copy address**;
//! - the message (the subject, then the body the draft would have held: the app's version, the system's version and,
//!   for a problem, a line that asks for the saved bundle to be attached), with **Copy message**.
//!
//! The draft the email app opens and the message that is copied are one text (`tools::SupportMessage`). Nothing here
//! asks the system whether a mail account exists: the system can say which app handles `mailto:`, not whether it has an
//! account, so the copy path is always offered.
//!
//! Keys: `list-<L>`, `item-<L>-0` (the address), `item-<L>-1` (the message), `btn-<B>` (Copy address) and `btn-<B+1>`
//! (Copy message), for the list `L` and first button `B` the caller gives: a dialog over a page that has buttons of its
//! own takes numbers the page does not.

use crate::State;
use crate::engine_host::drive_settings::tools::{self, SUPPORT, Topic};
use crate::theme::icons_settings as ic;
use crate::theme::tokens::Theme;
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_list::{self as lists, Item, Trailing};
use rune::El;

use super::Intent;

/// The address of Beebeeb's support, as every page says it.
pub const ADDRESS: &str = SUPPORT;

/// Which copy button was pressed last (until the dialog or the page is left): it says "Copied".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Copied {
    Address,
    Message,
}

/// What a dialog or page of this group holds about writing to support.
#[derive(Default)]
pub struct HelpUi {
    pub copied: Option<Copied>,
    /// Write email was pressed and the system opened no email app: Get help says so, over its buttons that copy.
    pub not_opened: bool,
}

/// What is on the clipboard after a press of `what`: the address alone, or the message of `topic` (naming `file`, the
/// saved bundle's own name, when there is one).
pub fn copy_text(what: Copied, topic: Topic, file: Option<&str>) -> String {
    match what {
        Copied::Address => ADDRESS.to_string(),
        Copied::Message => tools::support_message(topic, file).plain(),
    }
}

/// A press of Copy address or Copy message: the text goes to the shell's clipboard (`Intent::Copy`), and the button
/// says so.
fn copy(s: &mut State, what: Copied, topic: Topic, file: Option<&str>) {
    s.settings.ask(Intent::Copy(copy_text(what, topic, file)));
    s.settings.more.help.copied = Some(what);
}

fn copy_button(index: usize, label: &str, done: bool, t: &Theme) -> El {
    controls::button(
        index,
        if done { "Copied" } else { label },
        Some(if done { &ic::CHECK } else { &ic::COPY }),
        Emphasis::Plain,
        t,
    )
}

/// The two rows, as list `list`, with the buttons `first` (Copy address) and `first + 1` (Copy message). `file`: the
/// saved bundle's own name, for a message about a problem.
pub fn block(list: usize, first: usize, topic: Topic, file: Option<&str>, copied: Option<Copied>, t: &Theme) -> El {
    let file_for_address = file.map(str::to_string);
    let file_for_message = file_for_address.clone();
    let address = lists::item_with(
        list,
        0,
        &Item::new(Some(&ic::MAIL), "Email address")
            .trailing(Trailing::Mono(ADDRESS.to_string()))
            .selectable(),
        vec![
            copy_button(first, "Copy address", copied == Some(Copied::Address), t).on_press(move |s: &mut State| {
                copy(s, Copied::Address, topic, file_for_address.as_deref());
            }),
        ],
        t,
    );
    let sub = match topic {
        Topic::Problem => "Versions, and a line to attach the file",
        Topic::Help => "Versions of Beebeeb and of the system",
    };
    let message = lists::item_with(
        list,
        1,
        &Item::new(Some(&ic::DOCUMENT), "Message").sub(sub).ruled(),
        vec![
            copy_button(first + 1, "Copy message", copied == Some(Copied::Message), t).on_press(
                move |s: &mut State| {
                    copy(s, Copied::Message, topic, file_for_message.as_deref());
                },
            ),
        ],
        t,
    );
    lists::list(
        list,
        Some("Write to support yourself"),
        vec![address, message],
        Some("No email app set up, or you use webmail? Copy the address, then the message, and send it from there."),
        t,
    )
}

/// A dialog or page left: nothing says "Copied" the next time.
pub fn reset(s: &mut State) {
    s.settings.more.help = HelpUi::default();
}
