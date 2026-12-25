//! The push of the local search index to the server's shard store: one pass at a time, each as far as the request
//! budget allows, the next one from where this one stopped.
//!
//! The server holds the index as encrypted pages, `(bucket, page)` to one blob and a version the server bumps on every
//! write (no conditional write: the last writer wins). Core makes the pages of a bucket from the names whose id or
//! tokens fall in it, so a bucket is the unit of change: a rename dirties a handful of buckets, a first sync all 64.
//! A large account has more pages than one window of requests can write (about a thousand at 340,000 files against a
//! cap of 400 requests in ten minutes), so a push must be able to stop at the cap and go on, a window later or after a
//! restart, without doing again what it did.
//!
//! What it remembers (`Progress`, one `sync_state` row of the engine's `state.db` when the state is
//! [`resumable`](SearchSyncState::resumable)):
//! * per bucket, the number the local index had for it when the bucket was last pushed completely
//!   ([`BucketDigests`]): a bucket whose number is still the same has nothing to push;
//! * per bucket, the pages this device wrote and the version the server answered, so a page the server still holds at
//!   that version is this device's own and is not read back, and the pages put for the content of a bucket whose push
//!   was cut stay put when the push goes on.
//!
//! A pass asks the server for its manifest (one request), then visits the buckets that changed. A bucket whose pages on
//! the server are all this device's is written from the local index alone. A bucket with a page another device wrote
//! (or one this device cannot vouch for, as on a first start) is read first and merged: what other devices indexed is
//! kept, and what cannot be read is replaced. While some owned items are blocked (the listing is partial) every page of
//! a bucket is read and nothing is removed, as before.
//!
//! The names of a few buckets at a time ([`READ_AT_ONCE`]) are read from `state.db` in one pass over them
//! (`names::read_buckets`), made into pages a bucket at a time and dropped. A bucket whose number is not known is visited
//! too: the read makes the number, and says whether there is anything to push. A bucket whose names changed since the
//! pass began, or since they were read, is left for the next pass: its pages would not be what the kept number says, and
//! a sign-out that empties the index meanwhile must not empty the server's.
//!
//! Every request counts against a [`RequestBudget`]; when it is spent the pass stops, says so once per window, and
//! the next pass waits until the window has slid. A failed request does not undo the buckets already done: the bucket
//! it hit stays for the next pass, the others go on.
//!
//! Owns: the budget, the progress, the pass. Must not: build the local index (`desktop_search`) or know the HTTP.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use beebeeb_core::kdf::MasterKey;
use beebeeb_core::search_index::{DEFAULT_NUM_SHARDS, EncryptedShard, SearchIndex};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::digest::BucketDigests;
use super::names::BucketNames;
use super::{IncrementalLocalIndex, SearchIndexSyncSummary, SearchShardStore, StoreFuture, names};
use crate::account_binding::Identity;
use crate::api_client::{DesktopApiError, SearchShardRef};
use crate::state_db::StateDb;

/// Hard cap on search-index requests one device may make in [`REQUEST_WINDOW`]: the safety net, not the plan. A first
/// push is one request per page and one for the manifest: 65 for a 4,000-file account (64 buckets of one page), 144 for
/// the 38,764-file reference account, about 1,030 for the 341,000 file rows of the 2026-12-14 production sweep, which
/// therefore takes three windows (`the_reference_account_needs_one_window_and_the_production_account_four`). The cap
/// stops any loop long before it can hold the account's rate tier at its ceiling; a push that reaches it goes on in
/// the next window, from the page it stopped at.
pub const MAX_REQUESTS_PER_WINDOW: usize = 400;
pub const REQUEST_WINDOW: Duration = Duration::from_secs(600);
const RETRY_BACKOFF_FIRST: Duration = Duration::from_secs(60);
const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(30 * 60);
/// How often a settled device asks whether the pages it put are still on the server: one manifest request.
const FRESHNESS_EVERY: Duration = Duration::from_secs(6 * 3600);
/// A push with this many buckets to write (a first sync, an import: the new names fall in every bucket) waits until the
/// local index has been still for [`QUIET_BEFORE_A_BULK_PUSH`], so it is not made again for every tick of the change.
pub(super) const BULK_DIRTY_BUCKETS: usize = 16;
const QUIET_BEFORE_A_BULK_PUSH: Duration = Duration::from_secs(20);
/// A rename or a new file dirties a handful of buckets, and it waits too: a push reads all the names of the library, so
/// ten saves one after the other are one read. The search on this computer reads its own list and does not wait.
const QUIET_BEFORE_A_SMALL_PUSH: Duration = Duration::from_secs(2 * 60);
/// A change that never stops does not hold the push back longer than this.
const LONGEST_HOLD: Duration = Duration::from_secs(10 * 60);
/// A pass whose buckets fail this many times in a row stops: the server is not answering this device.
const FAILED_BUCKETS_IN_A_ROW: usize = 3;
const PROGRESS_FORMAT: u32 = 1;
/// The names of this many buckets are held at once (some 2 MB each in a library of 340,000 files). One changed name is in
/// a handful of buckets, so one read serves it.
const READ_AT_ONCE: usize = 16;

/// Where "now" comes from: the system clock, or a test's.
pub trait SearchClock: Send + Sync {
    fn now(&self) -> Instant;
}

#[derive(Debug, Default)]
pub struct SystemClock;

impl SearchClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The budget is spent. A pass that meets it stops and the push goes on when the window has slid.
#[derive(Debug)]
pub struct CapReached;

impl std::fmt::Display for CapReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("search-index request cap reached")
    }
}

