//! M12 (Windows): a backed-up file whose bytes changed while its size and modified time stayed the same (a VeraCrypt
//! container does this by default). Core's plan compares those two only, so it never sees it.
//!
//! NTFS moves a file's change time on every write, and an ordinary tool cannot set it back. The check compares it, from
//! the folders' listings, with the one the record holds, and reads only a file where nothing but the change time moved:
//! - the recorded bytes: the new change time is recorded, so the file is not read again;
//! - other bytes: the record is marked (`BACKUP_FOUND_CHANGED_MS`), and the next pass uploads the file as changed. The
//!   upload writes the real modified time, change time and digest back, so it goes once.
//!
//! What cannot be compared:
//! - a record with no change time (the first check after the update, a rebuilt record): it is recorded and nothing is
//!   read. A change made before that which kept the date stays unnoticed until the file changes again.
//! - a record with a change time and no digest (uploaded before the update): the file is uploaded once more, which
//!   records its digest. More than [`SWEEP`] of them in one check is a program that touched every file (permissions,
//!   the archive bit): their change times are recorded and nothing is uploaded.
//! - a file system that keeps no change time (FAT, exFAT, some network drives): as before.
//!
//! It runs on a thread of its own at background priority, never in a pass, and stops within one read at a pause, a
//! stop or a lock. One run reads at most [`MAX_FILES`] files and [`MAX_BYTES`]; the next one goes on after the last
//! file it read. A file whose bytes are not on this PC is never opened.
//!
//! Logs carry counts and fixed words only.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use super::content_seen::change_time;
use super::scheduler::BackupSource;
use crate::engine_bridge::EngineBridge;
use crate::state_db::{BackupChangeNote, BackupChangeRow, StateDb};
use crate::watcher::{BackupListed, list_for_backup};

/// How often the folders are listed for it.
const EVERY: Duration = super::scheduler::FULL_PASS_EVERY;
/// The most one run reads. The first file always fits, however big.
const MAX_FILES: usize = 5_000;
const MAX_BYTES: u64 = 8 << 30;
/// More files than this with a moved change time and no digest in one run: a program touched them all.
const SWEEP: usize = 100;
/// A file changed less than this ago may still be written: a later run reads it.
const SETTLED: Duration = Duration::from_secs(120);
/// A file of at least [`BIG`] that changed while it was read waits this long, so it is not read all day.
const BUSY_WAIT: Duration = Duration::from_secs(60 * 60);
const BIG: u64 = 1 << 30;
const PAGE: usize = 2_000;
const READ_BUFFER: usize = 1 << 20;
/// A long read looks this often whether the file changed under it.
const LOOK_EVERY: u64 = 256 << 20;

/// (category, key)
type FileKey = (String, String);

/// What stays between runs, in memory: a restart begins from the first file.
#[derive(Default)]
struct Memory {
    /// The last file a run read: the next run goes on after it.
    cursor: Option<FileKey>,
    /// Big files that changed while they were read, and when they are read again.
    busy: HashMap<FileKey, Instant>,
}

/// The scheduler's hold on the check. Dropping it stops a run.
#[derive(Default)]
pub struct ChangeCheck {
    memory: Arc<Mutex<Memory>>,
    /// A run marked a file: a pass is due.
    found: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    running: Option<std::thread::JoinHandle<()>>,
    last: Option<Instant>,
}

impl Drop for ChangeCheck {
    fn drop(&mut self) {
        self.stop();
    }
}

