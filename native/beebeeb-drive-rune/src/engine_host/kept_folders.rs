//! The folders with files of the signed-in account that were not sent, for Settings on a Mac (`frames/settings/kept_here.rs`):
//! read from the engine for the session on screen, shown in Finder, and dismissed. Windows has them from
//! `found_while_paused.rs`, together with the changes held there.
//!
//! Rules:
//! - Every call runs on a worker, and each answer comes back through [`Here::pump`]; the window's thread never waits.
//! - A dismiss carries the session turn its line was READ under, so the engine leaves another session's lines alone.
//! - What was read for another session is dropped. Dismiss forgets the line, never the folder.
//!
//! Must not: log a folder, or read the settings file itself.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::{CredentialStores, Engine};

use super::on_worker;
use crate::frames::settings::kept_here::{Here, KeptFolder, Pumped, Which};
use crate::frames::this_pc::found_while_paused::{Action, Card};

#[cfg(test)]
#[path = "kept_folders_tests.rs"]
mod tests;

/// What the window says, once, when Finder could not be asked for a folder.
pub const NOT_OPENED: &str = "Could not open Finder";

/// What the lines ask of the engine and of Finder. The app's is `Engine`; a test's records what it was asked.
pub trait Folders: Send + Sync + 'static {
    fn turn(&self) -> SessionGeneration;
    /// The folders with files that were not sent, each with whether they are certainly this account's. A worker's.
    fn unsent(&self, turn: SessionGeneration) -> Vec<(String, bool)>;
    /// The person dismissed the line of `folder`: it is not named again, and nothing in it changes. A worker's.
    fn forget(&self, turn: SessionGeneration, folder: &str);
    /// Show `folder` in Finder; `false`: it was not asked. A worker's.
    fn show(&self, folder: &Path) -> bool;
}

impl<C: CredentialStores> Folders for Engine<C> {
    fn turn(&self) -> SessionGeneration {
        self.session_turn()
    }
    fn unsent(&self, turn: SessionGeneration) -> Vec<(String, bool)> {
        self.kept_unsent_folders_for(turn)
    }
    fn forget(&self, turn: SessionGeneration, folder: &str) {
        if self.forget_kept_unsent_folder_for(turn, folder).is_err() {
            tracing::warn!("settings: the kept folder could not be dismissed");
        }
    }
    #[cfg(target_os = "macos")]
    fn show(&self, folder: &Path) -> bool {
        crate::shell::settings_open_finder::show_in_finder(folder)
    }
    #[cfg(not(target_os = "macos"))]
    fn show(&self, _: &Path) -> bool {
        false
    }
}

/// One worker's answer.
enum Answer {
    /// The folders, with the turn they were read under.
    Read(SessionGeneration, Vec<KeptFolder>),
    Shown(bool),
}

/// The lines the page holds, and the asks it makes.
pub struct KeptFolders<E: Folders> {
    engine: Arc<E>,
    /// A Mac holds no changes for an answer: always empty.
    card: Card,
    folders: Vec<KeptFolder>,
    /// The session of the read: a dismiss is stamped with it.
    turn: Option<SessionGeneration>,
    /// Dismissed since the page opened: a read that began before the dismiss was written does not bring them back.
    dismissed: Vec<String>,
    /// One read or dismiss at a time, so the last answer is of the last one.
    steps: Arc<Mutex<()>>,
    /// Finder was not asked: the window says so once.
    not_opened: bool,
    /// Asks whose answer did not come yet.
    out: usize,
    tx: mpsc::Sender<Answer>,
    rx: mpsc::Receiver<Answer>,
}

impl<E: Folders> KeptFolders<E> {
    pub fn new(engine: Arc<E>) -> Self {
        let (tx, rx) = mpsc::channel();
        KeptFolders {
            engine,
            card: Card::default(),
            folders: Vec::new(),
            turn: None,
            dismissed: Vec::new(),
            steps: Arc::default(),
            not_opened: false,
            out: 0,
            tx,
            rx,
        }
    }
}

/// The folders that are there now, as lines.
fn read<E: Folders>(engine: &E, turn: SessionGeneration) -> Vec<KeptFolder> {
    engine
        .unsent(turn)
        .into_iter()
        .filter(|(folder, _)| Path::new(folder).is_dir())
        .map(|(folder, own)| KeptFolder {
            which: if own { Which::Unsent } else { Which::UnsentOfSomebody },
            folder,
        })
        .collect()
}

impl<E: Folders> Here for KeptFolders<E> {
    fn card(&self) -> &Card {
        &self.card
    }

    fn folders(&self) -> &[KeptFolder] {
        &self.folders
    }

    fn opened(&mut self) {
        self.dismissed.clear();
        self.out += 1;
        let (engine, tx, steps) = (self.engine.clone(), self.tx.clone(), self.steps.clone());
        on_worker("kept-folders", move || {
            let _one = steps.lock().unwrap_or_else(PoisonError::into_inner);
            let turn = engine.turn();
            let _ = tx.send(Answer::Read(turn, read(&*engine, turn)));
        });
    }

    /// The card is empty here, so it has no button to press.
    fn press(&mut self, _: Action) {}

    fn show(&mut self, folder: &KeptFolder) {
        self.out += 1;
        let (engine, tx, folder) = (self.engine.clone(), self.tx.clone(), folder.folder.clone());
        on_worker("kept-folder-show", move || {
            let _ = tx.send(Answer::Shown(engine.show(Path::new(&folder))));
        });
    }

    /// The line goes at once; the read after it brings the next folder up.
    fn dismiss(&mut self, folder: &KeptFolder) {
        let Some(turn) = self.turn else { return };
        self.folders.retain(|held| held != folder);
        self.dismissed.push(folder.folder.clone());
        self.out += 1;
        let (engine, tx, steps) = (self.engine.clone(), self.tx.clone(), self.steps.clone());
        let folder = folder.folder.clone();
        on_worker("kept-folder-dismiss", move || {
            let _one = steps.lock().unwrap_or_else(PoisonError::into_inner);
            engine.forget(turn, &folder);
            let _ = tx.send(Answer::Read(turn, read(&*engine, turn)));
        });
    }

    fn pump(&mut self) -> Pumped {
        let mut changed = false;
        while let Ok(answer) = self.rx.try_recv() {
            changed = true;
            self.out = self.out.saturating_sub(1);
            match answer {
                Answer::Read(turn, folders) => {
                    self.turn = Some(turn);
                    self.folders = folders;
                    self.folders.retain(|held| !self.dismissed.contains(&held.folder));
                }
                Answer::Shown(shown) => self.not_opened |= !shown,
            }
        }
        // Another session, or none: what was read for the last one is not shown.
        let now = self.engine.turn();
        let moved = self.turn.is_some_and(|turn| turn != now);
        if moved {
            self.turn = None;
            self.folders.clear();
            self.dismissed.clear();
            changed = true;
        }
        Pumped {
            changed,
            waits: self.out > 0,
            moved,
            toast: std::mem::take(&mut self.not_opened).then_some(NOT_OPENED),
        }
    }
}