impl std::error::Error for CapReached {}

/// Whether `error` is the budget being spent (the push is paused, not failed).
pub fn is_cap_reached(error: &anyhow::Error) -> bool {
    error.downcast_ref::<CapReached>().is_some()
}

/// The listing is partial and a page could not be read: nothing is written until the listing is complete.
#[derive(Debug)]
struct Deferred;

impl std::fmt::Display for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("owner index rebuild deferred until listing is complete")
    }
}

impl std::error::Error for Deferred {}

/// A sliding-window request budget shared by every call a device makes to the search-index endpoints.
pub struct RequestBudget {
    cap: usize,
    window: Duration,
    clock: Arc<dyn SearchClock>,
    inner: Mutex<BudgetInner>,
}

#[derive(Default)]
struct BudgetInner {
    stamps: VecDeque<Instant>,
    /// Every request ever counted (a pass reads the difference).
    taken: u64,
    noticed_at: Option<Instant>,
    notices: u32,
}

impl std::fmt::Debug for RequestBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestBudget")
            .field("cap", &self.cap)
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl RequestBudget {
    pub fn new(cap: usize, window: Duration) -> Self {
        Self::with_clock(cap, window, Arc::new(SystemClock))
    }

    pub fn with_clock(cap: usize, window: Duration, clock: Arc<dyn SearchClock>) -> Self {
        Self {
            cap,
            window,
            clock,
            inner: Mutex::new(BudgetInner::default()),
        }
    }

    pub fn cap(&self) -> usize {
        self.cap
    }

    fn lock(&self) -> MutexGuard<'_, BudgetInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn pruned(&self, inner: &mut BudgetInner, now: Instant) {
        while inner
            .stamps
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= self.window)
        {
            inner.stamps.pop_front();
        }
    }

    /// Says the cap was met, at most once in a window (a push that waits and meets it again does not repeat it).
    fn notice(&self, inner: &mut BudgetInner, now: Instant) {
        if inner
            .noticed_at
            .is_none_or(|at| now.saturating_duration_since(at) >= self.window)
        {
            tracing::warn!(
                cap = self.cap,
                window_secs = self.window.as_secs(),
                "search-index request cap reached; the push goes on when the window slides"
            );
            inner.noticed_at = Some(now);
            inner.notices += 1;
        }
    }

    /// Count one request, or refuse it when the window is full.
    pub(super) fn take(&self) -> Result<(), CapReached> {
        let now = self.clock.now();
        let mut inner = self.lock();
        self.pruned(&mut inner, now);
        if inner.stamps.len() >= self.cap {
            self.notice(&mut inner, now);
            return Err(CapReached);
        }
        inner.stamps.push_back(now);
        inner.taken += 1;
        Ok(())
    }

    /// How many requests have been counted, ever.
    fn taken(&self) -> u64 {
        self.lock().taken
    }

    /// How many requests the window has room for now.
    fn room(&self) -> usize {
        let now = self.clock.now();
        let mut inner = self.lock();
        self.pruned(&mut inner, now);
        self.cap.saturating_sub(inner.stamps.len())
    }

    /// When `slots` requests will fit (now, when they do already).
    fn free_at(&self, slots: usize) -> Instant {
        let now = self.clock.now();
        let mut inner = self.lock();
        self.pruned(&mut inner, now);
        let slots = slots.clamp(1, self.cap.max(1));
        let must_expire = inner.stamps.len().saturating_add(slots).saturating_sub(self.cap);
        match must_expire {
            0 => now,
            n if n > inner.stamps.len() => now + self.window,
            n => inner.stamps[n - 1] + self.window,
        }
    }

    /// How many times the cap was announced (a test counts the lines per window).
    #[cfg(test)]
    pub(super) fn notices(&self) -> u32 {
        self.lock().notices
    }
}

/// A store that counts every request against a [`RequestBudget`] before it is made.
pub(super) struct BudgetedStore<'a, S> {
    pub(super) inner: &'a S,
    pub(super) budget: &'a RequestBudget,
}

impl<S: SearchShardStore> SearchShardStore for BudgetedStore<'_, S> {
    fn master_key_bytes(&self) -> [u8; 32] {
        self.inner.master_key_bytes()
    }
    fn fetch_manifest<'a>(&'a self) -> StoreFuture<'a, Vec<SearchShardRef>> {
        Box::pin(async move {
            self.budget.take()?;
            self.inner.fetch_manifest().await
        })
    }
    fn get_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            self.budget.take()?;
            self.inner.get_shard(bucket, page).await
        })
    }
    fn put_shard<'a>(&'a self, shard: EncryptedShard) -> StoreFuture<'a, SearchShardRef> {
        Box::pin(async move {
            self.budget.take()?;
            self.inner.put_shard(shard).await
        })
    }
    fn delete_shard<'a>(&'a self, bucket: u32, page: u32) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            self.budget.take()?;
            self.inner.delete_shard(bucket, page).await
        })
    }
}

/// A digest as it is kept: 32 hex characters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hex(u128);

impl Serialize for Hex {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format!("{:032x}", self.0))
    }
}

impl<'de> Deserialize<'de> for Hex {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        u128::from_str_radix(&text, 16)
            .map(Hex)
            .map_err(serde::de::Error::custom)
    }
}

/// What this device knows of one bucket on the server.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct BucketRecord {
    /// The number the bucket had in the local index when it was last pushed completely.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pushed: Option<Hex>,
    /// The pages this device wrote and the version the server answered (older pages of the bucket included).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ours: BTreeMap<u32, i64>,
    /// A push of the bucket that was cut: the content it was making and the pages of it that are put.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    building: Option<Building>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Building {
    digest: Hex,
    done: BTreeSet<u32>,
}

