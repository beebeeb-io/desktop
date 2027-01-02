//! Real Windows filesystem/CFAPI and SQLite tests; no provider registration or account.
use super::*;

/// The suite signs out as the real app (today's names; every root here is a temp one).
fn purge(db: &StateDb, root: Option<&Path>, unknown: &UnknownFiles) -> anyhow::Result<KeptAtSignOut> {
    super::purge(&crate::identity::TEST, db, root, unknown)
}
use crate::state_db::{FileContractState, FileEntry, FileStatus, ItemKind, Namespace, PinState};

struct Fixture {
    db: StateDb,
    root: std::path::PathBuf,
    temp: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        // Staged payloads must sit under the test identity's scratch folder: the purge gate accepts nothing
        // else under the OS temp dir (identity::TEST scopes its disposable roots to a sub-folder).
        let scratch = crate::identity::TEST.scratch_dir_in(&std::env::temp_dir());
        std::fs::create_dir_all(&scratch).unwrap();
        let temp = tempfile::tempdir_in(scratch).unwrap();
        let root = temp.path().join("root");
        std::fs::create_dir(&root).unwrap();
        let db = StateDb::open(temp.path().join("state.db")).unwrap();
        Self { db, root, temp }
    }

    /// A row with known content (task 2191: not a file of unknown content), as before.
    fn track(&self, path: &str, kind: ItemKind, status: FileStatus) {
        self.track_unknown(path, kind, status);
        self.db.mark_no_fetched_content(path).unwrap();
    }

    /// A row of unknown content (synced before task 1640).
    fn track_unknown(&self, path: &str, kind: ItemKind, status: FileStatus) {
        self.db
            .upsert_file(&FileEntry {
                file_id: path.into(),
                path: path.into(),
                status,
                size_bytes: 0,
                modified_at: 0,
                content_hash: None,
                remote_updated_at: 1,
                parent_id: None,
                item_kind: kind.clone(),
            })
            .unwrap();
        // upsert_file deliberately does not write item_kind; the engine uses
        // the contract setter too when a local CreateFolder has completed.
        self.db
            .set_file_contract_state(&FileContractState {
                file_id: path.into(),
                namespace: Namespace::MyFiles,
                parent_id: None,
                shared_root_id: None,
                share_id: None,
                owner_email: None,
                permission_bits: 1,
                item_kind: kind,
                content_type: None,
                current_version: 1,
                current_object_version_id: None,
                local_base_version: 1,
                local_hash: None,
                cache_path: None,
                cache_bytes: 0,
                pin_state: PinState::Inherit,
                inherited_pin_state: PinState::Unpinned,
                last_sync_at: 1,
            })
            .unwrap();
    }

    fn folder(&self, path: &str) {
        std::fs::create_dir(self.root.join(path)).unwrap();
        self.track(path, ItemKind::Folder, FileStatus::Local);
    }
}

