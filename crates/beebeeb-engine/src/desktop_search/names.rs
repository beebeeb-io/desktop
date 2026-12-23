//! The local search index as `state.db` keeps it (`state_db::search`): one row per file the search offers, brought up to
//! date from the rows that changed, and read by query. Nothing here is held in memory between calls: not a name, not an
//! id. (It was, twice over, until drive-mac-093-10: 18 allocations and 1.3 KB a file.)
//!
//! What a row holds is made by core's `try_tokenize` and nothing else, so a query answers what core's `SearchIndex` over
//! the same names answers, and a bucket's pages are core's own over the same names. `format_mark` notices a core that
//! tokenizes or buckets another way: every row is then read again.
//!
//! Owns: what is offered, the refresh, the match and its order. Must not: talk to the server or log a name.

use std::collections::{BinaryHeap, HashMap};
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use beebeeb_core::search_index::{DEFAULT_NUM_SHARDS, SearchIndex, tokenize, try_tokenize};
use beebeeb_types::limits::MAX_SEARCH_INPUT_BYTES;
use sha2::{Digest, Sha256};

use super::digest::BucketDigests;
use super::{DesktopSearchIndexState, DesktopSearchResponse, DesktopSearchResult, leaf_name};
use crate::backup_protect::BackupsTree;
use crate::preview_store::disk_space;
use crate::state_db::StateDb;
use crate::state_db::search::{SearchName, SearchPage, SearchPaths, SearchRow, SearchSource, SearchWanted};

/// Rows read and written in one transaction.
const PAGE: usize = 1_000;

/// How long a refresh leaves the database alone between two pages.
const BETWEEN_PAGES: Duration = Duration::from_millis(20);

/// The index is only built with this much free on the disk of `state.db`: the list of a large library takes tens of MB,
/// twice over while the log holds it, and the engine's own writes need what is left.
const ROOM_TO_BUILD: u64 = 200 * 1024 * 1024;

/// How long every row is left alone after a read of them all that failed: it would start again from the first row.
const AFTER_A_FAILED_WALK: Duration = Duration::from_secs(10 * 60);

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

