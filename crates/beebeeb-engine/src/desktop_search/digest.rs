//! What each bucket of the local search index holds, as one number per bucket.
//!
//! A bucket's pages are a function of the items the bucket holds: a file record for every file whose id falls in the
//! bucket, and a posting for every (token, file) pair whose token falls in it. The number of a bucket is the XOR of a
//! hash of each of its items, so it follows a change at the cost of the change: a rename takes the items of the old name
//! out and puts the items of the new name in, and only the buckets those items fall in change. Two local indexes with
//! the same number for a bucket make the same pages for it. The push compares these numbers with the ones it stored when
//! it last pushed a bucket, so what has to be pushed is read off the local index and is the same after a restart.
//!
//! The items are made exactly the way core's `SearchIndex::upsert` makes them (`try_tokenize`, `shard_for_file`,
//! `shard_for_token`); a name or an id core refuses (over its input limit) has no items, as it has no entry in the index.
//!
//! The numbers are kept in `state.db` beside the names (`state_db::search`): a refresh takes the old name out of them and
//! puts the new one in, in the transaction that changes the name. A number nobody knows (a name left with its file) is
//! made again from the rows of its bucket, by the read that fills the bucket for the push.
//!
//! Owns: how a number is made. Must not: encrypt, talk to the server or keep anything on disk.

use beebeeb_core::search_index::SearchIndex;
#[cfg(test)]
use beebeeb_core::search_index::try_tokenize;
#[cfg(test)]
use beebeeb_types::limits::MAX_SEARCH_INPUT_BYTES;
use sha2::{Digest, Sha256};

#[cfg(test)]
use super::LocalSearchIndex;

/// One number per bucket of the local index (the XOR of its items' hashes; an empty bucket is 0). `None`: the bucket
/// changed and its number was not made since.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BucketDigests(Vec<Option<u128>>);

/// The hash of one item: every part with its length in front, so no two splits of the same bytes read alike.
fn item(parts: &[&[u8]]) -> u128 {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u32).to_le_bytes());
        hasher.update(part);
    }
    let out = hasher.finalize();
    let mut head = [0u8; 16];
    head.copy_from_slice(&out[..16]);
    u128::from_le_bytes(head)
}

/// Puts the items of one file in `into`, or takes them out again: the numbers are XORs, so it is the same step. Only the
/// buckets of `asked` (bit `b` is bucket `b`) are touched. `index` only says which bucket a key falls in.
pub(super) fn toggle_row(
    index: &SearchIndex,
    asked: u64,
    id: &str,
    normalized: &str,
    tokens: &[&str],
    into: &mut [u128],
) {
    let wanted = |bucket: u32| asked >> bucket & 1 == 1;
    let home = index.shard_for_file(id);
    if wanted(home) {
        let mut record: Vec<&[u8]> = vec![b"file", id.as_bytes(), normalized.as_bytes()];
        record.extend(tokens.iter().map(|token| token.as_bytes()));
        into[home as usize] ^= item(&record);
    }
    for token in tokens {
        let bucket = index.shard_for_token(token);
        if wanted(bucket) {
            into[bucket as usize] ^= item(&[b"posting", token.as_bytes(), id.as_bytes()]);
        }
    }
}

impl BucketDigests {
    /// The numbers `state.db` holds, one per bucket.
    pub(super) fn of(numbers: Vec<Option<u128>>) -> Self {
        Self(numbers)
    }

    /// Whether every number is known.
    pub(super) fn all_known(&self) -> bool {
        self.0.iter().all(Option::is_some)
    }

    /// `bucket` was read, and this is its number.
    pub(super) fn made(&mut self, bucket: u32, number: u128) {
        if let Some(known) = self.0.get_mut(bucket as usize) {
            *known = Some(number);
        }
    }

    /// The numbers of a whole index in memory: a scan of every record. What the kept ones are held against.
    #[cfg(test)]
    pub fn scan(local: &LocalSearchIndex) -> Self {
        let mut digests = Self(vec![Some(0); local.index.num_shards() as usize]);
        for (id, record) in &local.records {
            digests.toggle(&local.index, id, &record.name);
        }
        digests
    }

    /// Puts the file `id` named `name` in, or takes it out again ([`toggle_row`]).
    #[cfg(test)]
    pub fn toggle(&mut self, index: &SearchIndex, id: &str, name: &str) {
        if self.0.is_empty() {
            self.0 = vec![Some(0); index.num_shards() as usize];
        }
        if id.len() > MAX_SEARCH_INPUT_BYTES {
            return;
        }
        let Ok(parsed) = try_tokenize(name) else {
            return;
        };
        let tokens: Vec<&str> = parsed.tokens.iter().map(String::as_str).collect();
        let mut numbers: Vec<u128> = self.0.iter().map(|number| number.unwrap_or(0)).collect();
        toggle_row(index, !0, id, &parsed.normalized, &tokens, &mut numbers);
        self.0 = numbers.into_iter().map(Some).collect();
    }