#[test]
fn synced_plain_directories_sign_out_and_clear_rows() {
    let f = Fixture::new();
    f.folder("local");
    f.folder("local/nested");
    assert_eq!(f.db.list_files().unwrap().len(), 2);
    let result = purge(&f.db, Some(&f.root), &UnknownFiles::Delete);
    assert!(result.is_ok(), "synced plain directories must sign out: {result:?}");
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

#[test]
fn plain_directory_unsynced_child_preserves_bytes_and_rows() {
    let f = Fixture::new();
    f.folder("local");
    let child = f.root.join("local/unsynced.txt");
    std::fs::write(&child, b"unsynced bytes").unwrap();
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap_err();
    assert!(
        error.to_string().contains("aren’t on this PC’s list"),
        "must inspect children: {error:?}"
    );
    assert_eq!(std::fs::read(child).unwrap(), b"unsynced bytes");
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

#[test]
fn tracked_plain_file_still_requires_cloud_identity() {
    let f = Fixture::new();
    f.folder("local");
    let child = f.root.join("local/tracked.txt");
    std::fs::write(&child, b"potentially unsynced bytes").unwrap();
    f.track("local/tracked.txt", ItemKind::File, FileStatus::Local);
    assert!(purge(&f.db, Some(&f.root), &UnknownFiles::Delete).is_err());
    assert_eq!(std::fs::read(child).unwrap(), b"potentially unsynced bytes");
    assert_eq!(f.db.list_files().unwrap().len(), 2);
}

#[test]
fn unsynced_plain_directory_preserves_rows() {
    let f = Fixture::new();
    f.folder("local");
    f.track("local", ItemKind::Folder, FileStatus::Uploading);
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap_err();
    assert!(error.to_string().contains("haven’t been sent yet"), "{error:?}");
    assert!(f.root.join("local").is_dir());
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

#[test]
fn directory_at_file_row_is_not_accepted_as_synced_folder() {
    let f = Fixture::new();
    f.folder("local");
    f.track("local", ItemKind::File, FileStatus::Local);
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap_err();
    assert!(
        error.to_string().contains("changed kind"),
        "must reject the DB/disk kind mismatch before traversal: {error:?}"
    );
    assert!(f.root.join("local").is_dir());
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

#[test]
fn directory_junction_is_not_traversed_or_removed() {
    let f = Fixture::new();
    let outside = f.temp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("precious.txt"), b"outside bytes").unwrap();
    let link = f.root.join("link");
    let output = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success(), "junction fixture failed: {output:?}");
    f.track("link", ItemKind::Folder, FileStatus::Local);
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap_err();
    assert!(
        !error.to_string().contains("aren’t on this PC’s list"),
        "junction was traversed: {error:?}"
    );
    assert!(link.exists());
    assert_eq!(std::fs::read(outside.join("precious.txt")).unwrap(), b"outside bytes");
    assert_eq!(f.db.list_files().unwrap().len(), 1);
    std::fs::remove_dir(link).unwrap();
}

#[test]
fn prepared_directory_cannot_be_replaced_during_cleanup() {
    let f = Fixture::new();
    f.folder("local");
    let rows = f.db.list_files().unwrap();
    let known = rows.iter().map(|r| (r.path.clone(), r)).collect();
    let (mut files, mut directories) = (Vec::new(), Vec::new());
    prepare(
        &f.db,
        &f.root,
        &f.root,
        &known,
        &HashMap::new(),
        &UnknownFiles::Delete,
        None,
        &mut Vec::new(),
        &mut files,
        &mut directories,
    )
    .unwrap();
    assert_eq!(files.len(), 0);
    assert_eq!(directories.len(), 1);
    assert!(
        std::fs::rename(f.root.join("local"), f.root.join("replaced")).is_err(),
        "prepared directory must remain bound to the validated path"
    );
    drop(directories);
    purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

#[test]
fn child_arriving_after_prepare_blocks_nonrecursive_deletion() {
    let f = Fixture::new();
    f.folder("local");
    let rows = f.db.list_files().unwrap();
    let known = rows.iter().map(|r| (r.path.clone(), r)).collect();
    let (mut files, mut directories) = (Vec::new(), Vec::new());
    prepare(
        &f.db,
        &f.root,
        &f.root,
        &known,
        &HashMap::new(),
        &UnknownFiles::Delete,
        None,
        &mut Vec::new(),
        &mut files,
        &mut directories,
    )
    .unwrap();
    assert_eq!(directories.len(), 1);
    let child = f.root.join("local/late.txt");
    std::fs::write(&child, b"new unsynced bytes").unwrap();
    assert!(
        mark_for_deletion(&directories[0]).is_err(),
        "nonempty directory must survive"
    );
    drop(directories);
    assert_eq!(std::fs::read(&child).unwrap(), b"new unsynced bytes");
    assert_eq!(f.db.list_files().unwrap().len(), 1);
    assert!(purge(&f.db, Some(&f.root), &UnknownFiles::Delete).is_err());
    assert_eq!(std::fs::read(child).unwrap(), b"new unsynced bytes");
}

#[test]
fn round5_signout_retries_busy_completed_upload_and_leaves_zero_staged_plaintext() {
    let f = Fixture::new();
    let payload = f.temp.path().join("staged-plaintext");
    std::fs::write(&payload, b"server completed content").unwrap();
    f.db.track_staged_payload(&payload.to_string_lossy(), None, true)
        .unwrap();
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&payload)
        .unwrap();
    assert!(purge(&f.db, Some(&f.root), &UnknownFiles::Delete).is_err());
    assert_eq!(f.db.staged_payloads_for_signout().unwrap().len(), 1);
    drop(held);
    purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert_eq!(f.db.staged_payloads_for_signout().unwrap().len(), 0);
    assert_eq!([payload].iter().filter(|p| p.exists()).count(), 0);
}

#[test]
fn round5_signout_preserves_abandoned_legacy_upload_only_copy() {
    let f = Fixture::new();
    let payload = f.temp.path().join("legacy-only-copy");
    std::fs::write(&payload, b"unsynced version").unwrap();
    f.db.put_upload_resume(&crate::state_db::UploadResume {
        op_id: "abandoned-keep-mine".into(),
        payload_path: payload.to_string_lossy().into_owned(),
        payload_size: 16,
        payload_mtime_ns: 0,
        upload_session_id: "session".into(),
        server_file_id: "old-file".into(),
        object_version_id: "version".into(),
        chunk_size_bytes: 16,
        chunk_count: 1,
        acked_chunks: 0,
        metadata_applied: false,
        is_create: false,
        self_minted: false,
        direct: false,
        completed_version: None,
        completed_object_version_id: None,
        completed_mime_type: None,
    })
    .unwrap();
    assert!(
        purge(&f.db, Some(&f.root), &UnknownFiles::Delete)
            .unwrap_err()
            .to_string()
            .contains("recoverable bytes")
    );
    assert_eq!(std::fs::read(&payload).unwrap(), b"unsynced version");
    assert!(f.db.get_upload_resume("abandoned-keep-mine").unwrap().is_some());
    // User recovers their only copy outside the provider; retry may finish.
    let recovered = f.temp.path().join("recovered");
    std::fs::rename(&payload, &recovered).unwrap();
    purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert_eq!(std::fs::read(recovered).unwrap(), b"unsynced version");
    assert!(f.db.get_upload_resume("abandoned-keep-mine").unwrap().is_none());
}

// Registered roots are confined to a fresh temporary directory and revoked on drop.
struct RegisteredRoot(Fixture);
impl RegisteredRoot {
    fn new() -> Self {
        let f = Fixture::new();
        crate::windows_cf::register_test_sync_root(&f.root).unwrap();
        Self(f)
    }
}
impl Drop for RegisteredRoot {
    fn drop(&mut self) {
        crate::windows_cf::unregister_any_sync_root(&self.0.root).unwrap();
    }
}

#[test]
fn round6_uploaded_local_identity_matches_server_and_signs_out() {
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    let path = f.root.join("server-id");
    std::fs::write(&path, b"completed uploaded bytes").unwrap();
    crate::windows_cf::placeholders::convert_to_unsynced_placeholder(&path, "temporary-local-id").unwrap();
    f.track("server-id", ItemKind::File, FileStatus::Local);
    crate::windows_cf::placeholders::convert_to_in_sync_placeholder(&path, "server-id").unwrap();
    let result = purge(&f.db, Some(&f.root), &UnknownFiles::Delete);
    assert!(result.is_ok(), "completed local upload must sign out: {result:?}");
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

#[test]
fn round6_foreign_and_dirty_placeholders_keep_bytes() {
    for foreign in [true, false] {
        let registered = RegisteredRoot::new();
        let f = &registered.0;
        let path = f.root.join("server-id");
        std::fs::write(&path, b"must preserve bytes").unwrap();
        let identity = if foreign { "foreign-id" } else { "server-id" };
        crate::windows_cf::placeholders::convert_to_unsynced_placeholder(&path, identity).unwrap();
        f.track("server-id", ItemKind::File, FileStatus::Local);
        let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(if foreign { "Beebeeb expected" } else { "been sent" }),
            "{error}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"must preserve bytes");
        assert_eq!(f.db.list_files().unwrap().len(), 1);
    }
}

#[test]
fn round6_unregister_removes_empty_owned_hkcu_key() {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::*;
    use windows::core::HSTRING;
    let f = Fixture::new();
    let id = crate::windows_cf::shell_sync_root_id(&crate::identity::TEST, &f.root);
    let key = HSTRING::from(format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\SyncRootManager\\{id}"
    ));
    unsafe {
        let mut handle = HKEY::default();
        assert_eq!(
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &key,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_READ,
                None,
                &mut handle,
                None
            ),
            ERROR_SUCCESS
        );
        assert_eq!(RegCloseKey(handle), ERROR_SUCCESS);
        let result = crate::windows_cf::unregister_shell_sync_root(&crate::identity::TEST, &f.root);
        let remaining = RegOpenKeyExW(HKEY_CURRENT_USER, &key, 0, KEY_READ, &mut handle);
        if remaining == ERROR_SUCCESS {
            assert_eq!(RegCloseKey(handle), ERROR_SUCCESS);
        }
        // Test cleanup even when the baseline leaves the key behind.
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &key);
        assert!(result.is_ok(), "unregister: {result:?}");
        assert_eq!(remaining, ERROR_FILE_NOT_FOUND, "owned HKCU key must be absent");
    }
}

