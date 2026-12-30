//! Windows keeps the bytes a program wrote in memory for some seconds, while the file's size, time and name are on the
//! disk earlier; so after a stop of the computer the end of such a file can read as zeros. At a start the files that
//! were written last get their whole content, in three steps:
//! - [`at_start`], before the watcher or an upload looks at the sync folder: a file whose save still waits to be sent
//!   gets its end back from the staged copy of that save, which was flushed and hashed before the queue named it;
//! - [`looked_at_sent_while_open`], still in [`at_start`] and before the watcher: a file whose own upload landed while
//!   a program had it open could not be marked in sync then (and is an ordinary file when that program saves by
//!   replacing it), and is in no other group. When it still has the size and time it was staged with and zeros at its
//!   end, while the account has exactly that version, it goes the way of [`look_again`]: emptied when it is not the
//!   agreed content, so the next read fetches it whole;
//!   One that cannot be judged then is held by the scan until it can ([`judge_before_sending`]);
//! - [`look_again`], beside the engine: a file that came here last and is in sync goes through the zero tail repair
//!   (`repair_zero_tail`), which empties it when it is not the agreed content, so the next read fetches it whole.
//!
//! Only here does the engine write into a file of the sync folder, and only the bytes that very file was saved with:
//! where the two differ in anything but zeros to the file's end, the file stays as it is.
//!
//! Must not: log a name, a path or an id.

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use windows::Win32::Foundation::HANDLE;

use super::repair_zero_tail::{ZeroTail, repair_sent, repair_tail, tail_is_zero};
use super::{placeholders, poison};
use crate::state_db::{
    CameLast, FileStatus, ItemKind, SentWhileOpen, StateDb, ZeroTailCandidate,
};

/// How long before the newest one something counts as come last: far longer than Windows keeps written bytes in memory.
const LAST_SECONDS: i64 = 120;

/// A file in use is tried again twice, this long after the try before.
const TRY_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_millis(200);

/// How much one step of a comparison reads.
const STEP: usize = 1024 * 1024;

/// A line of `sent_while_open` older than this (seconds) goes at the start and is not looked at, and holds no file back.
const A_DAY_SECONDS: i64 = 24 * 60 * 60;

const SHARING_VIOLATION: i32 = 32;

/// What is known of a file that was sent while a program had it open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Judged {
    /// Nothing of it is to be sent as it was seen: it was emptied (`emptied`), it is the agreed content, or its bytes
    /// are no longer there. The next look finds what is there then.
    PutRight { emptied: bool },
    /// It is not what a stop cut short: what differs in it is the person's.
    RealChange,
    /// Not known now: the word says why.
    NotYet(&'static str),
}

/// The lines of `sent_while_open` that a start of this process left for later.
#[derive(Default)]
struct LeftForLater {
    lines: HashMap<String, SentWhileOpen>,
    /// When a start could not read the lines (seconds): every line up to then counts as left.
    not_read_at: Option<i64>,
}

static LEFT_FOR_LATER: LazyLock<Mutex<LeftForLater>> = LazyLock::new(Mutex::default);

