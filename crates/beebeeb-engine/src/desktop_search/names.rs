//! The local search index as `state.db` keeps it (`state_db::search`): one row per file the search offers, brought up to
//! date from the rows that changed, and read by query. Nothing here is held in memory between calls: not a name, not an
//! id. (It was, twice over, until drive-mac-093-10: 18 allocations and 1.3 KB a file.)
//!
//! What a row holds is made by core's `try_tokenize` and nothing else, so a query answers what core's `SearchIndex` over
//! the same names answers, and a bucket's pages are core's own over the same names. `format_mark` notices a core that
//! tokenizes or buckets another way: every row is then read again.
//!
//! Owns: what is offered, the refresh, the match and its order. Must not: talk to the server or log a name.

use std::borrow::Cow;
use std::collections::{BinaryHeap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use beebeeb_core::search_index::{DEFAULT_NUM_SHARDS, SearchIndex, tokenize, try_tokenize};
use beebeeb_types::limits::MAX_SEARCH_INPUT_BYTES;
use sha2::{Digest, Sha256};

use super::digest::BucketDigests;
use super::{DesktopSearchIndexState, DesktopSearchResponse, DesktopSearchResult, leaf_name};
use crate::account_binding::Identity;
use crate::backup_protect::BackupsTree;
use crate::preview_store::disk_space;
use crate::state_db::StateDb;
use crate::state_db::search::{SearchName, SearchPage, SearchPaths, SearchRow, SearchSource, SearchWanted, number_of};

/// Rows read and written in one transaction.
const PAGE: usize = 1_000;

/// How long a refresh leaves the database alone between two pages.
const BETWEEN_PAGES: Duration = Duration::from_millis(20);

/// The index is only built with this much free on the disk of `state.db`: the list of a large library takes tens of MB,
/// twice over while the log holds it, and the engine's own writes need what is left.
const ROOM_TO_BUILD: u64 = 200 * 1024 * 1024;

/// How long every row is left alone after a read of them all that failed: it would start again from the first row.
const AFTER_A_FAILED_WALK: Duration = Duration::from_secs(10 * 60);

/// How long a read of whole buckets keeps the connection before another thread may have it.
const ONE_READ: Duration = Duration::from_millis(40);

/// The characters core splits a name at. Only trusted for a name whose tokens were seen to be this split
/// ([`stored_tokens`]).
fn is_separator(c: char) -> bool {
    c.is_whitespace() || matches!(c, '_' | '-' | '.')
}

fn split(normalized: &str) -> impl Iterator<Item = &str> {
    normalized.split(is_separator).filter(|token| !token.is_empty())
}

/// How `tokens` are stored beside `normalized`: not at all when they are its split (most names), else `\n` before,
/// between and after them (a `\n` separates, so no token has one).
fn stored_tokens(normalized: &str, tokens: &[String]) -> Option<String> {
    if split(normalized).eq(tokens.iter().map(String::as_str)) {
        None
    } else {
        Some(format!("\n{}\n", tokens.join("\n")))
    }
}

/// The tokens of a name, as core made them.
fn tokens_of<'a>(normalized: &'a str, tokens: Option<&'a str>) -> Vec<&'a str> {
    match tokens {
        Some(stored) => stored.split('\n').filter(|token| !token.is_empty()).collect(),
        None => split(normalized).collect(),
    }
}

/// The index's row for a `files` row; `None` when the search does not offer it: a folder, a key record that is
/// blocked, a backup device's manifest (LD-0113), no name, or a name core refuses.
fn make(buckets: &SearchIndex, backups: &BackupsTree, source: &SearchSource) -> Option<SearchName> {
    if source.is_folder || source.blocked || backups.is_hidden(&source.path) {
        return None;
    }
    let name = leaf_name(&source.path);
    if name.trim().is_empty() || source.file_id.len() > MAX_SEARCH_INPUT_BYTES {
        return None;
    }
    let parsed = try_tokenize(&name).ok()?;
    let normalized_does =
        name.to_lowercase() == parsed.normalized && try_tokenize(&parsed.normalized).is_ok_and(|again| again == parsed);
    Some(SearchName {
        tokens: stored_tokens(&parsed.normalized, &parsed.tokens),
        name: (!normalized_does).then_some(name),
        buckets: parsed
            .tokens
            .iter()
            .fold(1 << buckets.shard_for_file(&source.file_id), |mask, token| {
                mask | (1 << buckets.shard_for_token(token))
            }),
        shared_with_me: source.shared_with_me,
        normalized: parsed.normalized,
    })
}

/// An index of no files: it says which bucket a key falls in.
pub(super) fn bucketing() -> SearchIndex {
    SearchIndex::new(DEFAULT_NUM_SHARDS)
}

/// What core makes of a few names that meet each of its rules, as one hash.
fn format_mark() -> Vec<u8> {
    let buckets = bucketing();
    let mut hasher = Sha256::new();
    hasher.update(b"search names 2");
    for name in [
        "IMG_2024-final.v2.JPG",
        "Café_Münchën myVacationPhoto",
        "ΟΔΟΣ.ﬃ Straße İstanbul",
        "日本語 ファイル①.txt",
    ] {
        let parsed = tokenize(name);
        for part in std::iter::once(&parsed.normalized).chain(&parsed.tokens) {
            hasher.update((part.len() as u32).to_le_bytes());
            hasher.update(part);
            hasher.update(buckets.shard_for_token(part).to_le_bytes());
            hasher.update(buckets.shard_for_file(part).to_le_bytes());
        }
    }
    hasher.finalize().to_vec()
}

/// Bring the rows of the index up to date with `files`: the ones that changed, or every one when the index is new, was
/// made another way or what is hidden may have changed. Answers how many names were added, renamed or removed.
///
/// One refresh of a database at a time in the process: a second one waits here, then finds the work done.
///
/// `stop` is asked while it waits and between pages. Once it says yes the refresh ends in an error ([`Stopped`]), so
/// that no bucket numbers are made from a half index; a later one does what was left.
///
/// Every row is not read on a disk that is nearly full, nor soon after that failed ([`PutOff`], an error too; it is in
/// the log once).
pub(super) fn refresh(db: &StateDb, stop: &dyn Fn() -> bool) -> anyhow::Result<usize> {
    let turn = refresh_turn(db);
    let mut one = wait_for_turn(&turn, stop)?;
    refresh_in_turn(db, &mut one, stop)
}

/// A refresh that was told to stop.
#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the refresh of the search index was stopped")
    }
}