/// The tokens of a row, as core made them.
pub(super) fn tokens_of<'a>(row: &SearchRow<'a>) -> Vec<&'a str> {
    match row.tokens {
        Some(stored) => stored.split('\n').filter(|token| !token.is_empty()).collect(),
        None => split(row.normalized).collect(),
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
    let lower = name.to_lowercase();
    Some(SearchName {
        tokens: stored_tokens(&parsed.normalized, &parsed.tokens),
        lower: (lower != parsed.normalized).then_some(lower),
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
    hasher.update(b"search names 1");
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
/// Every row is not read on a disk that is nearly full, nor soon after that failed ([`PutOff`], an error too).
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
#[derive(Debug)]
pub(super) enum PutOff {
    /// Less than [`ROOM_TO_BUILD`] is free.
    NoRoom,
    /// The last time failed less than [`AFTER_A_FAILED_WALK`] ago.
    JustFailed,
}

impl std::fmt::Display for PutOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NoRoom => "too little free disk space to build the search index",
            Self::JustFailed => "the search index could not be built a moment ago",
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

/// What the turn to refresh a database holds: when a read of every row last failed.
pub(super) type LastFailure = Option<Instant>;

fn not_just_failed(failed: LastFailure) -> Result<(), PutOff> {
    if failed.is_some_and(|at| at.elapsed() < AFTER_A_FAILED_WALK) {
        Err(PutOff::JustFailed)
    } else {
        Ok(())
    }
}

fn go_on(stop: &dyn Fn() -> bool) -> Result<(), Stopped> {
    if stop() { Err(Stopped) } else { Ok(()) }
}

/// The turn, waited for without blocking in the lock, so that a waiting refresh can be stopped too.
fn wait_for_turn<'a>(
    turn: &'a Mutex<LastFailure>,
    stop: &dyn Fn() -> bool,
) -> Result<MutexGuard<'a, LastFailure>, Stopped> {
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
pub(super) fn refresh_turn(db: &StateDb) -> Arc<Mutex<LastFailure>> {
    static TURNS: LazyLock<Mutex<HashMap<String, Arc<Mutex<LastFailure>>>>> = LazyLock::new(Mutex::default);
    let mut turns = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
    turns.entry(db.database_file()).or_default().clone()
}

/// The free bytes of the disk `state.db` is on.
fn free_beside(db: &StateDb) -> Option<u64> {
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

fn refresh_in_turn(db: &StateDb, failed: &mut LastFailure, stop: &dyn Fn() -> bool) -> anyhow::Result<usize> {
    let mut walked = false;
    let done = bring_up_to_date(db, *failed, &mut walked, stop);
    match &done {
        Ok(_) => *failed = None,
        Err(error) if walked && !is_database_busy(error) && !error.is::<Stopped>() => *failed = Some(Instant::now()),
        Err(_) => {}
    }
    done
}

/// `walked` is set once a read of every row began.
fn bring_up_to_date(
    db: &StateDb,
    failed: LastFailure,
    walked: &mut bool,
    stop: &dyn Fn() -> bool,
) -> anyhow::Result<usize> {
    go_on(stop)?;
    let format = format_mark();
    let rebuild = db.search_format()?.as_deref() != Some(format.as_slice());
    if rebuild {
        not_just_failed(failed)?;
        room_to_build(free_beside(db))?;
        db.forget_search_buckets()?;
    }
    let buckets = bucketing();
    let mut walk = rebuild;
    let mut changed = 0;
    loop {
        let due = db.search_changes(PAGE)?;
        if walk || due.every_row {
            not_just_failed(failed)?;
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
                let (names, next) = db.update_search_names(page, |source| make(&buckets, &backups, source))?;
                if next.is_some() {
                    between_pages(db);
                }
                changed += names;
                after = next;
            }
            db.search_changes_done(last)?;
            walk = false;
        } else if due.last > 0 {
            go_on(stop)?;
            let backups = BackupsTree::read(db);
            let page = SearchPage::Changed {
                ids: &due.ids,
                last: due.last,
            };
            changed += db
                .update_search_names(page, |source| make(&buckets, &backups, source))?
                .0;
            between_pages(db);
        } else {
            break;
        }
    }
    if rebuild {
        db.put_search_format(&format)?;
    }
    go_on(stop)?;
    Ok(changed)
}

/// What each bucket of the index holds, as one number.
pub(super) fn digests(db: &StateDb) -> anyhow::Result<BucketDigests> {
    let buckets = bucketing();
    let numbers = db.search_bucket_numbers(DEFAULT_NUM_SHARDS, |row, asked, numbers| {
        super::digest::toggle_row(&buckets, asked, row.file_id, row.normalized, &tokens_of(row), numbers);
    })?;
    Ok(BucketDigests::of(numbers))
}

/// Puts what the index holds of `bucket` in `into`, so that core makes the bucket's pages from it. `into` gets the whole
/// name of a file whose own record is in the bucket, and of any other only its tokens there: core makes no page of the
/// rest, and a word half the library has would otherwise bring half the library's names.
pub(super) fn add_bucket(db: &StateDb, bucket: u32, into: &mut SearchIndex) -> anyhow::Result<()> {
    db.scan_search_names(1 << bucket, |row, paths| {
        if into.shard_for_file(row.file_id) != bucket {
            let here: Vec<&str> = tokens_of(row)
                .into_iter()
                .filter(|token| into.shard_for_token(token) == bucket)
                .collect();
            let words = here.join(" ");
            if tokenize(&words).tokens == here {
                into.upsert(row.file_id, &words);
                return Ok(());
            }
        }
        if let Some(path) = paths.path(row.file_id)? {
            into.upsert(row.file_id, &leaf_name(&path));
        }
        Ok(())
    })?;
    Ok(())
}

/// Every file of the index whose own record is in `bucket`, with its name.
pub(super) fn each_file_of(db: &StateDb, bucket: u32, mut each: impl FnMut(&str, &str)) -> anyhow::Result<()> {
    let buckets = bucketing();
    db.scan_search_names(1 << bucket, |row, paths| {
        if buckets.shard_for_file(row.file_id) == bucket
            && let Some(path) = paths.path(row.file_id)?
        {
            each(row.file_id, &leaf_name(&path));
        }
        Ok(())
    })?;
    Ok(())
}

/// The name of a file of the index, as its row has it now.
pub(super) fn name_of(db: &StateDb, file_id: &str) -> anyhow::Result<Option<String>> {
    Ok(db.get_file(file_id)?.map(|entry| leaf_name(&entry.path)))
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
    let lower = row.lower.unwrap_or(row.normalized);
    let full = best.len() >= limit;
    if full
        && best
            .peek()
            .is_some_and(|worst| (rank, lower) > (worst.rank, worst.lower.as_str()))
    {
        return Ok(());
    }
    let Some(path) = paths.path(row.file_id)? else {
        return Ok(());
    };
    best.push(Candidate {
        rank,
        lower: lower.to_string(),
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

/// [`refresh_search_index`] for a window. `false`: not done for now, because the database is busy, or the index is not
/// whole and another refresh of it is under way (the walk is left to that one: the window does not wait for it). With a
/// whole index it waits its turn, and then reads what changed. `false` too when `stop` ended it (see [`refresh`]).
pub(crate) fn refresh_search_index_unless_busy(db: &StateDb, stop: &dyn Fn() -> bool) -> anyhow::Result<bool> {
    let turn = refresh_turn(db);
    let mut one = match turn.try_lock() {
        Ok(one) => one,
        Err(TryLockError::Poisoned(one)) => one.into_inner(),
        Err(TryLockError::WouldBlock) if !search_index_built(db) => return Ok(false),
        Err(TryLockError::WouldBlock) => match wait_for_turn(&turn, stop) {
            Ok(one) => one,
            Err(Stopped) => return Ok(false),
        },
    };
    match refresh_in_turn(db, &mut one, stop) {
        Ok(_) => Ok(true),
        Err(error) if is_database_busy(&error) || error.is::<Stopped>() => Ok(false),
        Err(error) => Err(error),
    }
}

/// Whether `error` says only that another connection holds the database.
pub fn is_database_busy(error: &anyhow::Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    let code = error
        .downcast_ref::<rusqlite::Error>()
        .and_then(rusqlite::Error::sqlite_error_code);
    matches!(code, Some(DatabaseBusy | DatabaseLocked))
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