fn left_for_later() -> MutexGuard<'static, LeftForLater> {
    LEFT_FOR_LATER.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What was done with one file that waits to be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Its end was zeros, and holds the bytes it was saved with again.
    Written,
    /// Nothing to do, or not the engine's to change: the word says why.
    Fine(&'static str),
    /// Not decided now: the word says why.
    Later(&'static str),
}

/// Before anything looks at the sync folder: the files that wait to be sent get their end back, the files that were
/// sent while a program had them open are looked at, and the files that came last are listed for [`look_again`]
/// (read now: what lands from here on is newer). Blocking.
pub fn at_start(db: &StateDb, sync_root: &Path) -> CameLast {
    match db.staged_last(LAST_SECONDS) {
        Ok(waiting) => {
            let (mut looked_at, mut written, mut later) = (0usize, 0usize, 0usize);
            for save in waiting {
                let Some(place) = crate::engine_bridge::entry_place(db, sync_root, &save.file_id, &save.path) else {
                    continue;
                };
                if !crate::engine_bridge::is_items_own(db, &place, &save.file_id) {
                    continue;
                }
                looked_at += 1;
                let staged = Path::new(&save.payload_path);
                let mut end = give_end_back(&save.file_id, &place, staged, &save.hash);
                for _again in 0..2 {
                    if end != End::Later("in_use") {
                        break;
                    }
                    std::thread::sleep(TRY_AGAIN_AFTER);
                    end = give_end_back(&save.file_id, &place, staged, &save.hash);
                }
                match end {
                    End::Written => written += 1,
                    End::Fine(_) => {}
                    End::Later(_) => later += 1,
                }
            }
            if written + later > 0 {
                tracing::info!(
                    looked_at,
                    written,
                    later,
                    "after a stop: files that wait to be sent have their end again"
                );
            }
        }
        Err(error) => tracing::warn!(
            reason = crate::engine_bridge::error_category(&error),
            "after a stop: the last uploads could not be listed"
        ),
    }
    looked_at_sent_while_open(db, sync_root);
    db.came_here_last(LAST_SECONDS).unwrap_or_else(|error| {
        tracing::warn!(
            reason = crate::engine_bridge::error_category(&error),
            "after a stop: the files that came last could not be listed"
        );
        CameLast::default()
    })
}

/// Beside the engine, after the start-up guard's pass: the listed files, through the zero tail repair. Stops between
/// files when the engine stops; a pass that stopped or left a file for later is done again at the next start.
pub fn look_again(sync_root: &Path, came: &CameLast) {
    if came.files.is_empty() {
        return;
    }
    let Some(bridge) = super::bridge() else {
        return;
    };
    let db = bridge.db();
    let (mut looked_at, mut emptied, mut later) = (0usize, 0usize, 0usize);
    let mut stopped = false;
    for row in &came.files {
        if bridge.is_revoked() || bridge.is_stopping() {
            stopped = true;
            break;
        }
        match db.get_file_contract_state(&row.file_id) {
            Ok(Some(now)) if now.local_hash.as_deref() == Some(row.local_hash.as_str()) => {}
            // Fetched, saved or gone since the list was made: what is there now is newer than the stop.
            Ok(_) => continue,
            Err(_) => {
                later += 1;
                continue;
            }
        }
        let Some(place) = crate::engine_bridge::entry_place(db, sync_root, &row.file_id, &row.path) else {
            continue;
        };
        looked_at += 1;
        match repair_tail(db, row, &place, true) {
            ZeroTail::Emptied { .. } => emptied += 1,
            ZeroTail::Fine(_) => {}
            ZeroTail::Later(_) => later += 1,
        }
    }
    if emptied + later > 0 {
        tracing::info!(
            looked_at,
            emptied,
            later,
            "after a stop: the files that came last were looked at"
        );
    }
    if later == 0
        && !stopped
        && let Err(error) = db.set_came_last_looked_at(came.newest)
    {
        tracing::debug!(
            reason = crate::engine_bridge::error_category(&error),
            "after a stop: what was looked at could not be noted"
        );
    }
}

/// After a stop, before the watcher: the files whose own upload landed while a program had them open. Lines older
/// than a day go first. A file with another size or time than its line is the person's newer work: the line goes and
/// the file stays as it is. A file still with the line's size and time and zeros at its end, while the account has
/// exactly the version of the line, goes the way of [`look_again`] and is emptied when it is not the agreed content.
fn looked_at_sent_while_open(db: &StateDb, sync_root: &Path) {
    let now = now_secs();
    if let Err(error) = db.forget_sent_while_open_before(now - A_DAY_SECONDS) {
        tracing::warn!(
            reason = crate::engine_bridge::error_category(&error),
            "after a stop: the files sent while open could not be listed"
        );
        left_for_later().not_read_at = Some(now);
        return;
    }
    let lines = match db.sent_while_open() {
        Ok(lines) => lines,
        Err(error) => {
            tracing::warn!(
                reason = crate::engine_bridge::error_category(&error),
                "after a stop: the files sent while open could not be listed"
            );
            left_for_later().not_read_at = Some(now);
            return;
        }
    };
    let (mut looked_at, mut emptied, mut later) = (0usize, 0usize, 0usize);
    for line in lines {
        looked_at += 1;
        let mut judged = judge_sent_while_open(db, sync_root, &line);
        for _again in 0..2 {
            if judged != Judged::NotYet("in_use") {
                break;
            }
            std::thread::sleep(TRY_AGAIN_AFTER);
            judged = judge_sent_while_open(db, sync_root, &line);
        }
        match judged {
            Judged::PutRight { emptied: true } => emptied += 1,
            Judged::PutRight { emptied: false } | Judged::RealChange => {}
            Judged::NotYet(_) => {
                later += 1;
                left_for_later().lines.insert(line.file_id.clone(), line);
            }
        }
    }
    if emptied + later > 0 {
        tracing::info!(
            looked_at,
            emptied,
            later,
            "after a stop: the files sent while open were looked at"
        );
    }
}

/// Before the scan sends the file `file_id` as changed: whether what is in it is the person's. Only a line that a start
/// of this process left for later is asked about; one made since is of a save of this run and holds nothing back. A
/// database that does not answer is [`Judged::NotYet`]. Blocking.
pub(crate) fn judge_before_sending(db: &StateDb, sync_root: &Path, file_id: &str) -> Judged {
    judge_before_sending_at(db, sync_root, file_id, now_secs())
}

/// [`judge_before_sending`] at the time `now` (seconds).
fn judge_before_sending_at(db: &StateDb, sync_root: &Path, file_id: &str, now: i64) -> Judged {
    let (left, not_read_at) = {
        let left = left_for_later();
        (left.lines.get(file_id).cloned(), left.not_read_at)
    };
    // Nearly every file ends here, without a question to the database.
    if left.is_none() && not_read_at.is_none() {
        return Judged::RealChange;
    }
    let line = match db.sent_while_open_of(file_id) {
        Ok(Some(line)) => line,
        Ok(None) => {
            left_for_later().lines.remove(file_id);
            return Judged::RealChange;
        }
        Err(_) => return Judged::NotYet("row"),
    };
    if left.as_ref() != Some(&line) && not_read_at.is_none_or(|at| line.sent_at > at) {
        return Judged::RealChange;
    }
    let mut judged = judge_sent_while_open(db, sync_root, &line);
    // Held for a day: it goes up as it is, and the version before it stays in the history. Not while the database does
    // not answer.
    if matches!(judged, Judged::NotYet(why) if why != "row") && now - line.sent_at > A_DAY_SECONDS {
        forget_line(db, file_id);
        judged = Judged::RealChange;
    }
    if !matches!(judged, Judged::NotYet(_)) {
        left_for_later().lines.remove(file_id);
    }
    judged
}

/// The one rule for a file of `sent_while_open`, at the start and before the scan sends it: [`look_at_sent_while_open`],
/// and what its answer says of the bytes in the file.
fn judge_sent_while_open(db: &StateDb, sync_root: &Path, line: &SentWhileOpen) -> Judged {
    match look_at_sent_while_open(db, sync_root, line) {
        ZeroTail::Emptied { .. } => Judged::PutRight { emptied: true },
        ZeroTail::Fine("agreed" | "missing" | "not_wholly_on_disk") => Judged::PutRight { emptied: false },
        ZeroTail::Fine(_) => Judged::RealChange,
        ZeroTail::Later(why) => Judged::NotYet(why),
    }
}

/// One line of `sent_while_open`: its file goes the way of [`look_again`] when it still has the line's size and time,
/// zeros at its end, and the account has exactly the version of the line. Every other line goes and the file is left
/// as it is. A line left `Later` stays: the scan asks again before it sends the file, and so does the next start.
fn look_at_sent_while_open(db: &StateDb, sync_root: &Path, line: &SentWhileOpen) -> ZeroTail {
    // This process's own fetch of the file is refused, so no read below is ever one.
    let _scope = crate::no_fetch_scope::enter(&[line.file_id.as_str()]);
    let contract = match db.get_file_contract_state(&line.file_id) {
        Ok(Some(contract)) => contract,
        Ok(None) => {
            forget_line(db, &line.file_id);
            return ZeroTail::Fine("missing");
        }
        Err(_) => return ZeroTail::Later("row"),
    };
    let row = match db.get_file(&line.file_id) {
        Ok(Some(row)) if row.status == FileStatus::Local && row.item_kind == ItemKind::File => row,
        Ok(_) => {
            forget_line(db, &line.file_id);
            return ZeroTail::Fine("missing");
        }
        Err(_) => return ZeroTail::Later("row"),
    };
    // The account has exactly the line's version, and agreed content for it: a file is never emptied by another
    // version's record.
    let (Some(local_hash), true) = (
        contract.local_hash.clone(),
        contract.current_version == line.version && contract.local_base_version == line.version,
    ) else {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("other_version");
    };
    // A newer save staged (an upload of the file waits in the queue): the file may hold that newer work, not the line.
    match db.sync_folder_upload_queued(&line.file_id) {
        Ok(true) => {
            forget_line(db, &line.file_id);
            return ZeroTail::Fine("newer_save");
        }
        Ok(false) => {}
        Err(_) => return ZeroTail::Later("row"),
    }
    let Some(place) = crate::engine_bridge::entry_place(db, sync_root, &line.file_id, &row.path) else {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("missing");
    };
    if !crate::engine_bridge::is_items_own(db, &place, &line.file_id) {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("not_ours");
    }
    if super::refuse_alias(&place).is_err() {
        return ZeroTail::Later("alias");
    }
    // Any difference in size or time: the file is the person's newer work. The line goes and nothing else happens.
    if poison::content_key(&place) != Some((line.modified_ticks, line.size_bytes)) {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("other_time");
    }
    if !placeholders::fully_on_disk(&place) {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("not_wholly_on_disk");
    }
    // The cheap look: only a file whose end reads as zeros is the one a stop cut short.
    let tail_zeros = match std::fs::File::open(&place) {
        Ok(mut file) => match tail_is_zero(&mut file, true) {
            Some(value) => value,
            None => return ZeroTail::Later("read"),
        },
        Err(error) => {
            if error.raw_os_error() == Some(SHARING_VIOLATION) {
                return ZeroTail::Later("in_use");
            }
            if error.kind() == std::io::ErrorKind::NotFound {
                forget_line(db, &line.file_id);
                return ZeroTail::Fine("missing");
            }
            return ZeroTail::Later("read");
        }
    };
    if !tail_zeros {
        forget_line(db, &line.file_id);
        return ZeroTail::Fine("has_its_end");
    }
    let candidate = ZeroTailCandidate {
        file_id: line.file_id.clone(),
        path: row.path.clone(),
        size_bytes: line.size_bytes,
        local_hash,
    };
    // Its size and time are compared again there, under the handle it is emptied through. A file that is not emptied is
    // left as it is.
    let outcome = repair_sent(db, &candidate, &place, (line.modified_ticks, line.size_bytes));
    if !matches!(outcome, ZeroTail::Later(_)) {
        forget_line(db, &line.file_id);
    }
    outcome
}

/// One line goes: the file was looked at, is the person's newer work, or is no longer there.
fn forget_line(db: &StateDb, file_id: &str) {
    if let Err(error) = db.forget_sent_while_open(file_id) {
        tracing::debug!(
            reason = crate::engine_bridge::error_category(&error),
            "after a stop: a line of a file sent while open could not be removed"
        );
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_secs()).unwrap_or(i64::MAX))
}

