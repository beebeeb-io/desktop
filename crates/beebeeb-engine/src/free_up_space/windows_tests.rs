//! Win-16: Free up space and the downloaded limit on real Windows, on a scratch QA sync root.
//!
//! The root is connected with no callbacks (dehydration needs a running provider: the pattern of
//! `windows_cf/reconcile_tests.rs`, T18) and revoked on drop. Every name is invented.
use super::{
    KEPT_EDITED, KEPT_OPEN_ELSEWHERE, LIMIT_SPARES_OPENED_SECS, free_over_limit_now, free_up_space_windows_while,
};
use crate::state_db::{FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState, StateDb};
use crate::windows_cf::placeholders;
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Storage::CloudFilters::*;
use windows::core::PCWSTR;

/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: the bytes are not on disk.
const RECALL: u32 = 0x0040_0000;
const NOW: i64 = 1_000_000;

struct Root {
    key: CF_CONNECTION_KEY,
    db: StateDb,
    root: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Root {
    fn connected() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        crate::windows_cf::register_test_sync_root(&root).unwrap();
        let table = [CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        }];
        let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: the path and the table outlive the call; no callback is registered.
        let key = unsafe { CfConnectSyncRoot(PCWSTR(root_wide.as_ptr()), table.as_ptr(), None, CF_CONNECT_FLAG_NONE) }
            .expect("connect the scratch root");
        Self {
            key,
            db,
            root,
            _temp: temp,
        }
    }

    /// A downloaded file `rel` (file id = its path): an in-sync placeholder holding `bytes`, recorded as the agreed
    /// content, counted as downloaded and last opened at `opened_at`.
    fn downloaded(&self, rel: &str, bytes: &[u8], opened_at: i64) -> std::path::PathBuf {
        self.db
            .upsert_file(&FileEntry {
                file_id: rel.into(),
                path: rel.into(),
                status: FileStatus::Local,
                size_bytes: bytes.len() as i64,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: None,
                item_kind: ItemKind::File,
            })
            .unwrap();
        let path = self.root.join(rel.replace('/', "\\"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        placeholders::convert_to_unsynced_placeholder(&path, "temporary-local-id").unwrap();
        placeholders::convert_to_in_sync_placeholder(&path, rel).unwrap();
        self.db
            .set_file_contract_state(&FileContractState {
                file_id: rel.into(),
                namespace: Namespace::MyFiles,
                parent_id: None,
                shared_root_id: None,
                share_id: None,
                owner_email: None,
                permission_bits: 1,
                item_kind: ItemKind::File,
                content_type: None,
                current_version: 1,
                current_object_version_id: None,
                local_base_version: 1,
                local_hash: Some(crate::engine_bridge::cached_sha256_file_hex(rel, &path).unwrap()),
                cache_path: None,
                cache_bytes: 0,
                pin_state: PinState::Unpinned,
                inherited_pin_state: PinState::Unpinned,
                last_sync_at: 1,
            })
            .unwrap();
        self.db.mark_cached(rel, "", bytes.len() as i64, opened_at).unwrap();
        path
    }

    fn status(&self, rel: &str) -> FileStatus {
        self.db.get_file(rel).unwrap().unwrap().status
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        // SAFETY: the key of the connection made in `connected`, disconnected once.
        let _ = unsafe { CfDisconnectSyncRoot(self.key) };
        crate::windows_cf::unregister_any_sync_root(&self.root).unwrap();
    }
}

fn bits(path: &std::path::Path) -> u32 {
    placeholders::read_os_placeholder_state(path).unwrap()
}

fn on_disk(path: &std::path::Path) -> bool {
    bits(path) & RECALL == 0
}

/// Red first (old task 1651, win-08's cause 3): the downloaded limit flipped the rows to online only and left every
/// byte on disk (`evict_unpinned_cache_until_under`; `engine_bridge/tests/trash_ops.rs` pinned that it deletes no
/// file), so it freed 0 bytes. Now the files over the limit go through Free up space: oldest opened first, their
/// bytes really leave the disk, and only as many as the limit needs.
#[test]
fn win16_the_limit_frees_the_oldest_files_bytes_on_disk() {
    let r = Root::connected();
    let old = r.downloaded("a/old.bin", &[1u8; 4096], 10);
    let older = r.downloaded("a/older.bin", &[2u8; 4096], 5);
    let newest = r.downloaded("b/newest.bin", &[3u8; 4096], 20);
    let fresh = r.downloaded("b/fresh.bin", &[4u8; 4096], NOW - 1);
    assert!(
        [&old, &older, &newest, &fresh].iter().all(|p| on_disk(p)),
        "all four downloaded"
    );

    // 16 KiB counted, a limit of 8 KiB: the two oldest go (8 KiB); the third oldest is not needed, and the file
    // opened a moment ago is never picked while its fetch may still be writing.
    let (result, freed) = free_over_limit_now(&crate::identity::TEST, &r.db, &r.root, 8 * 1024, NOW, &|| true).unwrap();

    assert_eq!(freed, vec!["a/older.bin".to_string(), "a/old.bin".to_string()]);
    assert_eq!(result.bytes_freed, 8192, "the real bytes, not a figure");
    assert!(result.not_freed.is_empty(), "{:?}", result.not_freed);
    assert!(!on_disk(&older) && !on_disk(&old), "their bytes left the disk");
    assert_eq!(
        (r.status("a/older.bin"), r.status("a/old.bin")),
        (FileStatus::CloudOnly, FileStatus::CloudOnly)
    );
    assert!(on_disk(&newest) && on_disk(&fresh), "the rest stays");
    assert_eq!(
        r.db.cache_bytes_by_effective_pin(false).unwrap(),
        8192,
        "the figure follows"
    );
    const { assert!(LIMIT_SPARES_OPENED_SECS > 1) };
}

/// The data rules on the limit's path: a kept file and a file holding a change that is not sent stay byte for byte,
/// however far over the limit, and each is answered with its reason.
#[test]
fn win16_the_limit_never_frees_a_kept_file_or_an_unsent_change() {
    let r = Root::connected();
    let kept = r.downloaded("kept.bin", &[5u8; 4096], 1);
    r.db.set_recursive_pin("kept.bin", true, 2).unwrap();
    let edited = r.downloaded("edited.txt", b"the synced words", 3);
    std::fs::write(&edited, b"an edit not sent yet").unwrap();
    let free = r.downloaded("free.bin", &[6u8; 4096], 4);

    let (result, freed) = free_over_limit_now(&crate::identity::TEST, &r.db, &r.root, 0, NOW, &|| true).unwrap();

    assert_eq!(freed, vec!["free.bin".to_string()], "the control is freed");
    assert!(!on_disk(&free));
    assert_eq!(std::fs::read(&kept).unwrap(), vec![5u8; 4096], "the kept file stays");
    assert_eq!(r.status("kept.bin"), FileStatus::Local);
    assert_eq!(
        std::fs::read(&edited).unwrap(),
        b"an edit not sent yet",
        "the change stays"
    );
    assert_eq!(r.status("edited.txt"), FileStatus::Local);
    assert_eq!(
        result
            .not_freed
            .iter()
            .map(|kept| (kept.file_id.as_str(), kept.reason))
            .collect::<Vec<_>>(),
        vec![("edited.txt", KEPT_EDITED)],
        "the change is answered with its reason; a kept file is not a file Free up space picked"
    );
}

/// Win-08's cause 1: Free up space on Windows said nothing about the files it kept (`not_freed` was always empty),
/// and some it skipped without a log line. Now every file it picked and kept is answered, with its reason.
#[test]
fn win16_free_up_space_answers_each_file_it_keeps() {
    let r = Root::connected();
    let edited = r.downloaded("x/edited.txt", b"synced", 1);
    std::fs::write(&edited, b"edited here").unwrap();
    let other = r.downloaded("x/other.bin", &[7u8; 4096], 2);
    let free = r.downloaded("x/free.bin", &[8u8; 4096], 3);

    let result = free_up_space_windows_while(&crate::identity::TEST, &r.db, &r.root, &|| true).unwrap();

    assert_eq!(result.bytes_freed, 8192, "both agreed files are freed");
    assert!(!on_disk(&other) && !on_disk(&free));
    assert_eq!(std::fs::read(&edited).unwrap(), b"edited here");
    assert_eq!(result.not_freed.len(), 1, "{:?}", result.not_freed);
    assert_eq!(
        (result.not_freed[0].file_id.as_str(), result.not_freed[0].reason),
        ("x/edited.txt", KEPT_EDITED)
    );
}

/// "Not open": a file another program has open stays, byte for byte, and is answered as open elsewhere.
#[test]
fn win16_a_file_open_in_another_program_stays() {
    let r = Root::connected();
    let open = r.downloaded("open.bin", &[9u8; 4096], 1);
    let free = r.downloaded("free.bin", &[10u8; 4096], 2);
    let held = std::fs::File::open(&open).unwrap();

    let result = free_up_space_windows_while(&crate::identity::TEST, &r.db, &r.root, &|| true).unwrap();
    drop(held);

    assert!(!on_disk(&free), "the control is freed");
    assert_eq!(std::fs::read(&open).unwrap(), vec![9u8; 4096], "the open file stays");
    assert_eq!(r.status("open.bin"), FileStatus::Local);
    assert_eq!(
        result
            .not_freed
            .iter()
            .map(|kept| (kept.file_id.as_str(), kept.reason))
            .collect::<Vec<_>>(),
        vec![("open.bin", KEPT_OPEN_ELSEWHERE)]
    );
}