/// A finalization journal row: the upload `op` of the file at `target` became the server file `server_id`.
fn journal_finalization(
    f: &Fixture,
    op: &str,
    local_id: &str,
    server_id: &str,
    target: &str,
    payload: &std::path::Path,
) {
    f.db.put_upload_finalization(&crate::state_db::UploadFinalization {
        op_id: op.into(),
        local_file_id: local_id.into(),
        server_file_id: server_id.into(),
        target_path: target.into(),
        payload_path: payload.to_string_lossy().into_owned(),
        stamped: false,
        review: None,
    })
    .unwrap();
}

/// Tasks 2270 / 2280 changed this test's meaning (0.8.19 refused both cases with an error on every tick):
/// another file's placeholder is held for review and never stamped; bytes that are neither the payload
/// nor the agreed content get the server identity only, not in sync (F7c). Either way the bytes stay, and sign-out
/// still refuses to delete them.
#[test]
fn round6_upload_finalization_preserves_foreign_or_changed_bytes() {
    use crate::unknown_check::{OnDisk, PlatformView};
    for foreign in [false, true] {
        let registered = RegisteredRoot::new();
        let f = &registered.0;
        let path = f.root.join("server-id");
        let payload = f.temp.path().join("uploaded");
        std::fs::write(&path, b"new local edit").unwrap();
        std::fs::write(
            &payload,
            if foreign {
                b"new local edit".as_slice()
            } else {
                b"uploaded original".as_slice()
            },
        )
        .unwrap();
        crate::windows_cf::placeholders::convert_to_unsynced_placeholder(
            &path,
            if foreign { "foreign-id" } else { "local-id" },
        )
        .unwrap();
        f.track("server-id", ItemKind::File, FileStatus::Local);
        journal_finalization(f, "op", "local-id", "server-id", "server-id", &payload);
        crate::windows_cf::upload_finalization::retry(&f.db, &f.root);
        let identity = if foreign { "foreign-id" } else { "server-id" };
        assert_eq!(
            crate::windows_cf::placeholders::platform_view(&path),
            PlatformView::Placeholder {
                on_disk: OnDisk::Wholly,
                in_sync: false,
                identity: Some(identity.into())
            },
            "foreign={foreign}"
        );
        let reviews: Vec<_> =
            f.db.upload_finalizations()
                .unwrap()
                .into_iter()
                .map(|row| row.review)
                .collect();
        assert_eq!(
            reviews,
            if foreign {
                vec![Some("other_file".to_string())]
            } else {
                vec![]
            },
            "foreign={foreign}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new local edit");
        assert!(
            purge(&f.db, Some(&f.root), &UnknownFiles::Delete).is_err(),
            "foreign={foreign}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new local edit", "foreign={foreign}");
    }
}