impl std::error::Error for Stopped {}

/// Why every row is not read now, though the index needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PutOff {
    /// Less than [`ROOM_TO_BUILD`] is free, or the disk was full the last time.
    NoRoom,
    /// The last time failed less than [`AFTER_A_FAILED_WALK`] ago.
    JustFailed,
}

impl std::fmt::Display for PutOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoRoom => "the disk is too full to build the search index",
            Self::JustFailed => "the search index could not be built; waiting before the next try",
        })
    }
}

impl std::error::Error for PutOff {}

/// Whether the index may be built with `free` bytes on the disk (`None`: the system does not say).
pub(super) fn room_to_build(free: Option<u64>) -> Result<(), PutOff> {
    if free.is_some_and(|free| free < ROOM_TO_BUILD) {
        Err(PutOff::NoRoom)
    } else {
        Ok(())
    }
}

/// What the turn to refresh a database holds.
#[derive(Default)]
pub(super) struct Turn {
    /// The last read of every row, when it failed.
    pub(super) failed: Option<Failed>,
    /// Why every row is not read, as the log has it.
    said: Option<PutOff>,
}

pub(super) struct Failed {
    pub(super) at: Instant,
    disk_full: bool,
    /// Whose files they were: another account's index does not wait for it.
    owner: Option<Identity>,
}

impl Turn {
    /// Why a read of every row still waits for the last one that failed.
    fn waits(&self, db: &StateDb) -> Option<PutOff> {
        let failed = self.failed.as_ref()?;
        if failed.at.elapsed() >= AFTER_A_FAILED_WALK || db.owner().ok().flatten() != failed.owner {
            return None;
        }
        Some(if failed.disk_full {
            PutOff::NoRoom
        } else {
            PutOff::JustFailed
        })
    }