impl ChangeCheck {
    /// Stop a run now (sync paused, nothing backed up any more). What it found so far is kept; the next run goes on
    /// from there.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// One scheduler tick: start a run when one is due and none runs. `true`: a run marked a file since the last tick,
    /// so a pass is due.
    pub fn tick(
        &mut self,
        bridge: &Arc<EngineBridge>,
        sync_root: &Path,
        sources: &[BackupSource],
        now: Instant,
    ) -> bool {
        let found = self.found.swap(false, Ordering::SeqCst);
        let running = self.running.as_ref().is_some_and(|run| !run.is_finished());
        let due = self.last.is_none_or(|at| now.duration_since(at) >= EVERY);
        if running || !due {
            return found;
        }
        let (Some(mut exclude), Ok(Some(owner))) = (
            super::sources::pass_excludes(sync_root),
            bridge.db().backup_owner_key(),
        ) else {
            return found;
        };
        let paths: Vec<&Path> = sources.iter().map(|source| source.path.as_path()).collect();
        exclude.extend(super::sources::kept_aside_folders(bridge.db(), sync_root, &paths));
        self.last = Some(now);
        // Its own flag: a run that was told to stop is never told to go on by the next one.
        self.stop = Arc::default();
        let mut sources: Vec<(String, PathBuf)> = sources
            .iter()
            .filter_map(|source| Some((source.category.key(), std::path::absolute(&source.path).ok()?)))
            .collect();
        sources.sort();
        let run = Run {
            bridge: Arc::downgrade(bridge),
            owner,
            exclude: exclude.iter().map(|path| compared(path)).collect(),
            stop: Arc::clone(&self.stop),
            found: Arc::clone(&self.found),
            memory: Arc::clone(&self.memory),
            counts: Counts::default(),
        };
        self.running = std::thread::Builder::new()
            .name("backup-change-check".into())
            .spawn(move || run.go(&sources))
            .ok();
        found
    }
}

#[derive(Default)]
struct Counts {
    /// First change times recorded, nothing read.
    recorded: usize,
    read: usize,
    changed: usize,
    left: usize,
}

struct Run {
    /// Weak: a run never keeps a stopped engine alive.
    bridge: Weak<EngineBridge>,
    owner: String,
    /// Folders the passes never enter (the sync root), as [`compared`].
    exclude: HashSet<String>,
    stop: Arc<AtomicBool>,
    found: Arc<AtomicBool>,
    memory: Arc<Mutex<Memory>>,
    counts: Counts,
}

/// A run ended early: it was stopped, or the state database gave no answer.
struct Ended;

/// One file to look into.
struct Moved {
    category: usize,
    row: BackupChangeRow,
    path: PathBuf,
}

/// The files to read, at most [`MAX_FILES`] from the cursor on and as many from the start.
struct Picked {
    cursor: Option<FileKey>,
    after: Vec<Moved>,
    before: Vec<Moved>,
    more: usize,
}

/// One folder of the walk: its key's prefix (`""` or `a/b/`) and what its listing says. `None`: not looked into.
struct Folder {
    prefix: String,
    path: PathBuf,
    entries: Option<HashMap<String, BackupListed>>,
}

enum Verdict {
    /// The recorded bytes, at this change time.
    Same(i64),
    Changed,
    /// Not now: locked, gone, not on this PC, or its listing was behind. The next run looks again.
    Later,
    /// It changed while it was read.
    Busy,
}

impl Run {
    fn go(mut self, sources: &[(String, PathBuf)]) {
        background_priority(true);
        let ended = self.check(sources).is_err();
        let Counts {
            recorded,
            read,
            changed,
            left,
        } = self.counts;
        if recorded + read + changed + left > 0 {
            tracing::info!(recorded, read, changed, left, ended, "backup: change time compared");
        }
    }

    fn check(&mut self, sources: &[(String, PathBuf)]) -> Result<(), Ended> {
        let mut picked = Picked {
            cursor: self.memory.lock().map_err(|_| Ended)?.cursor.clone(),
            after: Vec::new(),
            before: Vec::new(),
            more: 0,
        };
        let mut no_digest: Vec<Moved> = Vec::new();
        for (index, (category, root)) in sources.iter().enumerate() {
            self.compare(index, category, root, &mut picked, &mut no_digest)?;
        }
        self.upload_again(sources, no_digest)?;
        self.read_picked(sources, picked)
    }

    fn go_on(&self) -> Result<(), Ended> {
        match self.stop.load(Ordering::SeqCst) {
            true => Err(Ended),
            false => Ok(()),
        }
    }

