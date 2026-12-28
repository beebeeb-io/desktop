//! The preview store's keys-at-stake proofs (dm-154). Every id and byte is invented.

use super::*;

const FILE_A: &str = "0190d8a6-1b2c-7d3e-8f40-0123456789ab";
const FILE_B: &str = "0190d8a6-1b2c-7d3e-8f40-0123456789ac";
const MARK: &[u8; 16] = b"PLAINPICTUREBYTE";

fn key(n: u8) -> MasterKey {
    MasterKey::from_bytes([n; 32])
}

fn picture(version: i64, slot: PictureSlot, len: usize) -> StoredPicture {
    let mut bytes = vec![0xCDu8; len];
    bytes[..16].copy_from_slice(MARK);
    StoredPicture {
        version,
        content_version: 0,
        slot,
        format: PictureFormat::Webp,
        px: 512,
        server_bytes: Some(len as u64),
        bytes: Zeroizing::new(bytes),
    }
}

fn files(dir: &Path) -> Vec<PathBuf> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out)
            } else {
                out.push(p)
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

#[test]
fn round_trip_and_versions() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    store.put(FILE_A, &picture(3, PictureSlot::Medium, 400)).unwrap();
    let got = store.get(FILE_A, PictureSlot::Medium).unwrap();
    assert_eq!((got.version, got.px, got.server_bytes), (3, 512, Some(400)));
    assert_eq!(got.format, PictureFormat::Webp);
    assert_eq!(&got.bytes[..16], MARK);
    assert!(
        store.get(FILE_A, PictureSlot::Large).is_none(),
        "another slot is another entry"
    );
    assert!(store.get_at(FILE_A, PictureSlot::Medium, 3, 0).is_some());
    assert!(
        store.get_at(FILE_A, PictureSlot::Medium, 4, 0).is_none(),
        "another version answers nothing"
    );
    store.put(FILE_A, &picture(4, PictureSlot::Medium, 500)).unwrap();
    assert!(store.get_at(FILE_A, PictureSlot::Medium, 3, 0).is_none());
    assert_eq!(store.get(FILE_A, PictureSlot::Medium).unwrap().bytes.len(), 500);
    assert_eq!(
        store.put(FILE_A, &picture(2, PictureSlot::Medium, 100)),
        Err(StoreRefused::Stale)
    );
    assert_eq!(store.get(FILE_A, PictureSlot::Medium).unwrap().version, 4);
    assert_eq!(
        store.put(FILE_A, &picture(-1, PictureSlot::Medium, 100)),
        Err(StoreRefused::Refused)
    );
    assert_eq!(
        store.put(FILE_A, &picture(5, PictureSlot::Medium, 16).with_empty()),
        Err(StoreRefused::Refused)
    );
}

#[test]
fn a_picture_is_found_by_its_time_or_by_its_content() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    let numbered = StoredPicture {
        content_version: 7,
        ..picture(3, PictureSlot::Medium, 400)
    };
    store.put(FILE_A, &numbered).unwrap();
    let at = |id: &str, version, content| store.get_at(id, PictureSlot::Medium, version, content);
    let got = at(FILE_A, 9, 7).expect("the same content at another time");
    assert_eq!((got.version, got.content_version), (3, 7));
    assert_eq!((got.px, got.server_bytes, got.bytes.len()), (512, Some(400), 400));
    assert_eq!(&got.bytes[..16], MARK);
    assert!(at(FILE_A, 9, 8).is_none(), "another content");
    assert!(at(FILE_A, 3, 8).is_none(), "another content at the same time");
    assert!(at(FILE_A, 9, 0).is_none(), "the row's content is not known");
    store.put(FILE_B, &picture(3, PictureSlot::Medium, 400)).unwrap();
    assert!(at(FILE_B, 9, 0).is_none(), "two unknown contents are no match");
    assert!(at(FILE_B, 3, 0).is_some());
    let negative = StoredPicture {
        content_version: -1,
        ..picture(4, PictureSlot::Medium, 400)
    };
    assert_eq!(store.put(FILE_A, &negative), Err(StoreRefused::Refused));
}