/// The file at `place` gets its end back from `staged`, the copy of the save it holds, whose bytes had `hash`. Only when
/// it is still that save (its time and size), wholly on disk, and equal to the copy up to where it is zeros to its end.
fn give_end_back(file_id: &str, place: &Path, staged: &Path, hash: &str) -> End {
    // This process's own fetch of the file is refused, so no read below is ever one.
    let _scope = crate::no_fetch_scope::enter(&[file_id]);
    if super::refuse_alias(place).is_err() {
        return End::Fine("alias");
    }
    let key = match poison::content_key(place) {
        None => return End::Fine("missing"),
        Some((_, 0)) => return End::Fine("empty"),
        Some(key) => key,
    };
    // The staged copy has the time and size of the file it was made from.
    if poison::content_key(staged) != Some(key) {
        return End::Fine("other_file");
    }
    if !placeholders::fully_on_disk(place) {
        return End::Fine("not_wholly_on_disk");
    }
    // The cheap look: nearly every file ends here, after one small read.
    match std::fs::File::open(place) {
        Ok(mut file) => match tail_is_zero(&mut file, true) {
            Some(true) => {}
            Some(false) => return End::Fine("has_its_end"),
            None => return End::Later("read"),
        },
        Err(error) => return not_opened(&error, "read"),
    }
    let Ok(mut copy) = std::fs::File::open(staged) else {
        return End::Later("read");
    };
    // A save can end in zeros itself: its last byte that is not zero tells whether anything is missing here.
    match has_the_last_byte(place, &mut copy) {
        Some(false) => {}
        Some(true) => return End::Fine("ends_in_zeros"),
        None => return End::Later("read"),
    }
    // Read-only Backups files too; the attribute is set again after `here` is closed.
    let _read_only = super::read_only::Lifted::new(place);
    let mut here = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0)
        .open(place)
    {
        Ok(file) => file,
        Err(error) => return not_opened(&error, "open"),
    };
    // Again under this handle: nobody else writes from here on.
    if poison::key_of_handle(HANDLE(here.as_raw_handle())) != Some(key)
        || !placeholders::held_fully_on_disk(&here)
        || tail_is_zero(&mut here, true) != Some(true)
    {
        return End::Fine("other_file");
    }
    let compared = here
        .rewind()
        .and_then(|()| copy.rewind())
        .and_then(|()| cut_short_at(&mut here, &mut copy));
    let at = match compared {
        Err(_) => return End::Later("read"),
        Ok((_, copy_hash)) if copy_hash != hash => return End::Fine("copy_damaged"),
        Ok((None, _)) => return End::Fine("other_bytes"),
        Ok((Some(at), _)) => at,
    };
    match write_end(&mut here, &mut copy, at) {
        Ok(()) => End::Written,
        Err(_) => End::Later("write"),
    }
}