    /// The number of `bucket` (0 for a bucket that holds nothing, and for one this index does not have); `None`: not
    /// known now.
    pub fn get(&self, bucket: u32) -> Option<u128> {
        self.0.get(bucket as usize).copied().unwrap_or(Some(0))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use beebeeb_core::search_index::DEFAULT_NUM_SHARDS;

    use super::*;

    fn differing(a: &BucketDigests, b: &BucketDigests) -> BTreeSet<u32> {
        (0..DEFAULT_NUM_SHARDS)
            .filter(|bucket| a.get(*bucket) != b.get(*bucket))
            .collect()
    }

    #[test]
    fn a_bucket_without_items_is_zero_and_a_file_in_and_out_is_nothing() {
        let index = SearchIndex::new(DEFAULT_NUM_SHARDS);
        let mut digests = BucketDigests::default();
        assert_eq!(digests.get(5), Some(0));
        digests.toggle(&index, "file-1", "Annual report 2026.pdf");
        assert_ne!(differing(&digests, &BucketDigests::default()), BTreeSet::new());
        digests.toggle(&index, "file-1", "Annual report 2026.pdf");
        assert!(
            (0..DEFAULT_NUM_SHARDS).all(|bucket| digests.get(bucket) == Some(0)),
            "taken out again"
        );
    }

    /// The buckets a rename changes in the numbers are the buckets core says it dirtied: nothing more, nothing less.
    #[test]
    fn a_rename_changes_the_numbers_of_exactly_the_buckets_core_dirties() {
        let names = [
            ("a", "Docs/alpha.txt"),
            ("b", "Annual report 2026.pdf"),
            ("c", "Café receipts.xlsx"),
            ("d", "IMG_0042 holiday.heic"),
        ];
        for (renamed, to) in [
            ("b", "Annual report final.pdf"),
            ("c", "Überweisung.txt"),
            ("a", "alpha.txt"),
        ] {
            let pairs: Vec<(String, String)> = names.iter().map(|(i, n)| (i.to_string(), n.to_string())).collect();
            let mut index = SearchIndex::build(&pairs, DEFAULT_NUM_SHARDS);
            let mut local = super::super::LocalSearchIndex {
                index: index.clone(),
                records: pairs
                    .iter()
                    .map(|(id, name)| {
                        (
                            id.clone(),
                            super::super::LocalSearchRecord {
                                file_id: id.clone(),
                                name: name.clone(),
                                rel_path: name.clone(),
                                status: "local".into(),
                                size_bytes: 1,
                                modified_at: 1,
                                shared_with_me: false,
                            },
                        )
                    })
                    .collect(),
            };
            let before = BucketDigests::scan(&local);
            let dirty = index.upsert(renamed, to);
            local.index = index;
            local.records.get_mut(renamed).unwrap().name = to.to_string();
            let after = BucketDigests::scan(&local);
            assert_eq!(differing(&before, &after), dirty, "rename {renamed} -> {to}");
        }
    }

    /// Toggling out the old name and in the new one gives the same numbers as a scan of the new state.
    #[test]
    fn toggling_a_change_equals_a_scan_of_the_result() {
        let index = SearchIndex::new(DEFAULT_NUM_SHARDS);
        let mut live = BucketDigests::default();
        let mut names = std::collections::BTreeMap::new();
        for step in 0..200u32 {
            let id = format!("file-{}", step % 37);
            let new = format!("name {} part{}.txt", step % 11, step % 5);
            if let Some(old) = names.insert(id.clone(), new.clone()) {
                live.toggle(&index, &id, &old);
            }
            live.toggle(&index, &id, &new);
            if step % 9 == 0 {
                let gone = format!("file-{}", (step + 3) % 37);
                if let Some(old) = names.remove(&gone) {
                    live.toggle(&index, &gone, &old);
                }
            }
        }
        let mut scanned = BucketDigests::default();
        for (id, name) in &names {
            scanned.toggle(&index, id, name);
        }
        assert_eq!(live, scanned);
    }

    #[test]
    fn a_name_core_refuses_has_no_items() {
        let index = SearchIndex::new(DEFAULT_NUM_SHARDS);
        let mut digests = BucketDigests::default();
        digests.toggle(&index, "file-1", &"x".repeat(MAX_SEARCH_INPUT_BYTES + 1));
        digests.toggle(&index, &"i".repeat(MAX_SEARCH_INPUT_BYTES + 1), "fine.txt");
        assert!((0..DEFAULT_NUM_SHARDS).all(|bucket| digests.get(bucket) == Some(0)));
    }
}