#[test]
fn round6_verified_upload_finalization_updates_identity() {
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    let path = f.root.join("server-id");
    let payload = f.temp.path().join("uploaded");
    std::fs::write(&path, b"uploaded bytes").unwrap();
    std::fs::write(&payload, b"uploaded bytes").unwrap();
    crate::windows_cf::placeholders::convert_to_unsynced_placeholder(&path, "local-id").unwrap();
    f.track("server-id", ItemKind::File, FileStatus::Local);
    journal_finalization(f, "op", "local-id", "server-id", "server-id", &payload);
    purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert!(f.db.upload_finalizations().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
}

/// A row held for review no longer blocks sign-out (the person cannot
/// act on it), and sign-out forgets it once it goes ahead. A row still pending (its file is open in another program)
/// still blocks it, with today's message, until it finishes; a sign-out it refuses keeps the row in review too
///.
#[test]
fn signout_purges_review_rows_and_still_refuses_a_pending_one() {
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    // In review since an earlier tick of this start: its file moved before it was finalized (F1).
    journal_finalization(
        f,
        "review-op",
        "review-local",
        "review-server",
        "moved-away",
        &f.temp.path().join("review-payload"),
    );
    f.db.mark_upload_finalization_review("review-op", "moved", 1).unwrap();
    crate::windows_cf::upload_finalization::mark_review_retried(&f.root);
    // Pending: the uploaded file is open in another program.
    let path = f.root.join("server-id");
    let payload = f.temp.path().join("uploaded");
    std::fs::write(&path, b"uploaded bytes").unwrap();
    std::fs::write(&payload, b"uploaded bytes").unwrap();
    f.track("server-id", ItemKind::File, FileStatus::Local);
    journal_finalization(f, "pending-op", "local-id", "server-id", "server-id", &payload);
    let reader = std::fs::File::open(&path).unwrap();
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap_err();
    assert!(error.to_string().contains("still open in another app"), "{error:?}");
    let rows: Vec<_> =
        f.db.upload_finalizations()
            .unwrap()
            .into_iter()
            .map(|row| (row.op_id, row.review))
            .collect();
    assert_eq!(
        rows,
        vec![
            ("review-op".to_string(), Some("moved".to_string())),
            ("pending-op".to_string(), None)
        ],
        "a refused sign-out keeps both rows as they were"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"uploaded bytes");
    drop(reader);
    purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert!(f.db.upload_finalizations().unwrap().is_empty());
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
}

/// Task 2191 (D11, Decision (lead, 2026-10-26)): a file of unknown content is copied out of the
/// sync folder when the person chose "Keep copies", before the original goes.
#[test]
fn task_2191_sign_out_keeps_an_unknown_file_as_a_copy() {
    let f = Fixture::new();
    f.folder("docs");
    std::fs::write(f.root.join("docs").join("a.txt"), b"an edit 0.8.12 never sent").unwrap();
    f.track_unknown("docs/a.txt", ItemKind::File, FileStatus::Local);
    let dir = f.temp.path().join("Beebeeb kept files 2026-10-26 1200");
    let kept = purge(&f.db, Some(&f.root), &UnknownFiles::Keep { dir: dir.clone() }).unwrap();
    assert_eq!(
        kept,
        KeptAtSignOut {
            files: 1,
            dir: Some(dir.clone())
        }
    );
    assert_eq!(
        std::fs::read(dir.join("docs").join("a.txt")).unwrap(),
        b"an edit 0.8.12 never sent"
    );
    assert_eq!(
        std::fs::read_dir(&f.root).unwrap().count(),
        0,
        "the sync folder is emptied"
    );
}

/// Task 2191: "Delete them" deletes a file of unknown content with the rest, and keeps nothing.
#[test]
fn task_2191_sign_out_deletes_an_unknown_file_when_asked() {
    let f = Fixture::new();
    std::fs::write(f.root.join("a.txt"), b"an edit 0.8.12 never sent").unwrap();
    f.track_unknown("a.txt", ItemKind::File, FileStatus::Local);
    let kept = purge(&f.db, Some(&f.root), &UnknownFiles::Delete).unwrap();
    assert_eq!(kept, KeptAtSignOut::default());
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
}

/// A file of KNOWN content that is not a clean placeholder still refuses sign-out.
#[test]
fn task_2191_a_known_file_that_is_not_clean_still_refuses_sign_out() {
    let f = Fixture::new();
    std::fs::write(f.root.join("a.txt"), b"plain bytes").unwrap();
    f.track("a.txt", ItemKind::File, FileStatus::Local);
    assert!(purge(&f.db, Some(&f.root), &UnknownFiles::Delete).is_err());
    assert!(f.root.join("a.txt").exists(), "nothing deleted");
}

/// A sign-out that meets work it cannot keep says so in plain words and offers one
/// plain way forward. It never tells the person to unlock, to sync, to resolve anything, or to
/// deal with "failed changes": those are our internals, not their job.
#[test]
fn sign_out_sentence_never_names_internals() {
    let f = Fixture::new();
    std::fs::write(f.root.join("a.txt"), b"an edit that has not left").unwrap();
    f.track("a.txt", ItemKind::File, FileStatus::Uploading);
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Delete)
        .unwrap_err()
        .to_string();
    let lower = error.to_lowercase();
    for word in ["unlock", "sync", "resolve", "failed changes"] {
        assert!(
            !lower.contains(word),
            "sign-out sentence names an internal, {word:?}: {error}"
        );
    }
    assert!(
        error.contains("Move them out of the Beebeeb folder"),
        "exactly one plain alternative: {error}"
    );
}

