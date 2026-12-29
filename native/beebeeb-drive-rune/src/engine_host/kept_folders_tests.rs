//! The lines of the kept folders on a Mac: what is read, shown and dismissed, and for which session (a double records
//! the asks). Every name is invented.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;

use super::{Folders, KeptFolders, NOT_OPENED};
use crate::frames::settings::kept_here::{Here, KeptFolder, Pumped, Which};

struct Double {
    turn: Mutex<u64>,
    /// Newest first; at most two are named at a time.
    unsent: Mutex<Vec<(String, bool)>>,
    forgotten: Mutex<Vec<(SessionGeneration, String)>>,
    shown: Mutex<Vec<PathBuf>>,
    finder_answers: bool,
}

impl Folders for Double {
    fn turn(&self) -> SessionGeneration {
        SessionGeneration::for_test(*self.turn.lock().unwrap())
    }
    fn unsent(&self, turn: SessionGeneration) -> Vec<(String, bool)> {
        if turn != self.turn() {
            return Vec::new();
        }
        self.unsent.lock().unwrap().iter().take(2).cloned().collect()
    }
    fn forget(&self, turn: SessionGeneration, folder: &str) {
        self.forgotten.lock().unwrap().push((turn, folder.to_string()));
        self.unsent.lock().unwrap().retain(|(held, _)| held != folder);
    }
    fn show(&self, folder: &Path) -> bool {
        self.shown.lock().unwrap().push(folder.to_path_buf());
        self.finder_answers
    }
}

/// Folders that are there, by name, in a scratch folder of the test's own.
fn there(names: &[&str]) -> (tempfile::TempDir, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    let paths = names
        .iter()
        .map(|name| {
            let path = dir.path().join(name);
            std::fs::create_dir(&path).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    (dir, paths)
}

fn double(unsent: Vec<(String, bool)>, finder_answers: bool) -> Arc<Double> {
    Arc::new(Double {
        turn: Mutex::new(7),
        unsent: Mutex::new(unsent),
        forgotten: Mutex::default(),
        shown: Mutex::default(),
        finder_answers,
    })
}

/// Pump until no answer is out; the last thing a pump found.
fn settle(source: &mut KeptFolders<Double>) -> Pumped {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let pumped = source.pump();
        if !pumped.waits {
            return pumped;
        }
        assert!(Instant::now() < until, "the worker never answered");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn opened(engine: &Arc<Double>) -> KeptFolders<Double> {
    let mut source = KeptFolders::new(engine.clone());
    source.opened();
    settle(&mut source);
    source
}

fn line(which: Which, folder: &str) -> KeptFolder {
    KeptFolder {
        which,
        folder: folder.to_string(),
    }
}

#[test]
fn the_folders_that_are_there_are_lines_and_one_that_is_gone_is_not() {
    let (dir, paths) = there(&["one"]);
    let gone = dir.path().join("gone").to_string_lossy().into_owned();
    let engine = double(vec![(gone, true), (paths[0].clone(), true)], true);
    assert_eq!(opened(&engine).folders(), [line(Which::Unsent, &paths[0])]);

    let engine = double(vec![(paths[0].clone(), false)], true);
    let source = opened(&engine);
    assert_eq!(source.folders(), [line(Which::UnsentOfSomebody, &paths[0])]);
    assert!(!source.card().visible(), "a Mac holds no changes for an answer");
}

#[test]
fn show_asks_finder_for_the_folder_and_says_once_when_it_did_not_open() {
    let (_dir, paths) = there(&["one"]);
    for answers in [true, false] {
        let engine = double(vec![(paths[0].clone(), true)], answers);
        let mut source = opened(&engine);
        source.show(&line(Which::Unsent, &paths[0]));
        assert_eq!(settle(&mut source).toast, (!answers).then_some(NOT_OPENED));
        assert_eq!(source.pump().toast, None, "once");
        assert_eq!(*engine.shown.lock().unwrap(), [PathBuf::from(&paths[0])]);
        assert_eq!(source.folders().len(), 1, "the line stays");
    }
}

#[test]
fn dismiss_takes_the_line_at_once_under_the_turn_of_the_read_and_the_next_comes_up() {
    let (_dir, paths) = there(&["three", "two", "one"]);
    let engine = double(paths.iter().map(|path| (path.clone(), true)).collect(), true);
    let mut source = opened(&engine);
    assert_eq!(source.folders().len(), 2);
    source.dismiss(&line(Which::Unsent, &paths[0]));
    assert_eq!(source.folders(), [line(Which::Unsent, &paths[1])], "at once");
    settle(&mut source);
    assert_eq!(
        source.folders(),
        [line(Which::Unsent, &paths[1]), line(Which::Unsent, &paths[2])]
    );
    assert_eq!(
        *engine.forgotten.lock().unwrap(),
        [(SessionGeneration::for_test(7), paths[0].clone())]
    );
    assert!(Path::new(&paths[0]).is_dir(), "the folder stays");
}

#[test]
fn a_dismiss_after_the_session_moved_still_carries_the_turn_of_the_read() {
    let (_dir, paths) = there(&["one"]);
    let engine = double(vec![(paths[0].clone(), true)], true);
    let mut source = opened(&engine);
    *engine.turn.lock().unwrap() = 8;
    source.dismiss(&line(Which::Unsent, &paths[0]));
    settle(&mut source);
    assert_eq!(engine.forgotten.lock().unwrap()[0].0, SessionGeneration::for_test(7));
}

#[test]
fn what_was_read_for_another_session_is_dropped() {
    let (_dir, paths) = there(&["one"]);
    let engine = double(vec![(paths[0].clone(), true)], true);
    let mut source = opened(&engine);
    *engine.turn.lock().unwrap() = 8;
    let pumped = source.pump();
    assert!(pumped.moved && pumped.changed);
    assert!(source.folders().is_empty());
    assert!(!source.pump().moved, "said once");
}
