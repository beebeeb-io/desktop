//! The pull beside a long queue step: the changes other devices made, applied while this PC still sends.
//!
//! It asks for the change log alone (`GET /sync/ops`) and applies it as the tick's own pull does ([`apply_ops_page`]).
//! It never lists the whole tree and never prunes, reconciles or checks for drift: those plan against a queue that
//! stands still, and stay the tick's.
//!
//! What it leaves alone: a change to an item this PC still has something to send for, or to a folder with such an item
//! in it. That change waits for the queue, as it always did, and the ones after it go on. The cursor on disk stays
//! before the first one left out, and the changes applied past it are remembered here ([`AppliedAhead`]), so the
//! next pull takes up exactly what is missing. After a restart the page is applied again from the cursor, in order,
//! to the same end.

use super::*;

/// The changes of the log applied past the cursor on disk, by their place in the log; and how far the pulls beside a
/// step have read the log, with the changes up to there that are not applied yet. In memory only: after a restart the
/// log is read again from the cursor on disk.
#[derive(Debug, Default)]
pub(super) struct AppliedAhead(
    std::sync::Mutex<HashSet<i64>>,
    std::sync::Mutex<(i64, Vec<crate::api_client::SyncOp>)>,
);

impl AppliedAhead {
    fn with<R>(&self, f: impl FnOnce(&mut HashSet<i64>) -> R) -> R {
        f(&mut self.0.lock().unwrap_or_else(|p| p.into_inner()))
    }
    pub(super) fn holds(&self, seq: i64) -> bool {
        self.with(|seqs| seqs.contains(&seq))
    }
    pub(super) fn add(&self, seq: i64) {
        self.with(|seqs| {
            seqs.insert(seq);
        });
    }
    /// The cursor on disk is at `seq` now.
    pub(super) fn forget_through(&self, seq: i64) {
        self.with(|seqs| seqs.retain(|at| *at > seq));
    }
    /// A whole listing was applied: the log goes on from there.
    pub(super) fn forget_all(&self) {
        self.with(HashSet::clear);
        self.note_read(0, Vec::new());
    }
    /// Where the next pull beside a step asks the log from, and the changes before that place that still wait.
    fn read_from(&self, since: i64) -> (i64, Vec<crate::api_client::SyncOp>) {
        let kept = self.1.lock().unwrap_or_else(|p| p.into_inner());
        (
            kept.0.max(since),
            kept.1.iter().filter(|op| op.seq_id > since).cloned().collect(),
        )
    }
    fn note_read(&self, read_to: i64, waiting: Vec<crate::api_client::SyncOp>) {
        *self.1.lock().unwrap_or_else(|p| p.into_inner()) = (read_to, waiting);
    }
}

/// A page of the change log, asked for beside a step and not applied yet.
pub struct OpsPage {
    since: i64,
    /// How far the log is read with this page.
    read_to: i64,
    /// More changes wait at the server after this page.
    more: bool,
    ops: crate::api_client::SyncOps,
}

impl OpsPage {
    /// Whether the server has more changes after this page.
    pub fn has_more(&self) -> bool {
        self.more
    }
}

impl EngineBridge {
    /// Ask for the changes since the cursor. `None`: there is no list yet (the first one is the tick's), or nothing new.
    pub async fn ask_ops_beside(&self) -> anyhow::Result<Option<OpsPage>> {
        let Some(since) = self.db.get_sync_cursor()? else {
            return Ok(None);
        };
        let (asked_from, mut all) = self.applied_ahead.read_from(since);
        let mut ops = self.api.sync_ops(asked_from).await?;
        let read_to = ops.ops.last().map_or(asked_from, |op| op.seq_id.max(asked_from));
        let more = read_to > asked_from && ops.head_seq.is_some_and(|head| head > read_to);
        // The changes that waited stand before the new ones: the order of the log.
        all.append(&mut ops.ops);
        ops.ops = all;
        Ok((!ops.ops.is_empty()).then_some(OpsPage {
            since,
            read_to,
            more,
            ops,
        }))
    }

    /// Apply `page`; the ids of the items that are not what they were. The caller holds the runner's pull lock. A page
    /// asked for before another pull moved the cursor is dropped.
    pub async fn apply_ops_beside(&self, sync_root: &Path, page: &OpsPage) -> anyhow::Result<Vec<String>> {
        if self.db.get_sync_cursor()? != Some(page.since) {
            return Ok(Vec::new());
        }
        let mut conflicts = Vec::new();
        let applied = apply_ops_page(self, sync_root, &page.ops.ops, page.since, now_secs(), true, &mut conflicts).await?;
        // What this page left out, or did not come to, is kept: the next pull asks the log from where this one ended.
        let cursor = self.db.get_sync_cursor()?.unwrap_or(page.since);
        let waiting = page
            .ops
            .ops
            .iter()
            .filter(|op| op.seq_id > cursor && !self.applied_ahead.holds(op.seq_id))
            .cloned()
            .collect();
        self.applied_ahead.note_read(page.read_to, waiting);
        Ok(applied)
    }

    /// Whether this PC still has something to send for the item `op` changes, or for an item in the folder it changes.
    pub(super) fn waits_for_the_queue(&self, op: &crate::api_client::SyncOp) -> Result<bool, EngineError> {
        let Some(id) = op.payload["id"].as_str().filter(|id| !id.is_empty()) else {
            return Ok(false);
        };
        Ok(self.db.has_queued_change_at(id)?)
    }

    /// Whether `op` puts its item in another folder than the one it is in here.
    pub(super) fn moves_its_item(&self, op: &crate::api_client::SyncOp) -> Result<bool, EngineError> {
        let Some(to) = op.payload.get("new_parent_id").or_else(|| op.payload.get("parent_id")) else {
            return Ok(false);
        };
        let id = op.payload["id"].as_str().unwrap_or_default();
        Ok(self
            .db
            .get_file(id)?
            .is_some_and(|row| row.parent_id.as_deref().unwrap_or("") != to.as_str().unwrap_or("")))
    }

    /// What the item is here, for telling a change made elsewhere from the echo of one made here.
    pub(super) fn item_as_listed(&self, id: &str) -> Result<Option<ListedItem>, EngineError> {
        let Some(row) = self.db.get_file(id)? else {
            return Ok(None);
        };
        let contract = self.db.get_file_contract_state(id)?;
        Ok(Some((
            row.path,
            row.parent_id,
            row.status,
            row.size_bytes,
            contract.map(|c| (c.current_version, c.current_object_version_id)),
            (self.db.photo_taken_at(id)?, self.db.server_created_at(id)?),
        )))
    }
}

/// Path, folder, status, size, version, and the two dates Photos shows an item by.
pub(super) type ListedItem = (
    String,
    Option<String>,
    FileStatus,
    i64,
    Option<(i64, Option<String>)>,
    (Option<i64>, Option<i64>),
);