    /// Also after a stop was asked, so what was read is kept; not once the engine itself stops.
    fn with_db<T>(&self, call: impl FnOnce(&StateDb) -> rusqlite::Result<T>) -> Result<T, Ended> {
        let bridge = self.bridge.upgrade().ok_or(Ended)?;
        if bridge.is_stopping() {
            return Err(Ended);
        }
        // At normal priority: a slow write in the background mode would keep every other user of the database waiting.
        background_priority(false);
        let answer = call(bridge.db());
        background_priority(true);
        answer.map_err(|_| Ended)
    }

    /// Compare every record of one backup with its folder's listing. The records come in key order, so a folder is
    /// listed once and only while its own records are read: what is held is the listings on the way down to it.
    fn compare(
        &mut self,
        index: usize,
        category: &str,
        root: &Path,
        picked: &mut Picked,
        no_digest: &mut Vec<Moved>,
    ) -> Result<(), Ended> {
        let mut folders = vec![Folder {
            prefix: String::new(),
            path: root.to_path_buf(),
            entries: self.list(root, root_is_local(root)),
        }];
        if folders[0].entries.is_none() {
            return Ok(());
        }
        let mut first_seen: Vec<(BackupChangeRow, BackupChangeNote)> = Vec::new();
        let mut after = String::new();
        loop {
            let rows = self.with_db(|db| db.backup_change_rows(&self.owner, category, &after, PAGE))?;
            let Some(last) = rows.last() else { break };
            after = last.key.clone();
            for row in rows {
                self.go_on()?;
                let Some((path, change_time)) = self.look(&mut folders, &row) else {
                    continue;
                };
                if row.change_time == Some(change_time) {
                    continue;
                }
                let moved = Moved {
                    category: index,
                    row,
                    path,
                };
                match (moved.row.change_time, &moved.row.digest) {
                    // Nothing to compare with, or a file that stays out of the backup until it changes.
                    (None, None) => first_seen.push((moved.row, BackupChangeNote::Same(change_time))),
                    (_, None) if moved.row.removed_elsewhere || no_digest.len() > SWEEP => {
                        first_seen.push((moved.row, BackupChangeNote::Same(change_time)));
                    }
                    (_, None) => no_digest.push(moved),
                    (_, Some(_)) if !settled(change_time) => {}
                    (_, Some(_)) => picked.add(category, moved),
                }
                if first_seen.len() >= PAGE {
                    self.counts.recorded += self.note(category, &mut first_seen)?;
                }
            }
        }
        self.counts.recorded += self.note(category, &mut first_seen)?;
        Ok(())
    }

    /// Where `row`'s file is and its change time, when the listing shows it here with the recorded size and modified
    /// time. Every other file is the pass's to judge, or keeps no change time.
    fn look(&self, folders: &mut Vec<Folder>, row: &BackupChangeRow) -> Option<(PathBuf, i64)> {
        while folders.len() > 1 && !row.key.starts_with(&folders[folders.len() - 1].prefix) {
            folders.pop();
        }
        loop {
            let folder = folders.last()?;
            let rest = &row.key[folder.prefix.len()..];
            match rest.split_once('/') {
                Some((name, _)) => {
                    let entry = folder.entries.as_ref().and_then(|entries| entries.get(name));
                    let path = folder.path.join(name);
                    let into = entry.is_some_and(|entry| entry.is_dir && entry.local);
                    let child = Folder {
                        prefix: format!("{}{name}/", folder.prefix),
                        entries: self.list(&path, into),
                        path,
                    };
                    folders.push(child);
                }
                None => {
                    let entry = folder.entries.as_ref()?.get(rest)?;
                    let same = entry.is_file
                        && entry.local
                        && entry.size == row.size
                        && entry.modified.map(unix_ms) == Some(row.modified_ms)
                        && entry.change_time != 0;
                    return same.then(|| (folder.path.join(rest), entry.change_time));
                }
            }
        }
    }

    fn list(&self, path: &Path, into: bool) -> Option<HashMap<String, BackupListed>> {
        if !into || self.exclude.contains(&compared(path)) {
            return None;
        }
        list_for_backup(path).ok().map(|entries| entries.into_iter().collect())
    }