/// The progress of the push, as it is kept between passes (and, when resumable, between starts).
#[derive(Debug, Default, Serialize, Deserialize)]
struct Progress {
    #[serde(default)]
    v: u32,
    #[serde(default)]
    buckets: BTreeMap<u32, BucketRecord>,
    #[serde(skip)]
    keep: bool,
    #[serde(skip)]
    loaded: bool,
    #[serde(skip)]
    unsaved: bool,
}

impl Progress {
    /// Reads what an earlier start kept (once). A value that does not read is no progress.
    fn load_once(&mut self, db: &StateDb) {
        if !self.keep || self.loaded {
            return;
        }
        self.loaded = true;
        match db.search_push_progress() {
            Ok(Some(text)) => match serde_json::from_str::<Progress>(&text) {
                Ok(kept) if kept.v == PROGRESS_FORMAT => self.buckets = kept.buckets,
                _ => tracing::warn!("search index: the kept progress of the push did not read; starting it over"),
            },
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %error, "search index: the kept progress of the push could not be read")
            }
        }
    }

    fn save(&mut self, db: &StateDb) {
        if !self.keep || !self.unsaved {
            return;
        }
        self.v = PROGRESS_FORMAT;
        let written = serde_json::to_string(self)
            .map_err(|error| error.to_string())
            .and_then(|text| db.put_search_push_progress(&text).map_err(|error| error.to_string()));
        match written {
            Ok(()) => self.unsaved = false,
            Err(error) => tracing::warn!(error = %error, "search index: the progress of the push could not be kept"),
        }
    }

    fn record(&mut self, bucket: u32) -> &mut BucketRecord {
        self.unsaved = true;
        self.buckets.entry(bucket).or_default()
    }

    fn pushed(&self, bucket: u32) -> Option<u128> {
        self.buckets.get(&bucket).and_then(|r| r.pushed).map(|Hex(d)| d)
    }

    /// Whether `bucket` has anything to do: its number is not known or not the one it was pushed with, or it was never
    /// pushed and holds something (here, or, when `on_server`, on the server: those are looked at once).
    fn needs_a_visit(&self, bucket: u32, current: Option<u128>, on_server: bool) -> bool {
        let Some(current) = current else {
            return true;
        };
        match self.pushed(bucket) {
            Some(pushed) => pushed != current,
            None => current != 0 || on_server,
        }
    }
}

/// One bucket to visit in a pass.
struct Visit {
    bucket: u32,
    /// The number the bucket has here; `None`: not known until its names are read.
    current: Option<u128>,
    /// What the server holds in the bucket is looked at once.
    on_server: bool,
    /// The pages the server holds for the bucket and their versions.
    server: BTreeMap<u32, i64>,
    /// The pages to read first: the ones this device cannot vouch for (all of them while the listing is partial).
    read: Vec<u32>,
}

impl Visit {
    fn new(
        bucket: u32,
        current: Option<u128>,
        on_server: bool,
        server: BTreeMap<u32, i64>,
        record: Option<&BucketRecord>,
        partial: bool,
    ) -> Self {
        let read = server
            .iter()
            .filter(|(page, version)| partial || record.and_then(|r| r.ours.get(*page)) != Some(*version))
            .map(|(page, _)| *page)
            .collect();
        Self {
            bucket,
            current,
            on_server,
            server,
            read,
        }
    }
}

/// What one pass did.
#[derive(Default)]
struct PassReport {
    manifest_read: bool,
    manifest: usize,
    get: usize,
    put: usize,
    delete: usize,
    skipped: usize,
    requests: usize,
    done: usize,
    failed_in_a_row: usize,
    first_error: Option<anyhow::Error>,
    /// Per bucket whose pages were made this pass: (pages to put, of them in place).
    pages: BTreeMap<u32, (usize, usize)>,
}

/// How a failed request ends the pass or only its bucket.
enum Failure {
    Stop(anyhow::Error),
    Bucket(anyhow::Error),
}

fn classify(error: anyhow::Error) -> Failure {
    if is_cap_reached(&error) || error.downcast_ref::<Deferred>().is_some() {
        return Failure::Stop(error);
    }
    if let Some(DesktopApiError::HttpStatus { status, .. }) = error.downcast_ref::<DesktopApiError>()
        && matches!(status.as_u16(), 401 | 403 | 429)
    {
        // Every request will meet the same answer.
        return Failure::Stop(error);
    }
    Failure::Bucket(error)
}

/// A 409 or 412: the page moved under this device's write. Its bucket is read again before it is written.
fn is_a_conflict(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref::<DesktopApiError>(),
        Some(DesktopApiError::HttpStatus { status, .. }) if matches!(status.as_u16(), 409 | 412)
    )
}

/// What the pages of a group say of files that the names of one bucket must know to be merged as if the whole group was
/// in memory: a name this device replaced or knows to be gone, whose record is in another bucket than its words.
#[derive(Default)]
struct Elsewhere {
    /// The pages (bucket, place in what was read of it) with those records.
    pages: BTreeSet<(u32, usize)>,
    /// The files among them this device has under another name.
    renamed: BTreeSet<String>,
}

struct Pass<'a, T: SearchShardStore> {
    db: &'a StateDb,
    files: usize,
    /// Whose names the pass began with.
    owner: Option<Identity>,
    /// The numbers that were not known are filled in as the buckets are read.
    digests: &'a mut BucketDigests,
    store: &'a T,
    budget: &'a RequestBudget,
    master: MasterKey,
    partial: bool,
    shards: u32,
    progress: &'a mut Progress,
    report: &'a mut PassReport,
}