    /// The reason is in the log once, and again when it is another one.
    fn say(&mut self, why: PutOff) {
        if self.said.replace(why) != Some(why) {
            match why {
                PutOff::NoRoom => tracing::warn!("the disk is too full to build the search index"),
                PutOff::JustFailed => {
                    tracing::warn!("the search index could not be built; waiting before the next try")
                }
            }
        }
    }
}

fn go_on(stop: &dyn Fn() -> bool) -> Result<(), Stopped> {
    if stop() { Err(Stopped) } else { Ok(()) }
}

/// The turn, waited for without blocking in the lock, so that a waiting refresh can be stopped too.
fn wait_for_turn<'a>(turn: &'a Mutex<Turn>, stop: &dyn Fn() -> bool) -> Result<MutexGuard<'a, Turn>, Stopped> {
    loop {
        go_on(stop)?;
        match turn.try_lock() {
            Ok(one) => return Ok(one),
            Err(TryLockError::Poisoned(one)) => return Ok(one.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(BETWEEN_PAGES),
        }
    }
}

/// The lock a refresh of this database holds, by the database's file.
pub(super) fn refresh_turn(db: &StateDb) -> Arc<Mutex<Turn>> {
    static TURNS: LazyLock<Mutex<HashMap<String, Arc<Mutex<Turn>>>>> = LazyLock::new(Mutex::default);
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    turns.entry(db.database_file()).or_default().clone()
}

#[cfg(test)]
thread_local! {
    /// What this thread's disk has free, for a test.
    pub(super) static FREE: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// The free bytes of the disk `state.db` is on.
fn free_beside(db: &StateDb) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = FREE.get() {
        return Some(free);
    }
    let file = db.database_file();
    let (_, free) = disk_space(Path::new(&file).parent()?)?;
    Some(free)
}

/// Between two pages that are each a write transaction: the other connections to the database take the write lock
/// (SQLite's busy wait sleeps and looks again, so a gap of no length is one they can miss).
fn between_pages(db: &StateDb) {
    db.let_waiting_readers_in();
    std::thread::sleep(BETWEEN_PAGES);
}

fn refresh_in_turn(db: &StateDb, turn: &mut Turn, stop: &dyn Fn() -> bool) -> anyhow::Result<usize> {
    let mut walked = false;
    let done = bring_up_to_date(db, turn.waits(db), &mut walked, stop);
    match &done {
        Ok(_) => *turn = Turn::default(),
        Err(error) => {
            if let Some(why) = error.downcast_ref::<PutOff>() {
                turn.say(*why);
            } else if walked && !is_database_busy(error) && !error.is::<Stopped>() {
                turn.failed = Some(Failed {
                    at: Instant::now(),
                    disk_full: is_disk_full(error),
                    owner: db.owner().ok().flatten(),
                });
            }
        }
    }
    done
}

/// Whether every row may be read now. When not, what waits becomes one such read, so that the list does not grow on a
/// disk that is nearly full.
fn may_read_every_row(db: &StateDb, waits: Option<PutOff>) -> Result<(), PutOff> {
    let may = waits.map_or_else(|| room_to_build(free_beside(db)), Err);
    if may.is_err() {
        // On a full disk this can fail as well: the changes then simply stay.
        db.ask_for_every_search_row().ok();
    }
    may
}

