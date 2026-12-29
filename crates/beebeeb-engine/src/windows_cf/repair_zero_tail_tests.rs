//! Win-27 on real Windows, on a scratch QA sync root connected with no callbacks (dehydration needs a running
//! provider: the pattern of `reconcile_tests.rs`, T18), revoked on drop. A broken copy is made as 0.9.x left it: in
//! sync, wholly on disk, its last partial page zeros, its row's agreed content the server's bytes. Every name is
//! invented.
use super::*;
use crate::state_db::{FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState};
use crate::windows_cf::placeholders;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;

const RECALL: u32 = 0x0040_0000;
const PINNED: u32 = 0x0008_0000;
/// 4096 + 904: a partial last page.
const SIZE: usize = 5000;

fn server_bytes(seed: u8) -> Vec<u8> {
    (0..SIZE)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) | 1)
        .collect()
}

/// The server's bytes with the last partial page stored as zeros: what 0.9.x left on disk.
fn zero_tail(bytes: &[u8]) -> Vec<u8> {
    let mut broken = bytes.to_vec();
    broken[SIZE - SIZE % 4096..].fill(0);
    broken
}

fn sha(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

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

    /// A downloaded file `id` (file id = its path) whose placeholder holds `on_disk`, in sync, and whose row records
    /// `agreed` as its agreed content.
    fn copy(&self, id: &str, on_disk: &[u8], agreed: &[u8]) -> std::path::PathBuf {
        self.db
            .upsert_file(&FileEntry {
                file_id: id.into(),
                path: id.into(),
                status: FileStatus::Local,
                size_bytes: agreed.len() as i64,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: None,
                item_kind: ItemKind::File,
            })
            .unwrap();
        self.db
            .set_file_contract_state(&FileContractState {
                file_id: id.into(),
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
                local_hash: Some(sha(agreed)),
                cache_path: Some(String::new()),
                cache_bytes: agreed.len() as i64,
                pin_state: PinState::Unpinned,
                inherited_pin_state: PinState::Unpinned,
                last_sync_at: 1,
            })
            .unwrap();
        let path = self.root.join(id);
        std::fs::write(&path, on_disk).unwrap();
        placeholders::convert_to_unsynced_placeholder(&path, "temporary-local-id").unwrap();
        placeholders::convert_to_in_sync_placeholder(&path, id).unwrap();
        path
    }

    fn row(&self, id: &str) -> crate::state_db::ZeroTailCandidate {
        self.db
            .zero_tail_candidates()
            .unwrap()
            .into_iter()
            .find(|row| row.file_id == id)
            .unwrap_or_else(|| panic!("{id} is a candidate"))
    }

    fn status(&self, id: &str) -> FileStatus {
        self.db.get_file(id).unwrap().unwrap().status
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

/// Red first: the broken copy is in sync, wholly on disk and not the server's bytes: nothing else in this build ever
/// looks at it again (the stale pass and Free up space read "in sync" as agreed). The repair empties it at its size.
#[test]
fn win27_a_zero_tail_copy_is_emptied_at_its_size() {
    let r = Root::connected();
    let good = server_bytes(1);
    let broken = r.copy("report.docx", &zero_tail(&good), &good);
    assert_eq!(
        placeholders::placeholder_in_sync(&broken),
        Some(true),
        "0.9.x reported it in sync"
    );
    assert_eq!(bits(&broken) & RECALL, 0, "wholly on disk");

    let row = r.row("report.docx");
    assert_eq!(super::repair(&r.db, &row, &broken), ZeroTail::Emptied { kept: false });

    assert_eq!(
        bits(&broken) & RECALL,
        RECALL,
        "nothing on disk: the next read fetches it whole"
    );
    assert_eq!(
        std::fs::symlink_metadata(&broken).unwrap().len(),
        SIZE as u64,
        "at its present size"
    );
    assert_eq!(r.status("report.docx"), FileStatus::CloudOnly);
    let contract = r.db.get_file_contract_state("report.docx").unwrap().unwrap();
    assert_eq!((contract.local_hash, contract.cache_bytes), (None, 0));
}

/// A kept file: emptied with its pin taken off and put back, so the kept-file step fetches it again.
#[test]
fn win27_a_kept_zero_tail_copy_keeps_its_pin() {
    let r = Root::connected();
    let good = server_bytes(2);
    let kept = r.copy("kept.docx", &zero_tail(&good), &good);
    placeholders::set_pin_state(&kept, true, false).unwrap();

    let row = r.row("kept.docx");
    assert_eq!(super::repair(&r.db, &row, &kept), ZeroTail::Emptied { kept: true });

    assert_eq!(bits(&kept) & (RECALL | PINNED), RECALL | PINNED, "empty and still kept");
    assert_eq!(r.status("kept.docx"), FileStatus::CloudOnly);
}

/// What is not a broken copy stays byte for byte: a file that really ends in zeros (equal to its agreed content), a
/// change (not in sync: the platform would refuse the empty anyway), a tail with data, and a whole number of pages.
#[test]
fn win27_what_is_not_a_broken_copy_stays() {
    let r = Root::connected();
    let zeros = zero_tail(&server_bytes(3));
    let real_zeros = r.copy("zeros.bin", &zeros, &zeros);
    let good = server_bytes(4);
    let edit = r.copy("edit.bin", &zero_tail(&good), &good);
    std::fs::write(&edit, zero_tail(&good)).unwrap();
    let other = server_bytes(5);
    let data_tail = r.copy("data.bin", &other, &server_bytes(6));

    for (id, path, why) in [
        ("zeros.bin", &real_zeros, "agreed"),
        ("edit.bin", &edit, "not_in_sync"),
        ("data.bin", &data_tail, "tail_has_data"),
    ] {
        let before = std::fs::read(path).unwrap();
        assert_eq!(super::repair(&r.db, &r.row(id), path), ZeroTail::Fine(why), "{id}");
        assert_eq!(std::fs::read(path).unwrap(), before, "{id} stays byte for byte");
        assert_eq!(r.status(id), FileStatus::Local, "{id}");
    }
}

/// A last page that is full: the one-time repair leaves it, a caller that asks for it gets it looked at too.
#[test]
fn a_full_last_page_of_zeros_is_emptied_only_when_asked() {
    let r = Root::connected();
    let good: Vec<u8> = server_bytes(9).into_iter().cycle().take(8192).collect();
    let mut broken = good.clone();
    broken[4096..].fill(0);
    let path = r.copy("pages.bin", &broken, &good);
    // Not one of `zero_tail_candidates`: those have a partial last page.
    let row = ZeroTailCandidate {
        file_id: "pages.bin".into(),
        path: "pages.bin".into(),
        size_bytes: 8192,
        local_hash: sha(&good),
    };

    assert_eq!(super::repair(&r.db, &row, &path), ZeroTail::Fine("aligned"));
    assert_eq!(std::fs::read(&path).unwrap(), broken);

    assert_eq!(
        super::repair_tail(&r.db, &row, &path, true),
        ZeroTail::Emptied { kept: false }
    );
    assert_eq!(
        bits(&path) & RECALL,
        RECALL,
        "nothing on disk: the next read fetches it whole"
    );
    assert_eq!(r.status("pages.bin"), FileStatus::CloudOnly);
}

/// The pass at start: once per database. A copy in use leaves it owed; once nothing is left for later it is done.
#[test]
fn win27_the_pass_is_owed_until_nothing_is_left_for_later() {
    let r = Root::connected();
    let good = server_bytes(7);
    let broken = r.copy("a.docx", &zero_tail(&good), &good);
    let fine = r.copy("b.bin", &server_bytes(8), &server_bytes(8));

    let held = std::fs::File::open(&broken).unwrap();
    let pass = super::repair_all(&r.db, &r.root, &|| false).unwrap();
    assert_eq!(
        (pass.looked_at, pass.emptied, pass.fine, pass.later),
        (2, 0, 1, 1),
        "{pass:?}"
    );
    drop(held);

    let pass = super::repair_all(&r.db, &r.root, &|| false).unwrap();
    assert_eq!((pass.looked_at, pass.emptied, pass.later), (2, 1, 0), "{pass:?}");
    assert_eq!(bits(&broken) & RECALL, RECALL);
    assert_eq!(bits(&fine) & RECALL, 0);
}