impl<T: SearchShardStore> Pass<'_, T> {
    async fn run(&mut self) -> anyhow::Result<()> {
        let manifest = self.store.fetch_manifest().await?;
        self.report.manifest_read = true;
        self.report.manifest = manifest.len();
        let mut remote: BTreeMap<u32, BTreeMap<u32, i64>> = BTreeMap::new();
        for page in &manifest {
            remote.entry(page.bucket).or_default().insert(page.page, page.version);
        }
        self.forget_lost_pages(&remote);

        // What the server holds in a bucket this device has nothing for is looked at once (it may hold what no key opens),
        // but not before this device has any name: a computer that has not synced yet has nothing to merge with.
        let looks_at_the_server = self.files > 0;
        let mut visits = Vec::new();
        for bucket in 0..self.shards {
            let current = self.digests.get(bucket);
            let server = remote.remove(&bucket).unwrap_or_default();
            let on_server = looks_at_the_server && !server.is_empty();
            if self.progress.needs_a_visit(bucket, current, on_server) {
                let record = self.progress.buckets.get(&bucket);
                visits.push(Visit::new(bucket, current, on_server, server, record, self.partial));
            }
        }
        // Buckets the server has never had from this device come first: a first push finishes in the windows it needs
        // however many names change meanwhile; a bucket pushed once and changed since waits behind them.
        visits.sort_by_key(|v| (self.progress.pushed(v.bucket).is_some(), v.bucket));
        let (merges, plain): (Vec<Visit>, Vec<Visit>) = visits.into_iter().partition(|v| !v.read.is_empty());
        // Pages are read before anything is written: a listing that is partial and a page that cannot be read defer
        // every write of the pass.
        self.merge_phase(merges).await?;
        self.plain_phase(plain).await?;
        if let Some(error) = self.report.first_error.take() {
            return Err(error);
        }
        Ok(())
    }

    /// A page this device wrote that the server no longer holds: the bucket is pushed again, as a first push.
    fn forget_lost_pages(&mut self, remote: &BTreeMap<u32, BTreeMap<u32, i64>>) {
        let lost: Vec<u32> = self
            .progress
            .buckets
            .iter()
            .filter(|(bucket, record)| {
                record.pushed.is_some()
                    && record
                        .ours
                        .keys()
                        .any(|page| !remote.get(*bucket).is_some_and(|pages| pages.contains_key(page)))
            })
            .map(|(bucket, _)| *bucket)
            .collect();
        for bucket in lost {
            *self.progress.record(bucket) = BucketRecord::default();
        }
    }

    /// A failure of one bucket: counted, the first one kept for the pass's answer. Too many in a row stop the pass.
    fn bucket_failed(&mut self, bucket: u32, error: anyhow::Error) -> anyhow::Result<()> {
        match classify(error) {
            Failure::Stop(error) => Err(error),
            Failure::Bucket(error) => {
                if is_a_conflict(&error) {
                    // Whatever is on the server for the bucket is not what this device wrote: read it all again.
                    *self.progress.record(bucket) = BucketRecord::default();
                }
                self.report.failed_in_a_row += 1;
                if self.report.failed_in_a_row >= FAILED_BUCKETS_IN_A_ROW {
                    return Err(error);
                }
                self.report.first_error.get_or_insert(error);
                Ok(())
            }
        }
    }

    fn bucket_done(&mut self) {
        self.report.failed_in_a_row = 0;
        self.report.done += 1;
        self.progress.save(self.db);
    }

    /// The buckets with a page to read, in groups: each read, merged with the local names and written. A group is as
    /// many buckets as the budget has room for (reading costs a request a page and so does writing one, so a group that
    /// does not fit would spend the window on reads and write nothing); at least one, so a push always goes on.
    async fn merge_phase(&mut self, visits: Vec<Visit>) -> anyhow::Result<()> {
        let mut rest: VecDeque<Visit> = visits.into();
        while !rest.is_empty() {
            let room = self.budget.room();
            let mut group: Vec<Visit> = Vec::new();
            let mut cost = 0usize;
            while let Some(visit) = rest.front() {
                let this = visit.read.len() + visit.server.len().max(1) + 1;
                if !group.is_empty() && cost + this > room {
                    break;
                }
                cost += this;
                group.extend(rest.pop_front());
            }
            self.merge_group(group).await?;
        }
        Ok(())
    }

    /// The names of the buckets of `visits` that hold any, in one read of `state.db`, and the numbers that were not known.
    fn read_names(&mut self, visits: &mut [Visit]) -> anyhow::Result<BTreeMap<u32, BucketNames>> {
        let asked: Vec<(u32, Option<u128>)> = visits
            .iter()
            .filter(|visit| visit.current != Some(0))
            .map(|visit| (visit.bucket, visit.current))
            .collect();
        let mut read = BTreeMap::new();
        for (names, (bucket, _)) in names::read_buckets(self.db, &asked)?.into_iter().zip(asked) {
            if let Some(number) = names.number {
                self.digests.made(bucket, number);
                visits
                    .iter_mut()
                    .filter(|visit| visit.bucket == bucket)
                    .for_each(|visit| visit.current = Some(number));
            }
            read.insert(bucket, names);
        }
        Ok(read)
    }

    /// The number to push the bucket of `visit` with, now that its names (`None`: it holds none) are read; `None` when
    /// they changed since the pass began or since they were read, or there turns out to be nothing to push. A number that
    /// was made just now says nothing of the pass's beginning: the index must still be whole and of the same account.
    fn number_to_push(&self, visit: &Visit, names: Option<&BucketNames>) -> anyhow::Result<Option<u128>> {
        let Some(number) = names.map_or(visit.current, |names| names.number) else {
            return Ok(None);
        };
        let push = self.progress.needs_a_visit(visit.bucket, Some(number), visit.on_server)
            && self.db.search_bucket_numbers(self.shards)?.get(visit.bucket as usize) == Some(&Some(number))
            && names::search_index_built(self.db)
            && self.db.owner()? == self.owner;
        Ok(push.then_some(number))
    }

    /// Core's pages of `bucket`, from the index that was filled for it.
    fn pages_of(&self, bucket: u32, index: &SearchIndex) -> anyhow::Result<Vec<EncryptedShard>> {
        Ok(index.encrypt_buckets(&self.master, &BTreeSet::from([bucket]))?)
    }

    async fn merge_group(&mut self, mut group: Vec<Visit>) -> anyhow::Result<()> {
        let mut readable: BTreeMap<u32, Vec<EncryptedShard>> = BTreeMap::new();
        let mut unreadable: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
        let mut failed: BTreeSet<u32> = BTreeSet::new();
        for visit in &group {
            match self.read_bucket(visit).await {
                Ok((good, bad)) => {
                    readable.insert(visit.bucket, good);
                    unreadable.insert(visit.bucket, bad);
                }
                Err(error) => {
                    self.bucket_failed(visit.bucket, error)?;
                    failed.insert(visit.bucket);
                }
            }
        }

        group.retain(|visit| !failed.contains(&visit.bucket));
        let with_content: BTreeSet<u32> = group
            .iter()
            .filter(|visit| visit.current != Some(0))
            .map(|visit| visit.bucket)
            .collect();
        // The names known to be gone: they go out of what other devices indexed.
        let gone = if self.partial || with_content.is_empty() {
            Vec::new()
        } else {
            self.db.key_records_without_a_file()?
        };
        let in_one_read = group.len() <= READ_AT_ONCE;
        let mut elsewhere = BTreeMap::new();
        let mut read = BTreeMap::new();
        for some in group.chunks_mut(READ_AT_ONCE) {
            read = self.read_names(some)?;
            for visit in some.iter() {
                let shards = readable.get(&visit.bucket).map_or(&[][..], Vec::as_slice);
                let names = read.get(&visit.bucket);
                self.elsewhere(visit.bucket, shards, names, &with_content, &gone, &mut elsewhere)?;
                if names.is_some_and(|names| names.number.is_none()) {
                    failed.insert(visit.bucket);
                }
            }
        }
        // A bucket that changed while it was read is left. The rest is not read again when it was read in one go.
        group.retain(|visit| !failed.contains(&visit.bucket));
        for some in group.chunks_mut(READ_AT_ONCE) {
            if !in_one_read {
                read = self.read_names(some)?;
            }
            for visit in some.iter() {
                let names = read.remove(&visit.bucket);
                let Some(number) = self.number_to_push(visit, names.as_ref())? else {
                    continue;
                };
                let pages = match &names {
                    Some(names) if number != 0 => {
                        let elsewhere = elsewhere.remove(&visit.bucket).unwrap_or_default();
                        self.merged_pages(names, visit, &readable, &elsewhere, &gone)?
                    }
                    _ => Vec::new(),
                };
                drop(names);
                let bad = unreadable.remove(&visit.bucket).unwrap_or_default();
                match self.write_merged(visit, number, &pages, &bad).await {
                    Ok(()) => self.bucket_done(),
                    Err(error) => self.bucket_failed(visit.bucket, error)?,
                }
            }
        }
        Ok(())
    }

    /// Adds to `out`, for each bucket of `wanted`, which of the pages (`shards`) of the bucket `home` it is merged with
    /// ([`Elsewhere`]). Core drops a word a file no longer has only from an index that holds the file's old record, and
    /// that record is in the bucket of the file's id, not of the word. `names`: what this device has in `home`.
    fn elsewhere(
        &self,
        home: u32,
        shards: &[EncryptedShard],
        names: Option<&BucketNames>,
        wanted: &BTreeSet<u32>,
        gone: &[String],
        out: &mut BTreeMap<u32, Elsewhere>,
    ) -> anyhow::Result<()> {
        if wanted.iter().all(|bucket| *bucket == home) {
            return Ok(());
        }
        // Each page twice: `remove` says whether it holds a file's record, `upsert` which buckets a new name changes.
        let mut pages = Vec::new();
        for (place, shard) in shards.iter().enumerate() {
            let page = SearchIndex::from_encrypted_shards(&self.master, std::slice::from_ref(shard), self.shards)?;
            if !page.is_empty() {
                pages.push(((home, place), page.clone(), page));
            }
        }
        if pages.is_empty() {
            return Ok(());
        }
        for id in gone {
            for (at, _, page) in &mut pages {
                for bucket in page.remove(id).into_iter().filter(|b| *b != home && wanted.contains(b)) {
                    out.entry(bucket).or_default().pages.insert(*at);
                }
            }
        }
        for (id, name) in names.into_iter().flat_map(BucketNames::files) {
            for (at, holds, page) in &mut pages {
                if holds.remove(id).is_empty() {
                    continue;
                }
                for bucket in page
                    .upsert(id, name)
                    .into_iter()
                    .filter(|b| *b != home && wanted.contains(b))
                {
                    let bucket = out.entry(bucket).or_default();
                    bucket.pages.insert(*at);
                    bucket.renamed.insert(id.to_string());
                }
            }
        }
        Ok(())
    }

    /// The pages of a bucket: what other devices indexed in it, with every local name on top (a name this device renamed
    /// replaces the other device's entry for it), and the names known to be gone out.
    fn merged_pages(
        &self,
        names: &BucketNames,
        visit: &Visit,
        readable: &BTreeMap<u32, Vec<EncryptedShard>>,
        elsewhere: &Elsewhere,
        gone: &[String],
    ) -> anyhow::Result<Vec<EncryptedShard>> {
        let foreign: Vec<EncryptedShard> = readable
            .get(&visit.bucket)
            .into_iter()
            .flatten()
            .chain(
                elsewhere
                    .pages
                    .iter()
                    .filter_map(|(bucket, place)| readable.get(bucket)?.get(*place)),
            )
            .cloned()
            .collect();
        let mut merged = SearchIndex::from_encrypted_shards(&self.master, &foreign, self.shards)?;
        drop(foreign);
        for id in &elsewhere.renamed {
            if let Some(name) = self.db.search_name(id)? {
                merged.upsert(id, &name);
            }
        }
        names.put_in(&mut merged);
        for id in gone {
            merged.remove(id);
        }
        self.pages_of(visit.bucket, &merged)
    }

    /// Reads the pages of `visit` this device cannot vouch for. A page that does not read is returned apart; while the
    /// listing is partial it defers the push instead (an entry this device cannot see may be in it).
    async fn read_bucket(&mut self, visit: &Visit) -> anyhow::Result<(Vec<EncryptedShard>, BTreeSet<u32>)> {
        let mut good = Vec::new();
        let mut bad = BTreeSet::new();
        for &page in &visit.read {
            let blob = self.store.get_shard(visit.bucket, page).await?;
            self.report.get += 1;
            let Some(blob) = blob else {
                if self.partial {
                    return Err(Deferred.into());
                }
                continue;
            };
            let shard = EncryptedShard {
                bucket: visit.bucket,
                page,
                blob,
            };
            if SearchIndex::from_encrypted_shards(&self.master, std::slice::from_ref(&shard), self.shards).is_ok() {
                good.push(shard);
            } else if self.partial {
                return Err(Deferred.into());
            } else {
                bad.insert(page);
            }
        }
        Ok((good, bad))
    }

    /// Writes a bucket that was read and merged: its pages, then removes the pages beyond them. With nothing of the
    /// local index in the bucket (and so nothing made) it removes only what cannot be read and what this device wrote.
    async fn write_merged(
        &mut self,
        visit: &Visit,
        number: u128,
        pages: &[EncryptedShard],
        bad: &BTreeSet<u32>,
    ) -> anyhow::Result<()> {
        let bucket = visit.bucket;
        // From here until it is done every page of the bucket on the server is read again by the next pass.
        let old_ours = std::mem::take(&mut self.progress.record(bucket).ours);
        *self.progress.record(bucket) = BucketRecord::default();
        self.report.pages.insert(bucket, (pages.len(), 0));
        let mut ours = BTreeMap::new();
        for shard in pages {
            let put = self.store.put_shard(shard.clone()).await?;
            self.report.put += 1;
            self.report.pages.entry(bucket).and_modify(|p| p.1 += 1);
            ours.insert(shard.page, put.version);
        }
        let wanted = pages.len() as u32;
        // With local names in the bucket every page beyond the ones written goes (what was in them is in those). With
        // none, what cannot be read goes and what this device wrote (the version still the server's); what another
        // device wrote stays. While the listing is partial nothing else is ever taken out.
        let stale: Vec<u32> = if number != 0 {
            visit.server.keys().copied().filter(|page| *page >= wanted).collect()
        } else if self.partial {
            Vec::new()
        } else {
            visit
                .server
                .iter()
                .filter(|(page, version)| bad.contains(*page) || old_ours.get(*page) == Some(*version))
                .map(|(page, _)| *page)
                .collect()
        };
        for page in stale {
            self.store.delete_shard(bucket, page).await?;
            self.report.delete += 1;
        }
        let record = self.progress.record(bucket);
        record.pushed = Some(Hex(number));
        record.ours = ours;
        Ok(())
    }

    /// The buckets every page of which on the server is this device's: made from the local index alone.
    async fn plain_phase(&mut self, mut visits: Vec<Visit>) -> anyhow::Result<()> {
        for some in visits.chunks_mut(READ_AT_ONCE) {
            let mut read = self.read_names(some)?;
            for visit in some.iter() {
                let names = read.remove(&visit.bucket);
                let Some(number) = self.number_to_push(visit, names.as_ref())? else {
                    continue;
                };
                let pages = match names {
                    Some(names) if number != 0 => {
                        let mut index = SearchIndex::new(self.shards);
                        names.put_in(&mut index);
                        self.pages_of(visit.bucket, &index)?
                    }
                    _ => Vec::new(),
                };
                match self.write_plain(visit, number, &pages).await {
                    Ok(()) => self.bucket_done(),
                    Err(error) => self.bucket_failed(visit.bucket, error)?,
                }
            }
        }
        Ok(())
    }

    /// Puts the pages of a bucket that were not put for this very content, removes the ones beyond them, and keeps the
    /// place after every page: a push cut at any request goes on from the next page.
    async fn write_plain(&mut self, visit: &Visit, number: u128, pages: &[EncryptedShard]) -> anyhow::Result<()> {
        let bucket = visit.bucket;
        let wanted = pages.len() as u32;
        self.report.pages.insert(bucket, (pages.len(), 0));
        let record = self.progress.record(bucket);
        // From the first page put the bucket on the server is neither what it was nor what it will be. It is "pushed"
        // again when all of it is, so a change taken back meanwhile does not make a half-written bucket look done.
        record.pushed = None;
        if record.building.as_ref().is_none_or(|b| b.digest != Hex(number)) {
            record.building = Some(Building {
                digest: Hex(number),
                done: BTreeSet::new(),
            });
        }
        for shard in pages {
            let page = shard.page;
            let in_place = {
                let record = self.progress.record(bucket);
                record.building.as_ref().is_some_and(|b| b.done.contains(&page))
                    && record
                        .ours
                        .get(&page)
                        .is_some_and(|v| visit.server.get(&page) == Some(v))
            };
            if in_place {
                self.report.skipped += 1;
            } else {
                let put = self.store.put_shard(shard.clone()).await?;
                self.report.put += 1;
                let record = self.progress.record(bucket);
                record.ours.insert(page, put.version);
                if let Some(building) = record.building.as_mut() {
                    building.done.insert(page);
                }
            }
            self.report.pages.entry(bucket).and_modify(|p| p.1 += 1);
        }
        for page in visit.server.keys().copied().filter(|page| *page >= wanted) {
            self.store.delete_shard(bucket, page).await?;
            self.report.delete += 1;
            self.progress.record(bucket).ours.remove(&page);
        }
        let record = self.progress.record(bucket);
        record.ours.retain(|page, _| *page < wanted);
        record.pushed = Some(Hex(number));
        record.building = None;
        Ok(())
    }
}