/// Unsent work the person cannot settle is kept, named, and never deleted; the
/// sign-out itself goes ahead. No homework, no internals.
#[test]
fn sign_out_keeps_unsent_files_and_names_their_folder() {
    let f = Fixture::new();
    std::fs::write(f.root.join("a.txt"), b"an edit that has not left").unwrap();
    f.track("a.txt", ItemKind::File, FileStatus::Uploading);
    let dir = f.temp.path().join("Beebeeb kept files 2026-11-09 2310");
    let kept = purge(&f.db, Some(&f.root), &UnknownFiles::Keep { dir: dir.clone() }).unwrap();
    assert_eq!(
        kept,
        KeptAtSignOut {
            files: 1,
            dir: Some(dir.clone())
        }
    );
    assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"an edit that has not left");
    assert_eq!(
        std::fs::read_dir(&f.root).unwrap().count(),
        0,
        "the sync folder is emptied"
    );
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

/// When a pending file cannot be copied, the sign-out stops with a plain sentence
/// about space, and every byte stays where it was.
#[test]
fn sign_out_stops_plainly_when_it_cannot_keep_a_pending_file() {
    let f = Fixture::new();
    std::fs::write(f.root.join("a.txt"), b"an edit that has not left").unwrap();
    f.track("a.txt", ItemKind::File, FileStatus::Uploading);
    // A file where the folder should be: the copy cannot be made.
    let dir = f.temp.path().join("occupied");
    std::fs::write(&dir, b"not a folder").unwrap();
    let error = purge(&f.db, Some(&f.root), &UnknownFiles::Keep { dir })
        .unwrap_err()
        .to_string();
    let lower = error.to_lowercase();
    for word in ["unlock", "sync", "resolve", "queue"] {
        assert!(
            !lower.contains(word),
            "copy failure names an internal, {word:?}: {error}"
        );
    }
    assert!(error.contains("space"), "says what to do about it: {error}");
    assert_eq!(
        std::fs::read(f.root.join("a.txt")).unwrap(),
        b"an edit that has not left"
    );
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

// ---- w28: an account switch's purge never deletes a file the engine does not know is synced and unchanged ----

/// The purge an account switch runs: the real port, as the engine calls it.
fn switch_purge(f: &Fixture, unasked: &[&str]) -> Result<(), String> {
    use crate::sync_root_port::SyncRootPort;
    let unasked: Vec<String> = unasked.iter().map(|path| path.to_string()).collect();
    crate::sync_root_port::OsSyncRoots::new(&crate::identity::TEST).remove_synced_items(&f.db, &f.root, &unasked)
}

/// w28 (the window w27 left): the engine was told nothing is at the path of a file of unknown content, then a person
/// made a file there. The switch's purge refuses and deletes nothing; the file keeps every byte; no row is cleared.
#[test]
fn w28_switch_purge_keeps_a_file_made_at_a_path_that_was_empty_when_checked() {
    let f = Fixture::new();
    f.folder("Plans");
    f.track_unknown("Budget.docx", ItemKind::File, FileStatus::Local);
    std::fs::write(f.root.join("Budget.docx"), b"typed while the account switched").unwrap();

    assert!(switch_purge(&f, &["Budget.docx"]).is_err());

    assert_eq!(
        std::fs::read(f.root.join("Budget.docx")).unwrap(),
        b"typed while the account switched"
    );
    assert!(f.root.join("Plans").is_dir(), "nothing else was removed either");
    assert_eq!(f.db.list_files().unwrap().len(), 2, "no row was cleared");
}

/// The same, with the engine's list naming the path: an item the engine did not know (here a folder that is
/// otherwise a synced plain one) at a path it was told was empty is never removed.
#[test]
fn w28_switch_purge_refuses_any_item_at_a_path_the_engine_was_told_was_empty() {
    let f = Fixture::new();
    f.folder("Plans");
    assert!(switch_purge(&f, &["Plans"]).is_err());
    assert!(f.root.join("Plans").is_dir());
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

/// With nothing at those paths the purge still does its work: the synced items go, the rows are cleared.
#[test]
fn w28_switch_purge_still_removes_synced_items_when_nothing_unexpected_is_there() {
    let f = Fixture::new();
    f.folder("Plans");
    f.track_unknown("Budget.docx", ItemKind::File, FileStatus::Local);
    switch_purge(&f, &["Budget.docx"]).unwrap();
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

/// A file made in a synced folder (a path no row has) after the check: refused too, nothing deleted.
#[test]
fn w28_switch_purge_keeps_a_file_made_in_a_synced_folder() {
    let f = Fixture::new();
    f.folder("Plans");
    std::fs::write(f.root.join("Plans").join("late.txt"), b"made during the switch").unwrap();
    assert!(switch_purge(&f, &[]).is_err());
    assert_eq!(std::fs::read(f.root.join("Plans").join("late.txt")).unwrap(), b"made during the switch");
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

// ---- w29: a file of unknown content that is only a placeholder (nothing fetched) is a synced item, not unsent work ----

/// the Windows test machine (a CLI-replaced file never opened here kept every switch out, "guarded file" 5/5): a REAL cloud placeholder
/// with nothing on disk holds no bytes; the real port says so and the switch's purge removes it with its row.
#[test]
fn w29_an_unfetched_placeholder_of_unknown_content_holds_nothing_and_the_switch_removes_it() {
    use crate::sync_root_port::SyncRootPort;
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    assert!(crate::windows_cf::placeholders::create_placeholder(&f.root, "Old.docx", "Old.docx", 4096, 1_700_000_000, false).unwrap());
    f.track_unknown("Old.docx", ItemKind::File, FileStatus::CloudOnly);
    let os = crate::sync_root_port::OsSyncRoots::new(&crate::identity::TEST);

    assert!(!os.may_hold_bytes(&f.root, "/Old.docx"), "a placeholder with nothing on disk holds nothing");
    switch_purge(f, &[]).unwrap();

    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}

/// The same row with bytes on disk may be a person's: the real port says it may hold bytes, and a purge that is asked
/// anyway refuses, deleting nothing.
#[test]
fn w29_a_placeholder_of_unknown_content_with_bytes_on_disk_is_never_removed() {
    use crate::sync_root_port::SyncRootPort;
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    let path = f.root.join("Budget.docx");
    std::fs::write(&path, b"typed by A, not sent").unwrap();
    crate::windows_cf::placeholders::convert_to_unsynced_placeholder(&path, "Budget.docx").unwrap();
    crate::windows_cf::placeholders::convert_to_in_sync_placeholder(&path, "Budget.docx").unwrap();
    f.track_unknown("Budget.docx", ItemKind::File, FileStatus::Local);
    let os = crate::sync_root_port::OsSyncRoots::new(&crate::identity::TEST);

    assert!(os.may_hold_bytes(&f.root, "/Budget.docx"));
    assert!(switch_purge(f, &[]).is_err());

    assert_eq!(std::fs::read(&path).unwrap(), b"typed by A, not sent");
    assert_eq!(f.db.list_files().unwrap().len(), 1);
}

/// A plain file (no placeholder at all) at the path may hold anything: it is never removed.
#[test]
fn w29_a_plain_file_at_a_path_of_unknown_content_is_never_removed() {
    use crate::sync_root_port::SyncRootPort;
    let f = Fixture::new();
    f.track_unknown("Plain.docx", ItemKind::File, FileStatus::Local);
    std::fs::write(f.root.join("Plain.docx"), b"").unwrap();
    let os = crate::sync_root_port::OsSyncRoots::new(&crate::identity::TEST);

    assert!(os.may_hold_bytes(&f.root, "/Plain.docx"));
    assert!(switch_purge(&f, &[]).is_err());
    assert!(f.root.join("Plain.docx").exists());
}

// ---- RC3-1 (the Windows test machine, rc3/f1): the switch's purge after a person's leftover file was taken out of a synced folder ----

/// A synced folder placeholder with a synced file in it; a person made a new file in that folder (the engine made it
/// a placeholder that is not in sync when it queued the upload), and "Keep them aside" took it out again. The folder
/// holds exactly what the database lists, so the switch's purge removes it.
#[test]
fn rc3_switch_purge_removes_a_synced_folder_a_leftover_file_was_taken_out_of() {
    let registered = RegisteredRoot::new();
    let f = &registered.0;
    use crate::windows_cf::placeholders::{convert_to_unsynced_placeholder, create_placeholder};
    assert!(create_placeholder(&f.root, "Folder", "Folder", 0, 1_700_000_000, true).unwrap());
    f.track("Folder", ItemKind::Folder, FileStatus::Local);
    assert!(create_placeholder(&f.root.join("Folder"), "Folder/own.txt", "own.txt", 4096, 1_700_000_000, false).unwrap());
    f.track("Folder/own.txt", ItemKind::File, FileStatus::CloudOnly);
    let leftover = f.root.join("Folder").join("leftover.txt");
    std::fs::write(&leftover, b"made while sync was paused").unwrap();
    convert_to_unsynced_placeholder(&leftover, "local-leftover").unwrap();
    std::fs::remove_file(&leftover).unwrap();

    let removed = switch_purge(f, &["Folder/leftover.txt"]);

    assert!(
        removed.is_ok(),
        "the folder in sync before the leftover: {:?}, after: {:?}",
        Some(true),
        crate::windows_cf::placeholders::placeholder_in_sync(&f.root.join("Folder"))
    );
    assert_eq!(std::fs::read_dir(&f.root).unwrap().count(), 0);
    assert_eq!(f.db.list_files().unwrap().len(), 0);
}
