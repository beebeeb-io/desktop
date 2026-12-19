//! Win-32: `placeholders::resize_placeholder` never gives a placeholder its size without the dehydrate flag (the
//! order that lost the last page of the next fetch, the data loss of 2026-12-17), on a scratch QA sync root
//! connected with no callbacks (dehydration needs a running provider), revoked on drop. Every name is invented.
use super::*;
use std::os::windows::ffi::OsStrExt;

const RECALL: u32 = 0x0040_0000;

struct Root {
    key: CF_CONNECTION_KEY,
    root: std::path::PathBuf,
    _temp: tempfile::TempDir,
}

impl Root {
    fn connected() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        crate::windows_cf::register_test_sync_root(&root).unwrap();
        let table = [CF_CALLBACK_REGISTRATION {
            Type: CF_CALLBACK_TYPE_NONE,
            Callback: None,
        }];
        let root_wide: Vec<u16> = root.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: the path and the table outlive the call; no callback is registered.
        let key = unsafe { CfConnectSyncRoot(PCWSTR(root_wide.as_ptr()), table.as_ptr(), None, CF_CONNECT_FLAG_NONE) }
            .expect("connect the scratch root");
        Self { key, root, _temp: temp }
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

fn size(path: &std::path::Path) -> u64 {
    std::fs::symlink_metadata(path).unwrap().len()
}

/// Out of sync with bytes on disk (a change): refused with its reason, every byte and the size kept. Before win-32
/// the size went in alone (no dehydrate flag), the lossy order.
#[test]
fn win32_a_copy_out_of_sync_holding_bytes_is_not_resized() {
    let r = Root::connected();
    let path = r.root.join("change.docx");
    let bytes = vec![7u8; 9000];
    std::fs::write(&path, &bytes).unwrap();
    placeholders::convert_to_unsynced_placeholder(&path, "local-change").unwrap();
    assert_eq!(placeholders::placeholder_in_sync(&path), Some(false));

    let refused = placeholders::resize_placeholder(&path, 17).unwrap_err();

    assert!(refused.to_string().contains("not in sync"), "{refused}");
    assert_eq!(std::fs::read(&path).unwrap(), bytes, "the change stays byte for byte");
    assert_eq!(size(&path), 9000);
}

/// Out of sync with nothing on disk: no write to lose, so the same safe update as in sync (size and dehydrate flag,
/// marked in sync). Before win-32 the size went in alone.
#[test]
fn win32_a_copy_out_of_sync_holding_nothing_takes_the_safe_update() {
    let r = Root::connected();
    let path = r.root.join("freed.docx");
    std::fs::write(&path, vec![8u8; 9000]).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, "qa-freed").unwrap();
    assert!(placeholders::dehydrate_placeholder(&path).unwrap() > 0);
    placeholders::mark_not_in_sync_path(&path).unwrap();
    assert_eq!(placeholders::placeholder_in_sync(&path), Some(false));
    assert_eq!(bits(&path) & RECALL, RECALL, "nothing on disk");

    placeholders::resize_placeholder(&path, 17).unwrap();

    assert_eq!(size(&path), 17);
    assert_eq!(placeholders::placeholder_in_sync(&path), Some(true));
    assert_eq!(bits(&path) & RECALL, RECALL, "still nothing on disk");
}

/// In sync: the size and the dehydrate flag in one update (win-04's fix; `own_save_native_tests` fetches after it).
#[test]
fn win32_an_in_sync_copy_is_resized_with_the_dehydrate_flag() {
    let r = Root::connected();
    let path = r.root.join("held.docx");
    std::fs::write(&path, vec![9u8; 9000]).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, "qa-held").unwrap();

    placeholders::resize_placeholder(&path, 17).unwrap();

    assert_eq!(size(&path), 17);
    assert_eq!(placeholders::placeholder_in_sync(&path), Some(true));
    assert_eq!(bits(&path) & RECALL, RECALL, "emptied in the same update");
}

/// No path of the resize calls the update without the dehydrate flag; a refusal of the flag is returned, never
/// followed by an update without it.
#[test]
fn win32_no_resize_path_uses_the_lossy_order() {
    let source = include_str!("placeholder_resize.rs").replace("\r\n", "\n");
    let start = source.find("pub fn resize_placeholder(").unwrap();
    let body = &source[start..start + source[start..].find("\n}\n").unwrap()];
    let calls = body.matches("update(").count();
    assert_eq!(
        body.matches("update(EMPTIED_UPDATE_FLAGS)").count(),
        calls,
        "every update in the resize carries the dehydrate flag"
    );
    assert!(!body.contains("CF_UPDATE_FLAG_NONE"));
    assert!(!body.contains("update(CF_UPDATE_FLAG_MARK_IN_SYNC)"));
}

/// Another open of the file breaks the exclusive oplock of the resize's handle (a scanner, the indexer: the
/// windows-latest runner, desktop PR 518, 2026-12-19, `0x80070006` from the update of a freed copy). The resize
/// opens the file again and the copy gets its size.
fn freed_copy(r: &Root, name: &str) -> std::path::PathBuf {
    let path = r.root.join(name);
    std::fs::write(&path, vec![8u8; 9000]).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, "qa-freed").unwrap();
    assert!(placeholders::dehydrate_placeholder(&path).unwrap() > 0);
    path
}

fn resized_and_still_empty(path: &std::path::Path) {
    assert_eq!(size(path), 17);
    assert_eq!(placeholders::placeholder_in_sync(path), Some(true));
    assert_eq!(bits(path) & RECALL, RECALL, "still nothing on disk");
}

#[test]
fn win32_an_oplock_broken_before_the_handle_is_referenced_is_opened_again() {
    let r = Root::connected();
    let path = freed_copy(&r, "broken-open.docx");
    placeholders::oplock_break::arm(placeholders::oplock_break::When::AfterOpen, 1);

    placeholders::resize_placeholder(&path, 17).unwrap();

    assert_eq!(placeholders::oplock_break::left(), 0, "the other open was made");
    resized_and_still_empty(&path);
}

#[test]
fn win32_an_oplock_broken_while_the_update_runs_does_not_fail_the_update() {
    let r = Root::connected();
    let path = freed_copy(&r, "broken-update.docx");
    placeholders::oplock_break::arm(placeholders::oplock_break::When::AfterReference, 1);

    placeholders::resize_placeholder(&path, 17).unwrap();

    assert_eq!(placeholders::oplock_break::left(), 0, "the other open was made");
    resized_and_still_empty(&path);
}