    /// Files uploaded before digests were kept, and changed since: up to [`SWEEP`] of them go up once more; more than
    /// that is one program's doing.
    fn upload_again(&mut self, sources: &[(String, PathBuf)], no_digest: Vec<Moved>) -> Result<(), Ended> {
        let sweep = no_digest.len() > SWEEP;
        let mut notes: Vec<Vec<(BackupChangeRow, BackupChangeNote)>> = vec![Vec::new(); sources.len()];
        for moved in no_digest {
            self.go_on()?;
            // The file's own answer: a listing can be behind.
            let Some(now) = change_time(&moved.path) else { continue };
            if moved.row.change_time == Some(now) || (!sweep && !settled(now)) {
                continue;
            }
            let note = match sweep {
                true => BackupChangeNote::Same(now),
                false => BackupChangeNote::Changed,
            };
            notes[moved.category].push((moved.row, note));
        }
        for ((category, _), mut notes) in sources.iter().zip(notes) {
            let written = self.note(category, &mut notes)?;
            match sweep {
                true => self.counts.recorded += written,
                false => self.mark_found(written),
            }
        }
        Ok(())
    }

    fn mark_found(&mut self, written: usize) {
        self.counts.changed += written;
        if written > 0 {
            self.found.store(true, Ordering::SeqCst);
        }
    }

    /// Write `notes` and empty it.
    fn note(&self, category: &str, notes: &mut Vec<(BackupChangeRow, BackupChangeNote)>) -> Result<usize, Ended> {
        if notes.is_empty() {
            return Ok(0);
        }
        let written = self.with_db(|db| db.note_backup_changes(&self.owner, category, notes));
        notes.clear();
        written
    }

    /// Read the picked files and compare each with its record's digest.
    fn read_picked(&mut self, sources: &[(String, PathBuf)], picked: Picked) -> Result<(), Ended> {
        let mut files = picked.after;
        files.extend(picked.before);
        self.counts.left = picked.more + files.len();
        files.truncate(MAX_FILES);
        let now = Instant::now();
        self.memory.lock().map_err(|_| Ended)?.busy.retain(|_, until| *until > now);
        let mut same: Vec<Vec<(BackupChangeRow, BackupChangeNote)>> = vec![Vec::new(); sources.len()];
        let mut buffer = vec![0u8; READ_BUFFER];
        let mut bytes = 0u64;
        let mut written_at = Instant::now();
        let mut read = Ok(());
        for moved in files {
            let category = &sources[moved.category].0;
            let file_key = (category.clone(), moved.row.key.clone());
            if self.memory.lock().map_err(|_| Ended)?.busy.contains_key(&file_key) {
                continue;
            }
            if bytes > 0 && bytes.saturating_add(moved.row.size) > MAX_BYTES {
                break;
            }
            let verdict = match self.read_one(&moved, &mut buffer) {
                Ok(verdict) => verdict,
                Err(Ended) => {
                    read = Err(Ended);
                    break;
                }
            };
            self.counts.left -= 1;
            if !matches!(verdict, Verdict::Later) {
                self.counts.read += 1;
                bytes = bytes.saturating_add(moved.row.size);
            }
            {
                let mut memory = self.memory.lock().map_err(|_| Ended)?;
                if matches!(verdict, Verdict::Busy) && moved.row.size >= BIG {
                    memory.busy.insert(file_key.clone(), Instant::now() + BUSY_WAIT);
                }
                memory.cursor = Some(file_key);
            }
            match verdict {
                Verdict::Same(change_time) => {
                    same[moved.category].push((moved.row, BackupChangeNote::Same(change_time)));
                }
                // At once: the pass can take it while the run reads on.
                Verdict::Changed => {
                    let written = self.note(category, &mut vec![(moved.row, BackupChangeNote::Changed)])?;
                    self.mark_found(written);
                }
                Verdict::Later | Verdict::Busy => {}
            }
            // Not one write per file; and a stopped run has at most a minute's reading to do again.
            if written_at.elapsed() >= Duration::from_secs(60) {
                self.write_same(sources, &mut same)?;
                written_at = Instant::now();
            }
        }
        self.write_same(sources, &mut same)?;
        read
    }