/// `waits`: why every row is not read again yet. `walked` is set once a read of them began.
fn bring_up_to_date(
    db: &StateDb,
    waits: Option<PutOff>,
    walked: &mut bool,
    stop: &dyn Fn() -> bool,
) -> anyhow::Result<usize> {
    go_on(stop)?;
    let format = format_mark();
    let rebuild = db.search_format()?.as_deref() != Some(format.as_slice());
    if rebuild {
        may_read_every_row(db, waits)?;
        db.forget_search_buckets()?;
    }
    db.note_shown_search_names()?;
    let buckets = bucketing();
    let toggle = |id: &str, name: &SearchName, asked: u64, numbers: &mut [u128]| {
        let tokens = tokens_of(&name.normalized, name.tokens.as_deref());
        super::digest::toggle_row(&buckets, asked, id, &name.normalized, &tokens, numbers);
    };
    let mut walk = rebuild;
    let mut changed = 0;
    loop {
        let due = db.search_changes(PAGE)?;
        if walk || due.every_row {
            if !walk {
                may_read_every_row(db, waits)?;
            }
            *walked = true;
            let last = db.last_search_change()?;
            // Read after the changes: a root that moves from here on leaves a change of its own.
            let backups = BackupsTree::read(db);
            let mut after = Some(String::new());
            while let Some(from) = after {
                go_on(stop)?;
                let page = SearchPage::Walk {
                    after: &from,
                    limit: PAGE,
                };
                let (names, next) = db.update_search_names(page, |source| make(&buckets, &backups, source), toggle)?;
                if next.is_some() {
                    between_pages(db);
                }
                changed += names;
                after = next;
            }
            db.search_changes_done(last)?;
            if walk {
                // Every file was read: what came in since waits as a change, as it does in a whole index.
                db.put_search_format(&format)?;
            }
            walk = false;
        } else if due.last > 0 {
            go_on(stop)?;
            let backups = BackupsTree::read(db);
            // A library that comes in takes the room a build does. A folder that is renamed or deleted does not: its
            // files have their names already, or need none.
            if due.full && db.count_new_search_names(&due.ids, |path| !backups.is_hidden(path))? >= PAGE / 2 {
                may_read_every_row(db, None)?;
            }
            let page = SearchPage::Changed {
                ids: &due.ids,
                last: due.last,
            };
            changed += db
                .update_search_names(page, |source| make(&buckets, &backups, source), toggle)?
                .0;
            between_pages(db);
        } else {
            break;
        }
    }
    go_on(stop)?;
    Ok(changed)
}

/// What each bucket of the index holds, as one number, where it is known.
pub(super) fn known_digests(db: &StateDb) -> anyhow::Result<BucketDigests> {
    Ok(BucketDigests::of(db.search_bucket_numbers(DEFAULT_NUM_SHARDS)?))
}

/// [`known_digests`], and the ones that are not known made.
#[cfg(test)]
pub(super) fn digests(db: &StateDb) -> anyhow::Result<BucketDigests> {
    let known = known_digests(db)?;
    let missing: Vec<_> = (0..DEFAULT_NUM_SHARDS)
        .filter(|bucket| known.get(*bucket).is_none())
        .map(|bucket| (bucket, None))
        .collect();
    read_buckets(db, &missing)?;
    known_digests(db)
}

/// What the index holds of one bucket, packed: whole libraries pass through here a few buckets at a time.
pub(super) struct BucketNames {
    bucket: u32,
    /// The number of exactly these names; `None`: a name of the bucket changed while they were read.
    pub(super) number: Option<u128>,
    /// Each file's id and, after it, its name, or the words of it that are in the bucket.
    text: String,
    /// Where the id and the name of each file end in `text`.
    ends: Vec<(u32, u32)>,
}

impl BucketNames {
    fn new(bucket: u32, number: Option<u128>) -> Self {
        Self {
            bucket,
            number,
            text: String::new(),
            ends: Vec::new(),
        }
    }

    fn push(&mut self, id: &str, name: &str) {
        self.text.push_str(id);
        let id_end = self.text.len() as u32;
        self.text.push_str(name);
        self.ends.push((id_end, self.text.len() as u32));
    }

    /// Every file, with its name or the words of it that are in the bucket.
    fn each(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut from = 0;
        self.ends.iter().map(move |&(id_end, name_end)| {
            let row = (
                &self.text[from as usize..id_end as usize],
                &self.text[id_end as usize..name_end as usize],
            );
            from = name_end;
            row
        })
    }

    /// Puts what the index holds of the bucket in `into`, so that core makes the bucket's pages from it. `into` gets the
    /// whole name of a file whose own record is in the bucket, and of any other only its words there: core makes no page
    /// of the rest, and a word half the library has would otherwise bring half the library's names.
    pub(super) fn put_in(&self, into: &mut SearchIndex) {
        for (id, name) in self.each() {
            into.upsert(id, name);
        }
    }