#[test]
fn an_entry_with_the_first_head_opens_without_a_content_version() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    let old = picture(3, PictureSlot::Medium, 400);
    let mut plain = b"BPS1".to_vec();
    plain.push(old.slot.code());
    plain.push(old.format.code());
    plain.extend_from_slice(&old.px.to_be_bytes());
    plain.push(1);
    plain.extend_from_slice(&400u64.to_be_bytes());
    assert_eq!(plain.len(), 19);
    plain.extend_from_slice(&old.bytes);
    let meta = SnapshotMeta {
        base_version: old.version,
        saved_at: now(),
        kind: SEAL_KIND,
    };
    let sealed = seal_recovery_snapshot(&k, FILE_A, &meta, &plain).unwrap();
    let path = store.entry_path(FILE_A, PictureSlot::Medium);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, sealed).unwrap();
    let got = store.get(FILE_A, PictureSlot::Medium).expect("it opens");
    assert_eq!((got.version, got.content_version, got.px), (3, 0, 512));
    assert_eq!(got.server_bytes, Some(400));
    assert_eq!(got.bytes, old.bytes, "every byte of the picture");
}

impl StoredPicture {
    fn with_empty(mut self) -> Self {
        self.bytes = Zeroizing::new(Vec::new());
        self
    }
}

#[test]
fn another_account_or_another_file_name_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let (k1, k2) = (key(1), key(2));
    let mine = PreviewStore::new(dir.path(), "acct", &k1, GB);
    mine.put(FILE_A, &picture(1, PictureSlot::Large, 300)).unwrap();
    // Same folder, another key: nothing opens (and the entry that does not open is dropped).
    assert!(PreviewStore::new(dir.path(), "acct", &k2, GB)
        .get(FILE_A, PictureSlot::Large)
        .is_none());
    // Another account's folder: nothing there.
    mine.put(FILE_A, &picture(1, PictureSlot::Large, 300)).unwrap();
    assert!(PreviewStore::new(dir.path(), "other", &k1, GB)
        .get(FILE_A, PictureSlot::Large)
        .is_none());
    // An entry moved to another file's name does not open.
    mine.put(FILE_A, &picture(1, PictureSlot::Large, 300)).unwrap();
    fs::copy(
        mine.entry_path(FILE_A, PictureSlot::Large),
        mine.entry_path(FILE_B, PictureSlot::Large),
    )
    .unwrap();
    assert!(mine.get(FILE_B, PictureSlot::Large).is_none());
    // An entry moved to another slot's name does not open either.
    fs::copy(
        mine.entry_path(FILE_A, PictureSlot::Large),
        mine.entry_path(FILE_A, PictureSlot::Preview),
    )
    .unwrap();
    assert!(mine.get(FILE_A, PictureSlot::Preview).is_none());
    assert!(mine.get(FILE_A, PictureSlot::Large).is_some());
}

#[test]
fn a_lowered_cap_evicts_least_recently_used_first() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let mut store = PreviewStore::new(dir.path(), "acct", &k, GB);
    let ids: Vec<String> = (0..4)
        .map(|n| format!("0190d8a6-1b2c-7d3e-8f40-00000000000{n}"))
        .collect();
    for (n, id) in ids.iter().enumerate() {
        store.put(id, &picture(1, PictureSlot::Medium, 100_000)).unwrap();
        let past = SystemTime::now() - std::time::Duration::from_secs(100 - n as u64 * 10);
        OpenOptions::new()
            .write(true)
            .open(store.entry_path(id, PictureSlot::Medium))
            .unwrap()
            .set_modified(past)
            .unwrap();
    }
    assert_eq!(store.usage().count, 4);
    // Reading the oldest makes it the newest.
    assert!(store.get(&ids[0], PictureSlot::Medium).is_some());
    let one = store.usage().bytes / 4;
    let usage = store.set_cap(one * 2 + one / 2);
    assert!(usage.bytes <= usage.cap_bytes, "under the new cap at once");
    assert_eq!(usage.count, 2);
    assert!(
        store.get(&ids[1], PictureSlot::Medium).is_none(),
        "the least recently used goes first"
    );
    assert!(store.get(&ids[2], PictureSlot::Medium).is_none());
    assert!(store.get(&ids[0], PictureSlot::Medium).is_some());
    assert!(store.get(&ids[3], PictureSlot::Medium).is_some());
}

#[test]
fn every_keep_evicts_to_the_cap_and_the_new_entry_stays() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, 250_000);
    for n in 0..5 {
        let id = format!("0190d8a6-1b2c-7d3e-8f40-00000000001{n}");
        store.put(&id, &picture(1, PictureSlot::Large, 100_000)).unwrap();
        assert!(store.usage().bytes <= 250_000);
        assert!(store.get(&id, PictureSlot::Large).is_some(), "the one just kept stays");
    }
    // One picture larger than the whole cap is refused, and nothing is lost for it.
    assert_eq!(
        store.put(FILE_A, &picture(1, PictureSlot::Large, 300_000)),
        Err(StoreRefused::Refused)
    );
    assert_eq!(store.usage().count, 2);
}