/// Whether the file at `place` has the last byte of `copy` that is not zero, where `copy` has it (a copy of zeros alone
/// has none to miss). `None`: it cannot be read.
fn has_the_last_byte(place: &Path, copy: &mut std::fs::File) -> Option<bool> {
    let mut step = zeroize::Zeroizing::new(vec![0u8; STEP]);
    let mut end = copy.metadata().ok()?.len();
    while end > 0 {
        let from = end.saturating_sub(STEP as u64);
        let part = &mut step[..usize::try_from(end - from).ok()?];
        copy.seek(SeekFrom::Start(from)).ok()?;
        copy.read_exact(part).ok()?;
        if let Some(last) = part.iter().rposition(|byte| *byte != 0) {
            let mut here = std::fs::File::open(place).ok()?;
            let mut byte = [0u8; 1];
            here.seek(SeekFrom::Start(from + last as u64)).ok()?;
            here.read_exact(&mut byte).ok()?;
            return Some(byte[0] != 0);
        }
        end = from;
    }
    Some(true)
}

/// Everything from `at` on, out of `copy` into `here`, on the disk when this returns.
fn write_end(here: &mut std::fs::File, copy: &mut std::fs::File, at: u64) -> std::io::Result<()> {
    let time = copy.metadata()?.modified()?;
    // Before the first byte: from here on writes through this handle leave the time alone, so a file whose writing is
    // stopped halfway still has its key and its zeros at the end, and the next start does it again.
    here.set_modified(time)?;
    here.seek(SeekFrom::Start(at))?;
    copy.seek(SeekFrom::Start(at))?;
    std::io::copy(copy, here)?;
    here.set_modified(time)?;
    here.sync_all()
}