    /// Every file whose own record is in the bucket, with its name.
    pub(super) fn files(&self) -> impl Iterator<Item = (&str, &str)> {
        let buckets = bucketing();
        self.each()
            .filter(move |(id, _)| buckets.shard_for_file(id) == self.bucket)
    }
}

/// Reads the names of the buckets asked for (each once, with the number it is to have, `None` when that is not known)
/// in one pass over `search_names`, and makes and keeps the numbers that are missing.
///
/// The connection is given back every [`ONE_READ`]. The names of a bucket are still those of one moment: with every part
/// its number (or the mark that stands for it) is read too, and is the same each time, or the answer's number is `None`.
pub(super) fn read_buckets(db: &StateDb, asked: &[(u32, Option<u128>)]) -> anyhow::Result<Vec<BucketNames>> {
    let buckets = bucketing();
    let mut read: Vec<BucketNames> = asked
        .iter()
        .map(|&(bucket, number)| BucketNames::new(bucket, number))
        .collect();
    if read.is_empty() {
        return Ok(read);
    }
    let bits = |some: &mut dyn Iterator<Item = u32>| some.fold(0u64, |mask, bucket| mask | 1 << bucket);
    let mask = bits(&mut asked.iter().map(|(bucket, _)| *bucket));
    let unknown = bits(
        &mut asked
            .iter()
            .filter(|(_, number)| number.is_none())
            .map(|(bucket, _)| *bucket),
    );
    let mark = if unknown == 0 {
        Vec::new()
    } else {
        db.mark_search_buckets(unknown)?
    };
    let mut made = vec![0u128; DEFAULT_NUM_SHARDS as usize];
    let mut first: Option<Vec<Option<Vec<u8>>>> = None;
    let mut changed = 0u64;
    let mut after = String::new();
    loop {
        let (began, mut rows) = (Instant::now(), 0u32);
        let (held, over) = db.scan_search_names(&after.clone(), mask, |row| {
            let tokens = tokens_of(row.normalized, row.tokens);
            let homes: Vec<u32> = tokens.iter().map(|token| buckets.shard_for_token(token)).collect();
            let whole = row.name.unwrap_or(row.normalized);
            for names in read.iter_mut().filter(|names| row.buckets >> names.bucket & 1 == 1) {
                if buckets.shard_for_file(row.file_id) != names.bucket {
                    let here: Vec<&str> = std::iter::zip(&tokens, &homes)
                        .filter(|(_, home)| **home == names.bucket)
                        .map(|(token, _)| *token)
                        .collect();
                    let words = here.join(" ");
                    if tokenize(&words).tokens == here {
                        names.push(row.file_id, &words);
                        continue;
                    }
                }
                names.push(row.file_id, whole);
            }
            if row.buckets & unknown != 0 {
                super::digest::toggle_row(&buckets, unknown, row.file_id, row.normalized, &tokens, &mut made);
            }
            rows += 1;
            let go_on = !rows.is_multiple_of(256) || began.elapsed() < ONE_READ;
            if !go_on {
                row.file_id.clone_into(&mut after);
            }
            Ok(go_on)
        })?;
        match &first {
            None => first = Some(held),
            Some(first) => {
                for bucket in 0..DEFAULT_NUM_SHARDS as usize {
                    if first[bucket] != held[bucket] {
                        changed |= 1 << bucket;
                    }
                }
            }
        }
        if over {
            break;
        }
        db.let_waiting_readers_in();
    }
    let first = first.unwrap_or_default();
    let held = |bucket: u32| first.get(bucket as usize).and_then(Option::as_deref);
    let ours = |bucket: u32| held(bucket) == Some(mark.as_slice()) && changed >> bucket & 1 == 0;
    let numbers: Vec<(u32, u128)> = read
        .iter()
        .filter(|names| names.number.is_none() && ours(names.bucket))
        .map(|names| (names.bucket, made[names.bucket as usize]))
        .collect();
    let stood = if numbers.is_empty() {
        0
    } else {
        db.put_search_bucket_numbers(&mark, &numbers)?
    };
    for names in &mut read {
        let bucket = names.bucket;
        let known = number_of(held(bucket)).filter(|_| changed >> bucket & 1 == 0);
        names.number = match names.number {
            Some(wanted) => known.filter(|number| *number == wanted),
            None if stood >> bucket & 1 == 1 => Some(made[bucket as usize]),
            None => known,
        };
    }
    Ok(read)
}

