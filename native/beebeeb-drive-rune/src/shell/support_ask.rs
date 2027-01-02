//! Help > Report a problem where the window may show no dialog: with nobody signed in, or locked, there is no Settings
//! to open (`shell::app`: nothing of the window moves while its gate is closed), and an email app that opens alone
//! ends in "Add Account" on a Mac with no mail account, with the address of support nowhere (item 14, run 5 of the
//! real-app lane). So the menu item asks the system's own question (`Platform::ask`, a Mac's alert): it says the
//! address, **Write email** opens the draft the item opened before, **Copy address** puts the address on the
//! clipboard, **Cancel** does nothing.
//!
//! The question BLOCKS until it is answered, so it is asked on a worker of its own (as the pickers are,
//! `files_picker`) and the shell's poll takes the answer. One question at a time. A system that cannot ask opens the
//! draft as before: the item is never dead. Nothing here reads the account, a file or the engine.

use std::cell::RefCell;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use rune::Tx;

use super::host::log;
use super::platform::{Platform, PlatformError};
use crate::State;
use crate::engine_host::drive_settings::tools::SUPPORT;

pub const TITLE: &str = "Report a problem";
/// The buttons, the default first. Their places are the answers [`take`] reads.
pub const BUTTONS: [&str; 3] = ["Write email", "Copy address", "Cancel"];
const WRITE_EMAIL: usize = 0;
const COPY_ADDRESS: usize = 1;
/// The subject of the draft, as the menu item gave it before the question was there.
const SUBJECT: &str = "Beebeeb problem";

/// What the question says under its title: the address, as text a person can read out, and who the copy is for.
pub fn text() -> String {
    format!(
        "Write to {SUPPORT}.\n\nNo email app set up, or you use webmail? Copy the address and send your message from there."
    )
}

type Answer = Result<Option<usize>, PlatformError>;

thread_local! {
    /// The one question that is up, asked from this window's thread.
    static OPEN: RefCell<Option<mpsc::Receiver<Answer>>> = const { RefCell::new(None) };
}

/// How often the poll looks for the answer while the question is up.
const POLL: Duration = Duration::from_millis(250);

/// Tests only: whether a question is up and its answer not taken yet.
#[cfg(test)]
pub fn is_open() -> bool {
    OPEN.with(|open| open.borrow().is_some())
}

/// The menu item was pressed while the window may show no dialog: ask. A press while a question is up asks no second.
pub fn open(s: &State, tx: &mut Tx) {
    let platform: Arc<dyn Platform> = s.shell.platform();
    OPEN.with(|open| {
        let mut open = open.borrow_mut();
        if open.is_some() {
            log("report a problem: the question is up already");
            return;
        }
        let (answers, answer) = mpsc::channel();
        let started = std::thread::Builder::new().name("support-ask".into()).spawn(move || {
            let _ = answers.send(platform.ask(TITLE, &text(), &BUTTONS));
        });
        if started.is_err() {
            log("report a problem: the question could not start, the email app opens instead");
            write_email();
            return;
        }
        *open = Some(answer);
    });
    tx.wake_after(POLL);
}

/// The shell's poll: takes the answer of a question that is up and does what was pressed. `true`: something was done.
pub fn poll(_s: &mut State, tx: &mut Tx) -> bool {
    let answered = OPEN.with(|open| {
        let mut open = open.borrow_mut();
        match open.as_ref()?.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                tx.wake_after(POLL);
                None
            }
            got => {
                open.take();
                Some(got.ok())
            }
        }
    });
    let Some(answer) = answered else {
        return false;
    };
    take(answer, tx)
}

fn take(answer: Option<Answer>, tx: &mut Tx) -> bool {
    match answer {
        Some(Ok(Some(WRITE_EMAIL))) => {
            write_email();
            true
        }
        Some(Ok(Some(COPY_ADDRESS))) => {
            tx.copy(SUPPORT.to_string());
            true
        }
        // Cancel, Esc, or an answer that is none of the buttons.
        Some(Ok(_)) => false,
        Some(Err(error)) => {
            log(format!(
                "report a problem: the question was not shown ({error}), the email app opens instead"
            ));
            write_email();
            true
        }
        None => {
            log("report a problem: the question ended early");
            false
        }
    }
}

/// The draft to support, as the menu item opened it before the question was there.
fn write_email() {
    super::intents::open_for_signin(&super::web_pages::support_mailto(SUBJECT));
}
