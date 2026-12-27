//! 0.9.4: files on this PC that the scan will not send and that no row of the account can hold (`held_edits` is one line
//! per item): listed for the person, with what to do. In memory: every look at such a file lists it again, and a file
//! that is gone leaves the list by itself.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Why a file is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSentHere {
    /// The folder it is in is not one of the account and cannot be made one, or takes no new file: it is at the place
    /// somebody else's file was renamed away from here.
    NoFolder,
    /// A changed copy of an item whose own entry is at its own place.
    LeftBehind,
    /// Its placeholder names an item that is not in the account any more, or is in the Trash.
    NoItem,
    /// A new file in a folder somebody else shared to be looked at only.
    ReadOnlyShare,
    /// A new file in a folder that is the place of two shares: nobody can say for whom it is.
    TwoShares,
    /// An item of the account that got a name for unfinished files while nobody watched.
    UnfinishedName,
}

/// One such file: `seq` is its stable id in this run, `rel` its place in the sync folder, `since` Unix seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileNotSent {
    pub seq: u64,
    pub rel: String,
    pub why: NotSentHere,
    pub since: i64,
}

static LISTED: Mutex<(u64, BTreeMap<PathBuf, FileNotSent>)> = Mutex::new((0, BTreeMap::new()));

fn listed() -> MutexGuard<'static, (u64, BTreeMap<PathBuf, FileNotSent>)> {
    LISTED.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the look at `path` found: `why` it is not sent, or `None`: it is not on the list any more.
pub(super) fn looked_at(path: &Path, rel: &str, why: Option<NotSentHere>, now: i64) {
    let mut listed = listed();
    let (next, files) = &mut *listed;
    match (why, files.get_mut(path)) {
        (None, None) => {}
        (None, Some(_)) => {
            files.remove(path);
        }
        (Some(why), Some(file)) => file.why = why,
        (Some(why), None) => {
            *next += 1;
            files.insert(
                path.to_path_buf(),
                FileNotSent {
                    seq: *next,
                    rel: rel.to_string(),
                    why,
                    since: now,
                },
            );
        }
    }
}

/// How long a file's folder may be unknown, or a file may have a name for unfinished files, before the person hears of it:
/// a folder made a moment ago is not one yet, and a program that saves has not ended.
const FOLDER_SETTLES: i64 = 60;

/// The files that are still there, oldest first, at most `limit`.
pub fn files_not_sent(limit: usize) -> Vec<FileNotSent> {
    let mut listed = listed();
    listed.1.retain(|path, _| std::fs::symlink_metadata(path).is_ok());
    let settled = super::now_secs() - FOLDER_SETTLES;
    let mut files: Vec<FileNotSent> = listed
        .1
        .values()
        .filter(|file| !matches!(file.why, NotSentHere::NoFolder | NotSentHere::UnfinishedName) || file.since <= settled)
        .cloned()
        .collect();
    drop(listed);
    files.sort_by_key(|file| file.seq);
    files.truncate(limit);
    files
}

impl super::EngineBridge {
    /// A run starts: what an earlier one listed (of another account, after a sign-out) is not shown any more, and the
    /// first walk lists again what is still there. The numbers go on, so an old one never means another file.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(crate) fn forget_files_not_sent(&self) {
        listed().1.clear();
    }
}

/// Where the file listed as `seq` is.
pub(super) fn listed_place(seq: u64) -> Option<PathBuf> {
    let listed = listed();
    listed.1.iter().find(|(_, file)| file.seq == seq).map(|(path, _)| path.clone())
}

/// Why the file at `path` is on the list, if it is.
pub(super) fn listed_why(path: &Path) -> Option<NotSentHere> {
    listed().1.get(path).map(|file| file.why)
}