/// The rank of a name that starts with the whole query; only one that is the query is better.
const RANK_STARTS: u8 = 1;

/// Rows a quick search looks at before it tells SQLite what cannot be better any more.
const LOOKED_AT: usize = if cfg!(test) { 20 } else { 2_000 };

/// A query as core reads it, ready to be held against many rows.
struct Asked {
    /// The whole query, for a match anywhere in the name.
    needle: String,
    tokens: Vec<AskedToken>,
    /// The query is one word: a name it is not in has no token that starts with it either.
    one_word: bool,
}

struct AskedToken {
    token: String,
    /// The start of a stored token, and a whole one, as [`stored_tokens`] writes them.
    starts: String,
    is: String,
}

/// Where `needle` is in `text`, from `from` on. Names are short: `str::find` spends more on getting ready than this does
/// on looking, and quick search asks it of every name of the library.
fn find(text: &str, needle: &str, from: usize) -> Option<usize> {
    let (text, needle) = (text.as_bytes(), needle.as_bytes());
    let (first, last) = (*needle.first()?, text.len().checked_sub(needle.len())?);
    (from..=last).find(|&at| text[at] == first && text[at..].starts_with(needle))
}

impl Asked {
    fn new(query: &str) -> Option<Self> {
        let parsed = try_tokenize(query).ok()?;
        let needle = parsed.normalized.trim().to_string();
        (!needle.is_empty()).then(|| Self {
            one_word: matches!(parsed.tokens.as_slice(), [token] if *token == needle),
            needle,
            tokens: parsed
                .tokens
                .into_iter()
                .map(|token| AskedToken {
                    starts: format!("\n{token}"),
                    is: format!("\n{token}\n"),
                    token,
                })
                .collect(),
        })
    }

    /// Whether a token of the row starts with `asked`, and whether one is it.
    fn token_match(asked: &AskedToken, row: &SearchRow<'_>) -> (bool, bool) {
        if let Some(stored) = row.tokens {
            let starts = find(stored, &asked.starts, 0).is_some();
            return (starts, starts && find(stored, &asked.is, 0).is_some());
        }
        let (mut starts, mut from) = (false, 0);
        while let Some(at) = find(row.normalized, &asked.token, from) {
            if row.normalized[..at].chars().next_back().is_none_or(is_separator) {
                starts = true;
                let after = &row.normalized[at + asked.token.len()..];
                if after.chars().next().is_none_or(is_separator) {
                    return (true, true);
                }
            }
            from = at + 1;
        }
        (starts, false)
    }

    /// What is in every name that answers, in one of them: the words, and the whole query when no word is in it.
    fn words(&self) -> Vec<&str> {
        let mut words: Vec<&str> = self.tokens.iter().map(|asked| asked.token.as_str()).collect();
        if !words.iter().any(|word| self.needle.contains(word)) {
            words.push(&self.needle);
        }
        words
    }

    /// How well the row answers, best first; `None` when it does not. A file matches when a token of the query starts
    /// one of its tokens, or the whole query is somewhere in its name (core's `SearchIndex::query`).
    fn rank(&self, row: &SearchRow<'_>) -> Option<u8> {
        let inside = find(row.normalized, &self.needle, 0).is_some();
        if inside {
            if row.normalized.trim() == self.needle {
                return Some(0);
            }
            if row.normalized.starts_with(&self.needle) {
                return Some(RANK_STARTS);
            }
        }
        if !inside && self.one_word && row.tokens.is_none() {
            return None;
        }
        let mut starts = false;
        for asked in &self.tokens {
            let (start, is) = Self::token_match(asked, row);
            if is {
                return Some(2);
            }
            starts |= start;
        }
        if starts { Some(3) } else { inside.then_some(4) }
    }
}

