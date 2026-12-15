//! Files' Upload files... and Upload a folder...: the shell takes the ask the window set (`State::take_picker`), opens the
//! system's picker on a worker of its own (it BLOCKS until the person closes it: NSOpenPanel on a Mac) and hands the
//! answer to `State::picked`, which uploads what was chosen into the folder the picker was asked for, through the same
//! path a drop takes. The answer of a picker asked under an earlier session is dropped (`State::picked`), and so is one
//! that comes after the account changed. One picker at a time. The paths are the person's: never logged.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use rune::Tx;

use super::host::log;
use super::platform::{Platform, PlatformError};
use super::session_gate;
use crate::frames::files::uploads::{PickerAsk, PickerKind};
use crate::State;

type Answer = Result<Option<Vec<PathBuf>>, PlatformError>;

struct Open {
    ask: PickerAsk,
    /// The account the window showed when the picker opened.
    account: String,
    answer: mpsc::Receiver<Answer>,
}

thread_local! {
    /// The one picker open from this window's thread.
    static OPEN: RefCell<Option<Open>> = const { RefCell::new(None) };
}

/// How often the poll looks for the answer while the picker is open.
const POLL: Duration = Duration::from_millis(250);

/// The shell's poll: opens the picker the window asked for and takes the answer of one that is open. `true`: the window
/// changed.
pub fn poll(s: &mut State, tx: &mut Tx) -> bool {
    if let Some(ask) = s.take_picker() {
        open(s, ask, super::platform::current());
    }
    take_answer(s, tx)
}

fn open(s: &State, ask: PickerAsk, platform: Arc<dyn Platform>) {
    let account = match s.shell.app.account() {
        Some(account) if session_gate::open(s) => account.to_owned(),
        _ => {
            log("the upload picker was not opened: no session the window may act on");
            return;
        }
    };
    OPEN.with(|open| {
        let mut open = open.borrow_mut();
        if open.is_some() {
            log("an upload picker is open already");
            return;
        }
        let (answers, answer) = mpsc::channel();
        let (title, folders) = (ask.title.clone(), ask.kind == PickerKind::Folder);
        let started = std::thread::Builder::new().name("upload-picker".into()).spawn(move || {
            let _ = answers.send(platform.pick_upload(&title, folders));
        });
        if started.is_err() {
            log("the upload picker could not start");
            return;
        }
        *open = Some(Open { ask, account, answer });
    });
}

fn take_answer(s: &mut State, tx: &mut Tx) -> bool {
    let answered = OPEN.with(|open| {
        let mut open = open.borrow_mut();
        let waiting = open.as_ref()?;
        match waiting.answer.try_recv() {
            Err(mpsc::TryRecvError::Empty) => {
                tx.wake_after(POLL);
                None
            }
            got => open.take().map(|done| (done, got.ok())),
        }
    });
    let Some((done, answer)) = answered else {
        return false;
    };
    let now = session_gate::open(s)
        .then(|| s.shell.app.account().map(str::to_owned))
        .flatten();
    match answer {
        Some(Ok(chosen)) if now.as_deref() == Some(done.account.as_str()) => s.picked(&done.ask, chosen, tx),
        Some(Ok(_)) => {
            log("a picked upload was dropped: the session changed while the picker was open");
            false
        }
        Some(Err(error)) => {
            log(format!("the upload picker did not open ({error})"));
            false
        }
        None => {
            log("the upload picker ended early");
            false
        }
    }
}