    fn write_same(
        &self,
        sources: &[(String, PathBuf)],
        same: &mut [Vec<(BackupChangeRow, BackupChangeNote)>],
    ) -> Result<(), Ended> {
        for ((category, _), notes) in sources.iter().zip(same) {
            self.note(category, notes)?;
        }
        Ok(())
    }

    /// Read one file whole and compare it. An error: the run was stopped.
    fn read_one(&self, moved: &Moved, buffer: &mut [u8]) -> Result<Verdict, Ended> {
        use crate::engine_bridge::backup_upload::{open_source_read_only, source_fingerprint};
        self.go_on()?;
        let (path, row) = (moved.path.as_path(), &moved.row);
        let Some(before) = change_time(path) else {
            return Ok(Verdict::Later);
        };
        // The listing was behind the file: nothing moved since the record.
        if row.change_time == Some(before) || !settled(before) {
            return Ok(Verdict::Later);
        }
        // From its attributes, before anything opens it: a file whose bytes are not here is never read.
        let here = source_fingerprint(path)
            .is_ok_and(|now| now.size == row.size && now.modified_ms == row.modified_ms);
        if !here {
            return Ok(Verdict::Later);
        }
        let Ok(mut file) = open_source_read_only(path) else {
            return Ok(Verdict::Later);
        };
        if !file.metadata().is_ok_and(|meta| !beebeeb_backup::attrs_of(&meta).not_local) {
            return Ok(Verdict::Later);
        }
        let (mut hasher, mut total, mut looked) = (Sha256::new(), 0u64, 0u64);
        loop {
            self.go_on()?;
            let n = match file.read(buffer) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return Ok(Verdict::Later),
            };
            hasher.update(&buffer[..n]);
            total += n as u64;
            if total - looked >= LOOK_EVERY {
                looked = total;
                if change_time(path) != Some(before) {
                    return Ok(Verdict::Busy);
                }
            }
        }
        if total != row.size || change_time(path) != Some(before) {
            return Ok(Verdict::Busy);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        Ok(match row.digest.as_deref() == Some(digest.as_slice()) {
            true => Verdict::Same(before),
            false => Verdict::Changed,
        })
    }
}

impl Picked {
    fn add(&mut self, category: &str, moved: Moved) {
        let here = (category, moved.row.key.as_str());
        let after = self
            .cursor
            .as_ref()
            .is_none_or(|(at_category, at_key)| here > (at_category.as_str(), at_key.as_str()));
        let list = if after { &mut self.after } else { &mut self.before };
        match list.len() < MAX_FILES {
            true => list.push(moved),
            false => self.more += 1,
        }
    }
}

/// Whether the backed-up folder itself may be listed (the pass's own scan lists it as well).
fn root_is_local(root: &Path) -> bool {
    std::fs::metadata(root).is_ok_and(|meta| meta.is_dir() && !beebeeb_backup::attrs_of(&meta).not_local)
}

/// A path as the excluded folders are compared: no case, no verbatim prefix.
fn compared(path: &Path) -> String {
    let text = path.to_string_lossy().to_lowercase();
    match text.strip_prefix(r"\\?\unc\") {
        Some(share) => format!(r"\\{share}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

/// The change (100 ns ticks since 1601) is at least [`SETTLED`] ago. One dated ahead of this PC's clock (a network
/// drive's) counts as settled: the read itself notices a change.
fn settled(change_time: i64) -> bool {
    const UNIX_EPOCH_TICKS: i64 = 116_444_736_000_000_000;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() / 100;
    let now = i64::try_from(now).unwrap_or(i64::MAX).saturating_add(UNIX_EPOCH_TICKS);
    let age = now.saturating_sub(change_time);
    age < 0 || age >= (SETTLED.as_secs() * 10_000_000) as i64
}

/// Milliseconds since 1970 as core's fingerprint counts them.
fn unix_ms(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |ms| -ms),
    }
}

/// The run's own thread reads behind everything else on the PC (disk and processor), or (`false`) runs as any other.
fn background_priority(on: bool) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    };
    let mode = if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END };
    // SAFETY: the pseudo handle of this thread, which the run alone uses and which ends with it.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), mode) };
}