/// A row among the best so far, in the order the results are shown.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Candidate {
    rank: u8,
    lower: String,
    lower_path: String,
    file_id: String,
    shared_with_me: bool,
}

/// Puts the row among the `limit` best when it is one.
fn offer(
    best: &mut BinaryHeap<Candidate>,
    limit: usize,
    rank: u8,
    row: &SearchRow<'_>,
    paths: &SearchPaths<'_>,
) -> rusqlite::Result<()> {
    // A name that is stored whole is not in lower case (`make`).
    let lower: Cow<'_, str> = row
        .name
        .map_or(Cow::Borrowed(row.normalized), |name| name.to_lowercase().into());
    let full = best.len() >= limit;
    if full
        && best
            .peek()
            .is_some_and(|worst| (rank, &*lower) > (worst.rank, worst.lower.as_str()))
    {
        return Ok(());
    }
    let Some(path) = paths.path(row.file_id)? else {
        return Ok(());
    };
    best.push(Candidate {
        rank,
        lower: lower.into_owned(),
        lower_path: path.to_lowercase(),
        file_id: row.file_id.to_string(),
        shared_with_me: row.shared_with_me,
    });
    if full {
        best.pop();
    }
    Ok(())
}

/// Quick search: the `limit` best files for `query`, read from the index in `state.db`. Holds those and nothing else.
///
/// `exclude_shared` drops shared-with-me rows BEFORE the limit (task 1885 fix round 2, n1): a Mac's quick search offers
/// only what Finder has, and a filter applied after the limit would let twelve shared matches ranked above the person's
/// own files turn into "No matching files.".
pub fn search_local(
    db: &StateDb,
    query: &str,
    limit: usize,
    exclude_shared: bool,
) -> anyhow::Result<DesktopSearchResponse> {
    // What changed since the engine's last tick. A state this handle cannot write is searched as it stands.
    if let Err(error) = refresh(db, &|| false) {
        tracing::debug!(error = %error, "quick search: the index was not brought up to date");
    }
    let results = best_matches(db, query, limit, exclude_shared, &|| false)?.unwrap_or_default();
    Ok(DesktopSearchResponse {
        query: query.to_string(),
        index_state: DesktopSearchIndexState::Ready,
        indexed_file_count: db.search_name_count()?,
        results,
    })
}

/// Bring the index up to date with `files` (WRITES): what a window does once, before it asks [`search_built`].
pub fn refresh_search_index(db: &StateDb) -> anyhow::Result<()> {
    refresh(db, &|| false).map(drop)
}

/// What became of a window's refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchIndexRefresh {
    Done,
    /// Not for now: the database is busy, the index is not whole and another refresh of it is under way (the walk is left
    /// to that one: the window does not wait for it), or `stop` ended it.
    NotNow,
    /// The disk is too full to read every file into the index.
    NoRoom,
}

/// [`refresh_search_index`] for a window. With a whole index it waits its turn, and then reads what changed. `pressed`: a
/// person asked for it (Try again), so it does not wait for the last build that failed.
pub(crate) fn refresh_search_index_unless_busy(
    db: &StateDb,
    pressed: bool,
    stop: &dyn Fn() -> bool,
) -> anyhow::Result<SearchIndexRefresh> {
    let turn = refresh_turn(db);
    let mut one = match turn.try_lock() {
        Ok(one) => one,
        Err(TryLockError::Poisoned(one)) => one.into_inner(),
        Err(TryLockError::WouldBlock) if !search_index_built(db) => return Ok(SearchIndexRefresh::NotNow),
        Err(TryLockError::WouldBlock) => match wait_for_turn(&turn, stop) {
            Ok(one) => one,
            Err(Stopped) => return Ok(SearchIndexRefresh::NotNow),
        },
    };
    if pressed {
        one.failed = None;
    }
    match refresh_in_turn(db, &mut one, stop) {
        Ok(_) => Ok(SearchIndexRefresh::Done),
        Err(error) if is_database_busy(&error) || error.is::<Stopped>() => Ok(SearchIndexRefresh::NotNow),
        Err(error) if is_disk_full(&error) || error.downcast_ref() == Some(&PutOff::NoRoom) => {
            Ok(SearchIndexRefresh::NoRoom)
        }
        Err(error) => Err(error),
    }
}