#[test]
fn nothing_plaintext_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    store.put(FILE_A, &picture(1, PictureSlot::Preview, 4096)).unwrap();
    let all = files(dir.path());
    assert_eq!(all.len(), 1);
    for path in all {
        let name = path.to_string_lossy().to_string();
        assert!(!name.contains(FILE_A) && !name.contains("acct"));
        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.windows(16).any(|w| w == MARK));
        assert!(!bytes.windows(16).any(|w| w.iter().all(|b| *b == 0xCD)));
    }
}

#[test]
fn a_damaged_entry_opens_to_nothing_and_a_wipe_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    store.put(FILE_A, &picture(1, PictureSlot::Medium, 200)).unwrap();
    let path = store.entry_path(FILE_A, PictureSlot::Medium);
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(store.get(FILE_A, PictureSlot::Medium).is_none());
    assert!(!path.exists());
    store.put(FILE_A, &picture(1, PictureSlot::Medium, 200)).unwrap();
    store.put(FILE_B, &picture(1, PictureSlot::Large, 200)).unwrap();
    wipe_account(dir.path(), "acct").unwrap();
    assert!(files(dir.path()).is_empty());
    wipe_account(dir.path(), "acct").unwrap();
}

#[test]
fn the_default_cap_and_its_range() {
    assert_eq!(default_cap_bytes(100 * GB), 10 * GB);
    assert_eq!(default_cap_bytes(2000 * GB), 20 * GB);
    assert_eq!(cap_range(Some(100 * GB)), (GB, 50 * GB));
    assert_eq!(cap_range(Some(GB)), (GB, GB), "never a range that is empty");
    assert_eq!(cap_range(None).0, GB);
}

/// The disk reading works where the store runs (Unix statvfs, Windows GetDiskFreeSpaceExW): the cap and the
/// low-disk stop read it, and without it they would not hold.
#[cfg(any(unix, windows))]
#[test]
fn the_disk_is_read_for_the_folder_it_lives_on() {
    let dir = tempfile::tempdir().unwrap();
    let (total, free) = disk_space(dir.path()).expect("the disk of an existing folder is read");
    assert!(total > 0, "a disk has a size");
    assert!(free <= total, "free is part of the total");
    assert!(default_cap_bytes(total) <= DEFAULT_CAP_CEILING_BYTES);
    assert_eq!(default_cap_bytes(total), DEFAULT_CAP_CEILING_BYTES.min(total / 10));
    let (low, top) = cap_range(Some(free));
    assert!(low <= top);
    assert!(
        disk_space(&dir.path().join("no-such-folder").join("deeper")).is_none(),
        "a path that is not there reads as unknown, not as zero"
    );
}

/// fixall C3: a keep under the cap and a usage read answer from the running total of the folder, not from a walk of
/// it. The folder is made unlistable (write and search only): a keep still lands, and the total still counts it.
#[cfg(unix)]
#[test]
fn a_keep_under_the_cap_and_the_usage_do_not_walk_the_folder() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    let id = |n: usize| format!("0190d8a6-1b2c-7d3e-8f40-00000000002{n}");
    for n in 0..3 {
        store.put(&id(n), &picture(1, PictureSlot::Medium, 10_000)).unwrap();
    }
    let seeded = store.usage();
    assert_eq!(seeded.count, 3);
    let folder = account_dir(dir.path(), "acct");
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o300)).unwrap();
    // Root lists any folder: nothing is proven there.
    let listable = fs::read_dir(&folder).is_ok();
    let kept: Vec<_> = (3..5)
        .map(|n| store.put(&id(n), &picture(1, PictureSlot::Medium, 10_000)))
        .collect();
    let usage = store.usage();
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(kept.iter().all(Result::is_ok));
    if listable {
        return;
    }
    assert_eq!(usage.count, 5, "the total counts the keeps with no walk");
    assert_eq!(usage.bytes, seeded.bytes / 3 * 5);
    // The total is the folder's: a walk now agrees.
    let on_disk: u64 = files(&folder).iter().map(|p| fs::metadata(p).unwrap().len()).sum();
    assert_eq!(usage.bytes, on_disk);
}

fn on_disk(dir: &Path) -> (u64, u64) {
    let all = files(dir);
    (
        all.iter().map(|p| fs::metadata(p).unwrap().len()).sum(),
        all.len() as u64,
    )
}