/// What one device keeps between ticks to decide whether the shard sync has anything to do.
///
/// A pass runs when a bucket of the local index is not as it was when it was last pushed (or when the server was not
/// asked for six hours: one request). A failed pass is retried after a growing pause, a pass that met the cap when the
/// window has slid, and neither ever on the next tick. Every request counts against a per-device budget.
pub struct SearchSyncState {
    progress: Progress,
    failures: u32,
    retry_after: Option<Instant>,
    /// When the server was last asked for its manifest.
    fresh_at: Option<Instant>,
    budget: Arc<RequestBudget>,
    clock: Arc<dyn SearchClock>,
    // The rule that a change settles before it is pushed.
    /// How long the index has to be still before a small change is pushed.
    quiet_small: Duration,
    seen_generation: Option<u64>,
    last_change_at: Option<Instant>,
    first_change_at: Option<Instant>,
}

impl Default for SearchSyncState {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchSyncState {
    /// A state that keeps its place in memory only: a new one pushes as a first start does. Tests and one-off pushes.
    pub fn new() -> Self {
        Self::with_budget(RequestBudget::new(MAX_REQUESTS_PER_WINDOW, REQUEST_WINDOW))
    }

    #[cfg(test)]
    pub(super) fn budget(&self) -> &RequestBudget {
        &self.budget
    }