/// A file that could not be opened: in use, gone, or `other`.
fn not_opened(error: &std::io::Error, other: &'static str) -> End {
    if error.raw_os_error() == Some(SHARING_VIOLATION) {
        End::Later("in_use")
    } else if error.kind() == std::io::ErrorKind::NotFound {
        End::Fine("missing")
    } else {
        End::Later(other)
    }
}

/// Where `here` was cut short, and the SHA-256 (hex) of the whole of `staged`. `Some(at)`: the two are equal up to `at`
/// and `here` is zeros from `at` to its end. Anything else is `None`: other bytes are somebody's, never written over.
fn cut_short_at(here: &mut impl Read, staged: &mut impl Read) -> std::io::Result<(Option<u64>, String)> {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    // Plaintext: both are wiped when they are dropped.
    let mut good = zeroize::Zeroizing::new(vec![0u8; STEP]);
    let mut found = zeroize::Zeroizing::new(vec![0u8; STEP]);
    let (mut at, mut other, mut done) = (None, false, 0u64);
    loop {
        let n = fill(staged, &mut good)?;
        // After the last step this reads one byte more: a longer file is not that save.
        let m = fill(here, &mut found[..n.max(1)])?;
        hasher.update(&good[..n]);
        if n != m {
            other = true;
        }
        if !other {
            let zeros_from = match at {
                Some(_) => Some(0),
                None => good[..n].iter().zip(&found[..n]).position(|(a, b)| a != b),
            };
            if let Some(from) = zeros_from {
                at = at.or(Some(done + from as u64));
                other = found[from..n].iter().any(|byte| *byte != 0);
            }
        }
        done += n as u64;
        if n == 0 {
            break;
        }
    }
    Ok((at.filter(|_| !other), format!("{:x}", hasher.finalize())))
}

/// Read into the whole of `step`, or up to the end of `from`; how much was read.
fn fill(from: &mut impl Read, step: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < step.len() {
        match from.read(&mut step[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

#[cfg(test)]
#[path = "after_a_stop_tests.rs"]
mod tests;
