//! The index as it was held in memory before drive-mac-093-10, built by tests only: what the query over `state.db`
//! and the push are held against.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};

use beebeeb_core::search_index::{DEFAULT_NUM_SHARDS, SearchIndex, tokenize};

use super::{DesktopSearchIndexState, DesktopSearchResponse, DesktopSearchResult, leaf_name};
use crate::state_db::{Namespace, StateDb};

#[derive(Clone, PartialEq, Eq)]
pub struct LocalSearchRecord {
    pub file_id: String,
    pub name: String,
    pub rel_path: String,
    pub status: String,
    pub size_bytes: i64,
    pub modified_at: i64,
    /// A row of the `SharedWithMe` namespace. Shared content is webapp-only by ruling 1701: it is not in Finder, so
    /// quick search must not offer to show it there (task 1885, I3).
    pub shared_with_me: bool,
}

/// Never the name, the path or the id: a record is a decrypted file name, and a `{:?}` must not print one.
impl std::fmt::Debug for LocalSearchRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSearchRecord")
            .field("status", &self.status)
            .field("size_bytes", &self.size_bytes)
            .field("shared_with_me", &self.shared_with_me)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct LocalSearchIndex {
    pub index: SearchIndex,
    pub records: BTreeMap<String, LocalSearchRecord>,
}

/// How many records, never one of them (the index holds every decrypted name on this computer).
impl std::fmt::Debug for LocalSearchIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalSearchIndex")
            .field("records", &self.records.len())
            .finish_non_exhaustive()
    }
}

/// Every searchable row (of the index in memory) of `state.db`, keyed by file id. One read of the key records (the blocked ones), never one
/// lookup per file.
fn collect_records(db: &StateDb) -> anyhow::Result<BTreeMap<String, LocalSearchRecord>> {
    let mut records = BTreeMap::new();
    // One read for every shared row (roots and their children): quick search must not offer them for Finder.
    let shared: HashSet<String> = db
        .list_contract_states_by_namespace(Namespace::SharedWithMe)?
        .into_iter()
        .map(|contract| contract.file_id)
        .collect();
    let blocked: HashSet<String> = db
        .list_owned_key_records()?
        .into_iter()
        .filter(|record| record.blocked_fingerprint.is_some())
        .map(|record| record.file_id)
        .collect();
    // LD-0113 (core's `is_hidden_backup_item`): a device folder's manifest in Backups is never offered.
    let backups = crate::backup_protect::BackupsTree::read(db);
    for entry in db.list_files()? {
        if entry.is_dir() || backups.is_hidden(&entry.path) || blocked.contains(&entry.file_id) {
            continue;
        }
        let name = leaf_name(&entry.path);
        if name.trim().is_empty() {
            continue;
        }
        let shared_with_me = shared.contains(&entry.file_id);
        records.insert(
            entry.file_id.clone(),
            LocalSearchRecord {
                file_id: entry.file_id,
                name,
                rel_path: entry.path,
                status: entry.status.as_str().to_string(),
                size_bytes: entry.size_bytes,
                modified_at: entry.modified_at,
                shared_with_me,
            },
        );
    }
    Ok(records)
}

pub fn build_local_index(db: &StateDb) -> anyhow::Result<LocalSearchIndex> {
    let records = collect_records(db)?;
    let pairs: Vec<(String, String)> = records.iter().map(|(id, r)| (id.clone(), r.name.clone())).collect();
    Ok(LocalSearchIndex {
        index: SearchIndex::build(&pairs, DEFAULT_NUM_SHARDS),
        records,
    })
}

/// `exclude_shared` drops shared-with-me rows BEFORE the result limit (task 1885 fix round 2, n1): a Mac's quick search
/// offers only what Finder has, and a filter applied after `truncate(limit)` would let twelve shared matches ranked above
/// the person's own files turn into "No matching files.".
pub fn query_local_index(
    local: &LocalSearchIndex,
    query: &str,
    limit: usize,
    exclude_shared: bool,
) -> DesktopSearchResponse {
    let trimmed = query.trim();
    let mut results: Vec<_> = if trimmed.is_empty() {
        Vec::new()
    } else {
        local
            .index
            .query(trimmed)
            .into_iter()
            .filter_map(|file_id| local.records.get(&file_id))
            .filter(|record| !(exclude_shared && record.shared_with_me))
            .cloned()
            .collect()
    };

    results.sort_by(|a, b| compare_records_for_query(a, b, trimmed));
    results.truncate(limit);

    DesktopSearchResponse {
        query: query.to_string(),
        index_state: DesktopSearchIndexState::Ready,
        indexed_file_count: local.index.file_count(),
        results: results
            .into_iter()
            .map(|r| DesktopSearchResult {
                file_id: r.file_id,
                name: r.name,
                rel_path: r.rel_path,
                status: r.status,
                size_bytes: r.size_bytes,
                modified_at: r.modified_at,
                shared_with_me: r.shared_with_me,
            })
            .collect(),
    }
}

fn compare_records_for_query(a: &LocalSearchRecord, b: &LocalSearchRecord, query: &str) -> Ordering {
    let ar = rank_name(&a.name, query);
    let br = rank_name(&b.name, query);
    ar.cmp(&br)
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.rel_path.to_lowercase().cmp(&b.rel_path.to_lowercase()))
        .then_with(|| a.file_id.cmp(&b.file_id))
}

fn rank_name(name: &str, query: &str) -> u8 {
    let n = tokenize(name);
    let q = tokenize(query);
    let needle = q.normalized.trim();
    if needle.is_empty() {
        return 9;
    }
    if n.normalized.trim() == needle {
        return 0;
    }
    if n.normalized.starts_with(needle) {
        return 1;
    }
    if q.tokens
        .iter()
        .any(|qt| n.tokens.iter().any(|nt| nt.as_str() == qt.as_str()))
    {
        return 2;
    }
    if q.tokens.iter().any(|qt| n.tokens.iter().any(|nt| nt.starts_with(qt))) {
        return 3;
    }
    if n.normalized.contains(needle) {
        return 4;
    }
    5
}