    /// The engine's state: it also keeps its place in `state.db`, so a push the cap or a restart cut goes on.
    pub fn resumable() -> Self {
        Self::resumable_with_budget(RequestBudget::new(MAX_REQUESTS_PER_WINDOW, REQUEST_WINDOW))
    }

    /// [`resumable`](Self::resumable) with a budget of its own (a test's smaller cap and clock).
    pub fn resumable_with_budget(budget: RequestBudget) -> Self {
        let mut state = Self::with_budget(budget);
        state.progress.keep = true;
        state
    }

    pub fn with_budget(budget: RequestBudget) -> Self {
        let clock = Arc::clone(&budget.clock);
        Self {
            progress: Progress::default(),
            failures: 0,
            retry_after: None,
            fresh_at: None,
            budget: Arc::new(budget),
            clock,
            quiet_small: QUIET_BEFORE_A_SMALL_PUSH,
            seen_generation: None,
            last_change_at: None,
            first_change_at: None,
        }
    }

    /// A small change is pushed on the next tick, for the tests that are not about the wait.
    #[cfg(test)]
    pub(super) fn small_changes_at_once(mut self) -> Self {
        self.quiet_small = Duration::ZERO;
        self
    }

    /// Notes when the local index changed between two calls: a change seen going on, not the state a start finds.
    fn notice_changes(&mut self, index: &IncrementalLocalIndex, now: Instant) {
        let generation = index.generation();
        if self.seen_generation.is_some_and(|seen| seen != generation) {
            self.last_change_at = Some(now);
            self.first_change_at.get_or_insert(now);
        }
        self.seen_generation = Some(generation);
    }