/// fixall C3: the running total follows every write (a keep, a replaced entry, a removal, a damaged entry dropped by
/// a read, an eviction, a wipe) and is what a walk of the folder would say.
#[test]
fn the_running_total_is_what_the_folder_holds_after_every_write() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, 1_000_000);
    let id = |n: usize| format!("0190d8a6-1b2c-7d3e-8f40-0000000000{n:02}");
    let agrees = |store: &PreviewStore<'_>| {
        let usage = store.usage();
        assert_eq!((usage.bytes, usage.count), on_disk(dir.path()));
        usage
    };
    for n in 0..5 {
        store.put(&id(n), &picture(1, PictureSlot::Medium, 100_000)).unwrap();
    }
    assert_eq!(agrees(&store).count, 5);
    // A newer version of a kept entry replaces it: counted once, at its new size.
    store.put(&id(0), &picture(2, PictureSlot::Medium, 50_000)).unwrap();
    assert_eq!(agrees(&store).count, 5);
    store.remove(&id(1), PictureSlot::Medium);
    store.remove(&id(1), PictureSlot::Medium);
    assert_eq!(agrees(&store).count, 4);
    // A damaged entry is dropped by the read that finds it.
    let path = store.entry_path(&id(2), PictureSlot::Medium);
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(store.get(&id(2), PictureSlot::Medium).is_none());
    assert_eq!(agrees(&store).count, 3);
    // Past the cap: evicted to under it, the one just kept stays.
    for n in 10..30 {
        store.put(&id(n), &picture(1, PictureSlot::Medium, 100_000)).unwrap();
        assert!(agrees(&store).bytes <= 1_000_000);
        assert!(store.has(&id(n), PictureSlot::Medium));
    }
    // Another handle on the same folder (the engine makes one per call) reads the same total.
    let again = PreviewStore::new(dir.path(), "acct", &k, 1_000_000);
    assert_eq!(again.usage(), agrees(&store));
    wipe_account(dir.path(), "acct").unwrap();
    assert_eq!((store.usage().bytes, store.usage().count), (0, 0));
    store.put(&id(40), &picture(1, PictureSlot::Medium, 100_000)).unwrap();
    assert_eq!(agrees(&store).count, 1);
}

/// fixall C3: a store kept before this process started is read once, and one picture nearly as large as the cap
/// is kept (the eviction's slack never takes the entry just written).
#[test]
fn a_folder_from_an_earlier_run_is_counted_and_a_cap_sized_picture_stays() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    store.put(FILE_A, &picture(1, PictureSlot::Medium, 30_000)).unwrap();
    store.put(FILE_B, &picture(1, PictureSlot::Medium, 30_000)).unwrap();
    // What a new process starts from: no total in memory, and a leftover of an interrupted write.
    let folder = account_dir(dir.path(), "acct");
    fs::write(folder.join("leftover.new"), [0u8; 10]).unwrap();
    write_lock().remove(&folder);
    let usage = store.usage();
    assert_eq!(usage.count, 2);
    assert_eq!((usage.bytes, usage.count), on_disk(dir.path()), "the leftover is gone");
    let one = usage.bytes / 2;
    let tight = PreviewStore::new(dir.path(), "acct", &k, one + 100);
    let id = "0190d8a6-1b2c-7d3e-8f40-000000000099";
    tight.put(id, &picture(1, PictureSlot::Medium, 30_000)).unwrap();
    assert!(tight.get(id, PictureSlot::Medium).is_some());
    assert_eq!(tight.usage().count, 1);
}

/// fixall C3: asking whether an entry is kept reads nothing and touches nothing (the fill asks for every photo).
#[test]
fn asking_whether_a_picture_is_kept_does_not_open_or_touch_it() {
    let dir = tempfile::tempdir().unwrap();
    let k = key(1);
    let store = PreviewStore::new(dir.path(), "acct", &k, GB);
    assert!(!store.has(FILE_A, PictureSlot::Medium));
    store.put(FILE_A, &picture(1, PictureSlot::Medium, 400)).unwrap();
    let path = store.entry_path(FILE_A, PictureSlot::Medium);
    let past = SystemTime::now() - std::time::Duration::from_secs(1000);
    OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    assert!(store.has(FILE_A, PictureSlot::Medium));
    assert!(!store.has(FILE_A, PictureSlot::Large));
    assert!(!store.has(FILE_B, PictureSlot::Medium));
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before, "not touched");
    // Not opened either: another key's handle sees the entry and leaves it (a read would drop it).
    let other = key(2);
    assert!(PreviewStore::new(dir.path(), "acct", &other, GB).has(FILE_A, PictureSlot::Medium));
    assert!(path.exists());
    // A read is a use: it does touch.
    assert!(store.get(FILE_A, PictureSlot::Medium).is_some());
    assert!(fs::metadata(&path).unwrap().modified().unwrap() > before);
}