/// Whether `error` says only that another connection holds the database.
pub fn is_database_busy(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(sqlite_code(error), Some(DatabaseBusy | DatabaseLocked))
}

/// Whether the write failed for want of room.
fn is_disk_full(error: &anyhow::Error) -> bool {
    sqlite_code(error) == Some(rusqlite::ErrorCode::DiskFull)
}

fn sqlite_code(error: &anyhow::Error) -> Option<rusqlite::ErrorCode> {
    error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code)
}

/// Whether every file was read into the index, as this build makes it. A state with no index tables yet, or one that
/// cannot be read, has none.
pub fn search_index_built(db: &StateDb) -> bool {
    db.search_format()
        .is_ok_and(|format| format.as_deref() == Some(format_mark().as_slice()))
}

/// What [`search_built`] answers. No `Debug`: the results are decrypted names.
pub enum Searched {
    Found(Vec<DesktopSearchResult>),
    /// Not every file has been read into the index: a partial list is not an answer.
    NotBuilt,
    /// `cancelled` said so: nothing is answered.
    Cancelled,
}

/// [`search_local`]'s results from the index as it stands: nothing is written, so a read-only handle does. `cancelled`
/// is asked while the rows are read.
pub fn search_built(
    db: &StateDb,
    query: &str,
    limit: usize,
    exclude_shared: bool,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Searched> {
    if !search_index_built(db) {
        return Ok(Searched::NotBuilt);
    }
    Ok(match best_matches(db, query, limit, exclude_shared, cancelled)? {
        Some(results) => Searched::Found(results),
        None => Searched::Cancelled,
    })
}

/// The `limit` best files for `query`, in the order shown; `None` when `cancelled` said so.
fn best_matches(
    db: &StateDb,
    query: &str,
    limit: usize,
    exclude_shared: bool,
    cancelled: &dyn Fn() -> bool,
) -> anyhow::Result<Option<Vec<DesktopSearchResult>>> {
    let mut best: BinaryHeap<Candidate> = BinaryHeap::new();
    if limit > 0
        && let Some(asked) = Asked::new(query.trim())
    {
        let words = asked.words();
        let (mut after, mut more) = (String::new(), true);
        while more {
            if cancelled() {
                return Ok(None);
            }
            more = false;
            // The worst of the best so far: with enough names that start with the query, most rows cannot beat it and
            // SQLite leaves them out.
            let last = best
                .peek()
                .filter(|worst| best.len() >= limit && worst.rank <= RANK_STARTS)
                .map(|worst| worst.lower.clone());
            let wanted = SearchWanted {
                after: &after.clone(),
                words: &words,
                starts: last.as_deref().map(|last| (asked.needle.as_str(), last)),
            };
            let mut looked_at = 0;
            db.find_search_names(&wanted, |row, paths| {
                if cancelled() {
                    return Ok(false);
                }
                looked_at += 1;
                if !(exclude_shared && row.shared_with_me)
                    && let Some(rank) = asked.rank(row)
                {
                    offer(&mut best, limit, rank, row, paths)?;
                }
                // Ask again when there is a better question to ask.
                more = looked_at >= LOOKED_AT
                    && best.len() >= limit
                    && best.peek().is_some_and(|worst| {
                        worst.rank <= RANK_STARTS && last.as_ref().is_none_or(|last| worst.lower < *last)
                    });
                if more {
                    row.file_id.clone_into(&mut after);
                }
                Ok(!more)
            })?;
        }
    }
    if cancelled() {
        return Ok(None);
    }
    let mut results = Vec::with_capacity(best.len());
    for found in best.into_sorted_vec() {
        let Some(entry) = db.get_file(&found.file_id)? else {
            continue;
        };
        results.push(DesktopSearchResult {
            shared_with_me: found.shared_with_me,
            name: leaf_name(&entry.path),
            rel_path: entry.path,
            status: entry.status.as_str().to_string(),
            size_bytes: entry.size_bytes,
            modified_at: entry.modified_at,
            file_id: entry.file_id,
        });
    }
    Ok(Some(results))
}