    /// A change that is still going on: the push waits until the index has been still for `quiet` (but not longer than
    /// [`LONGEST_HOLD`]).
    fn still_changing(&self, now: Instant, quiet: Duration) -> bool {
        self.last_change_at
            .is_some_and(|at| now.saturating_duration_since(at) < quiet)
            && self
                .first_change_at
                .is_some_and(|at| now.saturating_duration_since(at) < LONGEST_HOLD)
    }

    /// Sync the local index to the server if a bucket changed since it was last pushed (or the server has not been
    /// asked for a while) and no pause is running. Makes no request at all otherwise.
    pub async fn sync_if_due(
        &mut self,
        db: &StateDb,
        index: &IncrementalLocalIndex,
        store: &impl SearchShardStore,
    ) -> Option<anyhow::Result<SearchIndexSyncSummary>> {
        let files = index.file_count()?;
        let now = self.clock.now();
        self.notice_changes(index, now);
        if self.retry_after.is_some_and(|at| now < at) {
            return None;
        }
        self.progress.load_once(db);
        let mut digests = index.digests().clone();
        if !digests.all_known() {
            // A pass since the last refresh may have made them.
            digests = match names::known_digests(db) {
                Ok(known) => known,
                Err(error) => return Some(Err(error)),
            };
        }
        let to_write = (0..DEFAULT_NUM_SHARDS)
            .filter(|bucket| self.progress.needs_a_visit(*bucket, digests.get(*bucket), false))
            .count();
        let fresh_due = self
            .fresh_at
            .is_none_or(|at| now.saturating_duration_since(at) >= FRESHNESS_EVERY);
        if to_write == 0 && !fresh_due {
            // A name changed and changed back: nothing is owed, and the next change counts its wait from itself.
            self.last_change_at = None;
            self.first_change_at = None;
            return None;
        }
        // Emptied, or being made again: what is in it is not the library.
        if !names::search_index_built(db) {
            return None;
        }
        let quiet = if to_write >= BULK_DIRTY_BUCKETS {
            QUIET_BEFORE_A_BULK_PUSH
        } else {
            self.quiet_small
        };
        if to_write > 0 && self.still_changing(now, quiet) {
            return None;
        }
        self.last_change_at = None;
        self.first_change_at = None;
        Some(self.run_pass(db, files, digests, store).await)
    }

    /// One pass over what changed. Whatever it did stays done, whatever it ends with.
    async fn run_pass(
        &mut self,
        db: &StateDb,
        files: usize,
        mut digests: BucketDigests,
        store: &impl SearchShardStore,
    ) -> anyhow::Result<SearchIndexSyncSummary> {
        let budget = Arc::clone(&self.budget);
        let budgeted = BudgetedStore {
            inner: store,
            budget: &budget,
        };
        let taken_before = budget.taken();
        let mut report = PassReport::default();
        let begun = db
            .has_blocked_key_record()
            .and_then(|partial| Ok((partial, db.owner()?)));
        let outcome = match begun {
            Ok((partial, owner)) => {
                let mut pass = Pass {
                    db,
                    files,
                    owner,
                    digests: &mut digests,
                    store: &budgeted,
                    budget: &budget,
                    master: MasterKey::from_bytes(store.master_key_bytes()),
                    partial,
                    shards: DEFAULT_NUM_SHARDS,
                    progress: &mut self.progress,
                    report: &mut report,
                };
                pass.run().await
            }
            Err(error) => Err(error.into()),
        };
        self.progress.save(db);
        report.requests = usize::try_from(budget.taken() - taken_before).unwrap_or(usize::MAX);
        let left = self.pages_left(&digests, &report);
        if report.requests > 0 {
            tracing::info!(
                pages_pushed = report.put,
                pages_left = left,
                requests = report.requests,
                "desktop search index pass"
            );
        }
        let now = self.clock.now();
        if report.manifest_read {
            self.fresh_at = Some(now);
        }
        match outcome {
            Ok(()) => {
                self.failures = 0;
                self.retry_after = None;
                Ok(SearchIndexSyncSummary {
                    indexed_file_count: files,
                    remote_manifest_count: report.manifest,
                    put_count: report.put,
                    get_count: report.get,
                    delete_count: report.delete,
                    num_shards: DEFAULT_NUM_SHARDS,
                    pages_left: left,
                    requests: report.requests,
                })
            }
            Err(error) if is_cap_reached(&error) => {
                // Not a failure: the window is full. Go on when half of it is free again.
                self.retry_after = Some(budget.free_at(budget.cap() / 2));
                Err(error)
            }
            Err(error) => {
                let progressed = report.put > 0 || report.delete > 0 || report.done > 0;
                self.failures = if progressed { 1 } else { self.failures.saturating_add(1) };
                let mut pause = RETRY_BACKOFF_FIRST
                    .saturating_mul(1u32 << self.failures.saturating_sub(1).min(10))
                    .min(RETRY_BACKOFF_MAX);
                if let Some(DesktopApiError::HttpStatus {
                    retry_after_secs: Some(secs),
                    ..
                }) = error.downcast_ref::<DesktopApiError>()
                {
                    pause = pause.max(Duration::from_secs(*secs));
                }
                self.retry_after = Some(now + pause);
                Err(error)
            }
        }
    }

    /// The pages still to put: exact for the buckets this pass made pages for, an estimate (the pages a bucket has
    /// had, else the average of this pass's) for the buckets it did not get to.
    fn pages_left(&self, digests: &BucketDigests, report: &PassReport) -> usize {
        let made: usize = report.pages.values().map(|(pages, _)| pages).sum();
        let average = if report.pages.is_empty() {
            1
        } else {
            made.div_ceil(report.pages.len()).max(1)
        };
        (0..DEFAULT_NUM_SHARDS)
            .filter(|bucket| self.progress.needs_a_visit(*bucket, digests.get(*bucket), false))
            .map(|bucket| match report.pages.get(&bucket) {
                Some((pages, in_place)) => pages.saturating_sub(*in_place),
                None if digests.get(bucket) == Some(0) => 0,
                None => self
                    .progress
                    .buckets
                    .get(&bucket)
                    .filter(|record| !record.ours.is_empty())
                    .map_or(average, |record| record.ours.len()),
            })
            .sum()
    }
}

/// Push the local names once, now, whatever the cap (a caller that asks for a push gets it).
pub(super) async fn sync_local_index_to_store(
    db: &StateDb,
    store: &impl SearchShardStore,
) -> anyhow::Result<SearchIndexSyncSummary> {
    let mut state = SearchSyncState::with_budget(RequestBudget::new(usize::MAX, REQUEST_WINDOW));
    names::refresh(db, &|| false)?;
    let digests = names::known_digests(db)?;
    state.run_pass(db, db.search_name_count()?, digests, store).await
}
