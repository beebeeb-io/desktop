//! Drive-complete win-04, the Windows-native half on a QA sync root (a child of the LD-0105 rungs: their QA root and
//! census are reused): the copy in the sync folder takes a save made in the app, a fetch of it is served that save
//! from this PC, and a save that is gone gives the place back. Bytes that are a change are never touched.

use super::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::engine_bridge::{SyncFolderContent, sha256_hex, sync_folder_content};
use crate::state_db::{FileStatus, PlaceWrite, StateDb};
use crate::windows_cf::callbacks::rest_ranges;
use crate::windows_cf::own_save::{self, Bound, Reverted, Served, Verified};
use crate::windows_cf::poison::{self, Emptied, SweepKind};
use crate::windows_cf::stale_copy::{self, Refreshed};

/// The database and root the QA provider's fetch answers from. One test at a time uses it ([`OWN_SAVE_SERIAL`]).
static OWN_SAVE: Mutex<Option<(std::sync::Arc<StateDb>, PathBuf)>> = Mutex::new(None);

/// The tests of this file share the statics the QA provider's fetch reads: one at a time.
static OWN_SAVE_SERIAL: Mutex<()> = Mutex::new(());

/// The QA provider's "server": what a placeholder that carries no save is fetched from, per file id, when the size
/// asked is its size (production fails a fetch whose length does not match).
static OWN_SAVE_SERVER: Mutex<Option<HashMap<String, Vec<u8>>>> = Mutex::new(None);

/// Set: the next fetch of a placeholder that carries a save stores the save with its last [`BROKEN_TAIL`] bytes as
/// zeros, through the same transfer calls: what the platform did to a smaller save before the fix.
static OWN_SAVE_BREAKS: AtomicBool = AtomicBool::new(false);

const BROKEN_TAIL: usize = 1141;

/// `bytes`, whole, into the placeholder of the request `r`: the required range first, then the rest (as production).
///
/// SAFETY: `r` holds the keys of a live request.
unsafe fn own_save_send(r: &Request, bytes: &[u8]) -> bool {
    // SAFETY (both): the caller's contract; `bytes` outlives every call.
    if unsafe { transfer_range(r.connection, r.transfer, r.request, bytes, || false, r.offset, r.length) }.is_err() {
        unsafe { fail_transfer(r.connection, r.transfer, r.request, r.offset, r.length) };
        return false;
    }
    rest_ranges(r.offset, r.length, bytes.len() as i64)
        .into_iter()
        .flatten()
        .all(|(offset, length)| {
            // SAFETY: the caller's contract.
            unsafe { transfer_range(r.connection, r.transfer, r.request, bytes, || false, offset, length) }.is_ok()
        })
}

/// The QA provider's fetch: production's first question (`own_save::serve_record`). A placeholder with no record of a
/// save is refused: there is no server here, so bytes can only come from a save's staged copy.
unsafe extern "system" fn own_save_fetch(info: *const CF_CALLBACK_INFO, params: *const CF_CALLBACK_PARAMETERS) {
    if info.is_null() || params.is_null() {
        return;
    }
    // SAFETY: valid for the duration of the callback.
    let r = unsafe { request_of(info, params) };
    // SAFETY: the identity is valid for the duration of the callback.
    let identity =
        unsafe { std::slice::from_raw_parts((*info).FileIdentity as *const u8, (*info).FileIdentityLength as usize) };
    let file_id = String::from_utf8_lossy(identity).into_owned();
    let fetch = own_save::Fetch {
        connection_key: r.connection,
        transfer_key: r.transfer,
        request_key: r.request,
        required_offset: r.offset,
        required_length: r.length,
        file_size: r.file_size,
    };
    let Some((db, root)) = OWN_SAVE.lock().unwrap().clone() else {
        // SAFETY: the keys of this live request.
        unsafe { fail_transfer(r.connection, r.transfer, r.request, r.offset, r.length) };
        return;
    };
    if let Ok(Some(place)) = db.place_write(&file_id)
        && OWN_SAVE_BREAKS.swap(false, Ordering::SeqCst)
    {
        let mut bytes = std::fs::read(&place.payload_path).unwrap();
        let from = bytes.len().saturating_sub(BROKEN_TAIL);
        bytes[from..].fill(0);
        // SAFETY: the keys of this live request.
        if unsafe { own_save_send(&r, &bytes) }
            && let Ok(Some(row)) = db.get_file(&file_id)
        {
            own_save::settle_served(&db, &file_id, &place, &root.join(&row.path));
        }
        return;
    }
    // SAFETY: the keys of this live request.
    match unsafe { own_save::serve_record(&db, &file_id, fetch, || false, None) } {
        Served::NoRecord => {
            let held = OWN_SAVE_SERVER
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|held| held.get(&file_id).cloned());
            match held {
                // SAFETY: the keys of this live request.
                Some(bytes) if bytes.len() as i64 == r.file_size => unsafe {
                    own_save_send(&r, &bytes);
                },
                // SAFETY: the keys of this live request.
                _ => unsafe { fail_transfer(r.connection, r.transfer, r.request, r.offset, r.length) },
            }
        }
        Served::Sent { whole: true, place } => {
            if let Ok(Some(row)) = db.get_file(&file_id) {
                own_save::settle_served(&db, &file_id, &place, &root.join(&row.path));
            }
        }
        Served::Failed | Served::Sent { whole: false, .. } => {}
    }
}

const SAVED_AT: i64 = 1_700_000_900;

/// A whole, in-sync placeholder `name` holding `old` (FileIdentity `id`), kept when `pinned`, and its row as an
/// accepted save leaves it: `uploading`, agreed at version 1 with `old`, the save's size and time on it.
fn own_save_place(qa: &QaRoot, db: &StateDb, id: &str, name: &str, old: &[u8], saved_len: usize, pinned: bool) {
    let path = qa.path(name);
    std::fs::write(&path, old).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, id).unwrap();
    if pinned {
        placeholders::set_pin_state(&path, true, false).unwrap();
    }
    db.test_execute(&format!(
        "INSERT INTO files (file_id, path, status, item_kind, size_bytes, modified_at, current_version,
                            local_base_version, local_hash, fetched_min_version, pin_state)
         VALUES ('{id}', '{name}', 'uploading', 'file', {saved_len}, {SAVED_AT}, 1, 1, '{}', 0, '{}')",
        crate::engine_bridge::sha256_hex(old),
        if pinned { "pinned" } else { "inherit" }
    ))
    .unwrap();
}

/// A save of `id` staged in `staging` and queued as `op-<write>`: its record for the place.
fn own_save_queued(db: &StateDb, staging: &Path, id: &str, write_id: &str, saved: &[u8]) -> PlaceWrite {
    let payload = staging.join(write_id);
    std::fs::write(&payload, saved).unwrap();
    let payload_path = payload.to_string_lossy().into_owned();
    db.test_execute(&format!(
        "INSERT INTO operation_queue (op_id, kind, file_id, write_id, payload_path)
         VALUES ('op-{write_id}', 'upload_version', '{id}', '{write_id}', '{payload_path}')"
    ))
    .unwrap();
    db.test_execute(&format!(
        "UPDATE files SET size_bytes = {} WHERE file_id = '{id}'",
        saved.len()
    ))
    .unwrap();
    PlaceWrite {
        file_id: id.into(),
        write_id: write_id.into(),
        hash: crate::engine_bridge::sha256_hex(saved),
        payload_path,
        size_bytes: saved.len() as i64,
        modified_at: SAVED_AT,
    }
}

/// Fetch `path` (the provider's own call) and wait until the callback has marked what it served.
fn own_save_fetched(path: &Path) -> (Vec<u8>, (OnDisk, bool, bool)) {
    placeholders::hydrate_placeholder(path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while census_of(path).1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    (std::fs::read(path).unwrap(), census_of(path))
}

/// Win-04 (F1, R4): right after a save is accepted its place is emptied under one exclusive handle and given the
/// save's size and time, the row records the save, and a fetch of the place is served the save's staged copy (no
/// server), marked NOT in sync. This PC's previous unsent save in the place gives way to the next one. Bytes that
/// are a change are never touched, nor a place open elsewhere, nor the place of a save that is no longer queued.
/// A save that left the queue without landing gives the place back at the row's size; a change on top of it stays.
#[test]
fn own_save_native_the_place_takes_a_save_and_is_served_it_from_this_pc() {
    let _serial = OWN_SAVE_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let mut qa = QaRoot::new(crate::windows_cf::HYDRATION_POLICY);
    qa.connect(own_save_fetch); // this process is the connected provider: only it may set IN_SYNC
    let state = tempfile::tempdir().unwrap();
    let db = std::sync::Arc::new(StateDb::open(state.path().join("state.db")).unwrap());
    *OWN_SAVE.lock().unwrap() = Some((db.clone(), qa.root.clone()));
    let staging = tempfile::tempdir().unwrap();
    let old = b"version one";
    let saved = b"the first save made in the app";
    let saved_again = b"the second save, made before the first was sent";

    // The place takes the save: empty, the save's size and time, in sync (it stands for bytes this PC holds).
    own_save_place(&qa, &db, "qa-own", "own.txt", old, saved.len(), false);
    let first = own_save_queued(&db, staging.path(), "qa-own", "w1", saved);
    let path = qa.path("own.txt");
    assert_eq!(own_save::bind(&db, &first, "op-w1", &path), Bound::Taken { fetch: true });
    assert_eq!(census_of(&path), (OnDisk::Nothing, true, false), "emptied, in sync");
    let meta = std::fs::metadata(&path).unwrap();
    assert_eq!(meta.len(), saved.len() as u64, "the save's size");
    assert_eq!(
        meta.modified().unwrap(),
        std::time::UNIX_EPOCH + Duration::from_secs(SAVED_AT as u64),
        "the save's time"
    );
    assert_eq!(db.place_write("qa-own").unwrap(), Some(first.clone()));
    // A fetch is served the save from this PC, and what it brought is not in sync: the server does not hold it.
    let (bytes, census) = own_save_fetched(&path);
    assert_eq!(bytes, saved);
    assert_eq!(census, (OnDisk::Wholly, false, false), "the save's bytes, waiting to be sent");

    // The next save, before the first was sent: this PC's previous save in the place gives way to it.
    let second = own_save_queued(&db, staging.path(), "qa-own", "w2", saved_again);
    assert_eq!(own_save::bind(&db, &second, "op-w2", &path), Bound::Taken { fetch: true });
    assert_eq!(db.place_write("qa-own").unwrap(), Some(second.clone()));
    assert_eq!(own_save_fetched(&path).0, saved_again);

    // A kept file keeps its pin.
    own_save_place(&qa, &db, "qa-own-kept", "own-kept.txt", old, saved.len(), true);
    let kept = own_save_queued(&db, staging.path(), "qa-own-kept", "w3", saved);
    let kept_path = qa.path("own-kept.txt");
    assert_eq!(own_save::bind(&db, &kept, "op-w3", &kept_path), Bound::Taken { fetch: true });
    let (bytes, census) = own_save_fetched(&kept_path);
    assert_eq!((bytes.as_slice(), census.2), (saved.as_slice(), true), "the save's bytes, still kept");

    // A change made in the folder is never touched, and nothing is recorded for it.
    own_save_place(&qa, &db, "qa-own-changed", "own-changed.txt", old, saved.len(), false);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(qa.path("own-changed.txt"), b"an edit made here").unwrap();
    let changed = own_save_queued(&db, staging.path(), "qa-own-changed", "w4", saved);
    assert_eq!(
        own_save::bind(&db, &changed, "op-w4", &qa.path("own-changed.txt")),
        Bound::Changed
    );
    assert_eq!(std::fs::read(qa.path("own-changed.txt")).unwrap(), b"an edit made here");
    assert_eq!(db.place_write("qa-own-changed").unwrap(), None);

    // Open in another program: left as it is.
    own_save_place(&qa, &db, "qa-own-open", "own-open.txt", old, saved.len(), false);
    let busy = own_save_queued(&db, staging.path(), "qa-own-open", "w5", saved);
    let open = std::fs::File::open(qa.path("own-open.txt")).unwrap();
    assert_eq!(
        own_save::bind(&db, &busy, "op-w5", &qa.path("own-open.txt")),
        Bound::Later("in_use")
    );
    drop(open);
    assert_eq!(census_of(&qa.path("own-open.txt")), (OnDisk::Wholly, true, false));

    // A save that is no longer queued (it landed, or was dropped) takes nothing.
    own_save_place(&qa, &db, "qa-own-gone", "own-gone.txt", old, saved.len(), false);
    let gone = own_save_queued(&db, staging.path(), "qa-own-gone", "w6", saved);
    db.test_execute("DELETE FROM operation_queue WHERE op_id = 'op-w6'").unwrap();
    assert_eq!(
        own_save::bind(&db, &gone, "op-w6", &qa.path("own-gone.txt")),
        Bound::Later("not_queued")
    );
    assert_eq!(std::fs::read(qa.path("own-gone.txt")).unwrap(), old);
    assert_eq!(db.place_write("qa-own-gone").unwrap(), None);

    // A save that left the queue without landing: its place goes back to the row's size, and the row reads cloud-only.
    db.test_execute("DELETE FROM operation_queue WHERE file_id IN ('qa-own', 'qa-own-kept')")
        .unwrap();
    db.test_execute(&format!(
        "UPDATE files SET status = 'local', size_bytes = {}, modified_at = 1700000500
         WHERE file_id IN ('qa-own', 'qa-own-kept')",
        old.len()
    ))
    .unwrap();
    // A change made on top of the kept file's save stays, and only its record goes.
    std::fs::write(&kept_path, b"typed over the save in the folder").unwrap();
    let dead = db.list_dead_place_writes().unwrap();
    assert_eq!(
        dead.iter().map(|dead| dead.write.file_id.as_str()).collect::<Vec<_>>(),
        vec!["qa-own", "qa-own-kept"]
    );
    assert_eq!(own_save::revert(&db, &dead[0], &path), Reverted::Emptied { kept: false });
    assert_eq!(census_of(&path), (OnDisk::Nothing, true, false), "emptied, in sync");
    assert_eq!(std::fs::metadata(&path).unwrap().len(), old.len() as u64, "the row's size");
    assert_eq!(db.place_write("qa-own").unwrap(), None);
    assert_eq!(db.get_file("qa-own").unwrap().unwrap().status, FileStatus::CloudOnly);
    assert_eq!(own_save::revert(&db, &dead[1], &kept_path), Reverted::Forgotten("changed"));
    assert_eq!(std::fs::read(&kept_path).unwrap(), b"typed over the save in the folder");
    assert_eq!(db.place_write("qa-own-kept").unwrap(), None);
    *OWN_SAVE.lock().unwrap() = None;
}

/// S5: a save the server refused as stale stays queued (parked), so the tick's sweep leaves its bytes in the sync
/// folder. Only once no upload carries the save does the place go back.
#[test]
fn own_save_native_a_parked_save_keeps_its_bytes_in_the_sync_folder() {
    let _serial = OWN_SAVE_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let mut qa = QaRoot::new(crate::windows_cf::HYDRATION_POLICY);
    qa.connect(own_save_fetch);
    let state = tempfile::tempdir().unwrap();
    let db = std::sync::Arc::new(StateDb::open(state.path().join("state.db")).unwrap());
    *OWN_SAVE.lock().unwrap() = Some((db.clone(), qa.root.clone()));
    let staging = tempfile::tempdir().unwrap();
    let old = b"version one";
    let saved = b"a save made in the app, refused by the server";
    own_save_place(&qa, &db, "qa-parked", "parked.txt", old, saved.len(), false);
    let write = own_save_queued(&db, staging.path(), "qa-parked", "w1", saved);
    let path = qa.path("parked.txt");
    assert_eq!(own_save::bind(&db, &write, "op-w1", &path), Bound::Taken { fetch: true });
    assert_eq!(own_save_fetched(&path).0, saved);

    db.test_execute(
        "UPDATE operation_queue SET attempts = max_attempts, last_error = 'stale_base',
                last_error_class = 'stale_base' WHERE op_id = 'op-w1'",
    )
    .unwrap();
    db.test_execute("UPDATE files SET current_version = 2, status = 'error' WHERE file_id = 'qa-parked'")
        .unwrap();
    assert!(db.list_dead_place_writes().unwrap().is_empty(), "the parked upload carries the save");
    assert!(own_save::sweep(&db, &qa.root).is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), saved, "the bytes stay");

    // The control: with no upload carrying it, the same sweep does put the place back.
    db.test_execute("DELETE FROM operation_queue WHERE op_id = 'op-w1'").unwrap();
    own_save::sweep(&db, &qa.root);
    assert_eq!(census_of(&path).0, OnDisk::Nothing);
    *OWN_SAVE.lock().unwrap() = None;
}

// The data loss of 2026-12-17 (`board/evidence/drive-complete/win/a-docx/dataloss/` in the workspace).

/// `len` bytes with no zero among them, different for every `salt`.
fn own_save_fill(len: usize, salt: u32) -> Vec<u8> {
    (0..len)
        .map(|i| {
            ((i as u32)
                .wrapping_mul(2_654_435_761)
                .wrapping_add(salt.wrapping_mul(40_503)))
            .to_le_bytes()[1]
                | 1
        })
        .collect()
}

/// How `got` differs from `want`, without a byte of either.
fn own_save_differs(got: &[u8], want: &[u8]) -> String {
    format!(
        "{} of {} bytes, the first difference at {:?}, {} zero bytes at the end",
        got.len(),
        want.len(),
        got.iter().zip(want).position(|(a, b)| a != b),
        got.iter().rev().take_while(|byte| **byte == 0).count()
    )
}

/// The save `write_id` of `id` landed as version 2: its op and its record are gone, and the row's agreed content is
/// the save (the landing takes a place that carried the save for the save's bytes).
fn own_save_landed(db: &StateDb, id: &str, write_id: &str, saved: &[u8]) {
    db.test_execute(&format!("DELETE FROM operation_queue WHERE op_id = 'op-{write_id}'"))
        .unwrap();
    assert!(db.forget_place_write(id, write_id).unwrap());
    db.test_execute(&format!(
        "UPDATE files SET status = 'local', current_version = 2, local_base_version = 2, local_hash = '{}'
         WHERE file_id = '{id}'",
        sha256_hex(saved)
    ))
    .unwrap();
}

struct OwnSaveQa {
    qa: QaRoot,
    db: std::sync::Arc<StateDb>,
    staging: tempfile::TempDir,
    _state: tempfile::TempDir,
    _serial: std::sync::MutexGuard<'static, ()>,
}

impl OwnSaveQa {
    fn new() -> Self {
        let serial = OWN_SAVE_SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        let mut qa = QaRoot::new(crate::windows_cf::HYDRATION_POLICY);
        qa.connect(own_save_fetch);
        let state = tempfile::tempdir().unwrap();
        let db = std::sync::Arc::new(StateDb::open(state.path().join("state.db")).unwrap());
        *OWN_SAVE.lock().unwrap() = Some((db.clone(), qa.root.clone()));
        *OWN_SAVE_SERVER.lock().unwrap() = Some(HashMap::new());
        OWN_SAVE_BREAKS.store(false, Ordering::SeqCst);
        OwnSaveQa {
            qa,
            db,
            staging: tempfile::tempdir().unwrap(),
            _state: state,
            _serial: serial,
        }
    }

    /// The server holds `bytes` for `id` from now on.
    fn serve(&self, id: &str, bytes: &[u8]) {
        OWN_SAVE_SERVER
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .insert(id.to_string(), bytes.to_vec());
    }

    /// A copy `name` holding `old`, and the save `saved` of it queued as `write_id` and bound to its place.
    fn bound(&self, id: &str, name: &str, old: &[u8], write_id: &str, saved: &[u8]) -> (PathBuf, Bound) {
        own_save_place(&self.qa, &self.db, id, name, old, saved.len(), false);
        let write = own_save_queued(&self.db, self.staging.path(), id, write_id, saved);
        let path = self.qa.path(name);
        let bound = own_save::bind(&self.db, &write, &format!("op-{write_id}"), &path);
        (path, bound)
    }

    /// As [`Self::bound`], the older copy put there by the server's fetch (a placeholder that never held bytes,
    /// fetched whole) instead of written by a program and converted.
    fn bound_fetched(&self, id: &str, name: &str, old: &[u8], write_id: &str, saved: &[u8]) -> (PathBuf, Bound) {
        assert!(placeholders::create_placeholder(&self.qa.root, id, name, old.len() as i64, SAVED_AT, false).unwrap());
        let path = self.qa.path(name);
        self.db
            .test_execute(&format!(
                "INSERT INTO files (file_id, path, status, item_kind, size_bytes, modified_at, current_version,
                                    local_base_version, local_hash, fetched_min_version, pin_state)
                 VALUES ('{id}', '{name}', 'uploading', 'file', {}, {SAVED_AT}, 1, 1, '{}', 0, 'inherit')",
                saved.len(),
                sha256_hex(old)
            ))
            .unwrap();
        self.serve(id, old);
        placeholders::hydrate_placeholder(&path).unwrap();
        assert_eq!(
            wait_census(&path, OnDisk::Wholly).0,
            OnDisk::Wholly,
            "{name}: fetched whole"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            old,
            "{name}: the older version before the save"
        );
        let write = own_save_queued(&self.db, self.staging.path(), id, write_id, saved);
        let bound = own_save::bind(&self.db, &write, &format!("op-{write_id}"), &path);
        (path, bound)
    }

    fn judge(&self, id: &str, path: &Path) -> SyncFolderContent {
        sync_folder_content(&self.db, id, path, placeholders::placeholder_in_sync(path)).unwrap()
    }
}

impl Drop for OwnSaveQa {
    fn drop(&mut self) {
        *OWN_SAVE.lock().unwrap() = None;
        *OWN_SAVE_SERVER.lock().unwrap() = None;
        OWN_SAVE_BREAKS.store(false, Ordering::SeqCst);
    }
}

/// The cause of the data loss: a placeholder that held bytes, emptied and THEN given a smaller size, stored the last
/// 4 KiB page of its next fetch as zeros while every transfer succeeded (17611 to 17525 bytes on 2026-12-17: 1141
/// zero bytes, and the copy was no .docx any more). The size now goes in with the dehydrate flag
/// (`placeholders::set_emptied_metadata`). The probe's 26 cases (`dataloss/probe-2-native.txt` in the workspace):
/// its 13 size pairs, each from a copy a program wrote and from one the server's fetch put there, now through the
/// production step. On 0a4615384 (dehydrate, then the size alone) every pair whose save is smaller than the copy
/// before it, and no multiple of 4096, came back broken from both origins; the rest were whole then too.
#[test]
fn own_save_native_a_save_of_any_size_is_placed_whole() {
    let t = OwnSaveQa::new();
    let pairs = [
        (17_611, 17_525), // the incident's own sizes
        (17_502, 17_509),
        (30_000, 17_525),
        (47, 11),
        (20_480, 17_525),
        (17_611, 16_384),
        (17_525, 30_000),
        (17_525, 17_525),
        (17_526, 17_525),
        (17_611, 16_896),
        (5, 4_097),
        (9_000_000, 17_525),
        (17_525, 9_000_000),
    ];
    let mut broken = Vec::new();
    for (pair, (old_len, saved_len)) in pairs.into_iter().enumerate() {
        for fetched in [false, true] {
            let n = 2 * pair + usize::from(fetched);
            let origin = if fetched { "fetched" } else { "written" };
            let (id, name, write_id) = (format!("qa-size-{n}"), format!("size-{n}.docx"), format!("ws{n}"));
            let (old, saved) = (
                own_save_fill(old_len, n as u32),
                own_save_fill(saved_len, 100 + n as u32),
            );
            let (path, bound) = if fetched {
                t.bound_fetched(&id, &name, &old, &write_id, &saved)
            } else {
                t.bound(&id, &name, &old, &write_id, &saved)
            };
            assert_eq!(bound, Bound::Taken { fetch: true }, "{origin} {old_len} to {saved_len}");
            let (bytes, census) = own_save_fetched(&path);
            if bytes != saved || census.0 != OnDisk::Wholly {
                broken.push(format!(
                    "{origin} {old_len} to {saved_len}: {}",
                    own_save_differs(&bytes, &saved)
                ));
                continue;
            }
            // What the engine placed it reads back: the save, whole, under the key it left on the placeholder (its
            // own fetch moved neither the size nor the write time). The record goes.
            assert_eq!(
                own_save::verify(&t.db, &id, &path),
                Verified::Whole,
                "{origin} {old_len} to {saved_len}"
            );
            assert_eq!(t.db.own_placement(&id).unwrap(), None);
        }
    }

    // One copy, save after save: each next save meets bytes this PC served into the place (never a converted file).
    let mut held = own_save_fill(30_000, 50);
    own_save_place(&t.qa, &t.db, "qa-chain", "chain.docx", &held, held.len(), false);
    let path = t.qa.path("chain.docx");
    for (n, saved_len) in [17_611usize, 17_525, 11, 9_000, 4_097, 4_095].into_iter().enumerate() {
        let saved = own_save_fill(saved_len, 60 + n as u32);
        let write = own_save_queued(&t.db, t.staging.path(), "qa-chain", &format!("wc{n}"), &saved);
        assert_eq!(
            own_save::bind(&t.db, &write, &format!("op-wc{n}"), &path),
            Bound::Taken { fetch: true },
            "{} to {saved_len}",
            held.len()
        );
        let (bytes, _) = own_save_fetched(&path);
        if bytes != saved {
            broken.push(format!(
                "chain {} to {saved_len}: {}",
                held.len(),
                own_save_differs(&bytes, &saved)
            ));
        }
        held = saved;
    }

    // A copy that was freed long before the save (it holds nothing): its size goes in the same way.
    let (old, saved) = (own_save_fill(17_611, 70), own_save_fill(17_525, 71));
    own_save_place(
        &t.qa,
        &t.db,
        "qa-freed-save",
        "freed-save.docx",
        &old,
        saved.len(),
        false,
    );
    let path = t.qa.path("freed-save.docx");
    assert!(placeholders::dehydrate_placeholder(&path).unwrap() > 0);
    let write = own_save_queued(&t.db, t.staging.path(), "qa-freed-save", "wf", &saved);
    assert_eq!(
        own_save::bind(&t.db, &write, "op-wf", &path),
        Bound::Taken { fetch: false }
    );
    let (bytes, _) = own_save_fetched(&path);
    if bytes != saved {
        broken.push(format!(
            "freed, then 17611 to 17525: {}",
            own_save_differs(&bytes, &saved)
        ));
    }
    assert!(broken.is_empty(), "saves that were not placed whole: {broken:#?}");
}

/// The guard: whatever stores a save wrongly in its place, those bytes are the engine's own and never the person's
/// change. Here the QA provider's fetch stores the save with a zero tail, as the platform did. On 0a4615384 the
/// agreed-content rule answered `Changed` for those bytes and the watcher sent them (version 74).
#[test]
fn own_save_native_a_failed_placement_is_never_a_change_and_is_emptied() {
    let t = OwnSaveQa::new();
    let (old, saved) = (own_save_fill(17_611, 1), own_save_fill(17_525, 2));

    let (path, bound) = t.bound("qa-broken", "broken.docx", &old, "wb", &saved);
    assert_eq!(bound, Bound::Taken { fetch: true });
    let placed =
        t.db.own_placement("qa-broken")
            .unwrap()
            .expect("recorded with the save");
    let key = Some((placed.write_ticks, placed.size_bytes));
    assert_eq!(
        poison::content_key(&path),
        key,
        "the key the engine left on the placeholder"
    );
    OWN_SAVE_BREAKS.store(true, Ordering::SeqCst);
    let (bytes, census) = own_save_fetched(&path);
    assert_eq!(census, (OnDisk::Wholly, false, false));
    assert_eq!(bytes.len(), saved.len());
    assert_ne!(bytes, saved, "the fetch stored the save broken");
    assert_eq!(
        poison::content_key(&path),
        key,
        "the engine's fetch moves neither the size nor the write time"
    );
    // Never a change: before the landing, and after it.
    assert_eq!(t.judge("qa-broken", &path), SyncFolderContent::OwnPlacement);
    own_save_landed(&t.db, "qa-broken", "wb", &saved);
    assert_eq!(t.judge("qa-broken", &path), SyncFolderContent::OwnPlacement);
    assert!(!placeholders::stamp_if_agreed(&t.db, "qa-broken", &path).unwrap());
    // Open in another program: read back later, and still never a change meanwhile.
    let open = std::fs::File::open(&path).unwrap();
    assert_eq!(own_save::verify(&t.db, "qa-broken", &path), Verified::Later("in_use"));
    drop(open);
    assert_eq!(t.judge("qa-broken", &path), SyncFolderContent::OwnPlacement);
    // The read-back hands it to the poison step: not in sync, fetch-refused, the row an error. Once only.
    assert_eq!(own_save::verify(&t.db, "qa-broken", &path), Verified::Failed);
    assert!(t.db.poison("qa-broken").unwrap().is_some());
    assert_eq!(t.db.get_file("qa-broken").unwrap().unwrap().status, FileStatus::Error);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        bytes,
        "nothing is emptied outside the poison step"
    );
    assert_eq!(own_save::verify(&t.db, "qa-broken", &path), Verified::Later("poisoned"));
    // The record stays: a landing sets the row back to Local before the poison step may have emptied the copy (it
    // waits while the file is open elsewhere), and the bytes are still never a change.
    assert!(t.db.own_placement("qa-broken").unwrap().is_some());
    t.db.test_execute("UPDATE files SET status = 'local' WHERE file_id = 'qa-broken'")
        .unwrap();
    assert_eq!(t.judge("qa-broken", &path), SyncFolderContent::OwnPlacement);
    // The poison step empties it (the file still has the engine's key), its next fetch brings the save whole, and
    // the read-back takes that: the record goes.
    assert_eq!(
        poison::sweep_poisoned(&t.db, &t.qa.root, SweepKind::Tick),
        vec![("qa-broken".to_string(), Emptied::Emptied)]
    );
    assert_eq!(census_of(&path).0, OnDisk::Nothing);
    t.serve("qa-broken", &saved);
    placeholders::hydrate_placeholder(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    assert_eq!(own_save::verify(&t.db, "qa-broken", &path), Verified::Whole);
    assert_eq!(t.db.own_placement("qa-broken").unwrap(), None);

    // The person's change after a placement that worked is a change, read back or not: their write moved the time.
    let edit = own_save_fill(saved.len(), 3);
    let (path, bound) = t.bound("qa-edit", "edit.docx", &old, "we", &saved);
    assert_eq!(bound, Bound::Taken { fetch: true });
    assert_eq!(own_save_fetched(&path).0, saved);
    own_save_landed(&t.db, "qa-edit", "we", &saved);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&path, &edit).unwrap();
    assert_eq!(t.judge("qa-edit", &path), SyncFolderContent::Changed { base: Some(2) });
    assert_eq!(own_save::verify(&t.db, "qa-edit", &path), Verified::Theirs);
    assert_eq!(t.db.own_placement("qa-edit").unwrap(), None);
    assert!(t.db.poison("qa-edit").unwrap().is_none());
    assert_eq!(std::fs::read(&path).unwrap(), edit);
    assert_eq!(t.judge("qa-edit", &path), SyncFolderContent::Changed { base: Some(2) });

    // The person's write on top of a failed placement is theirs too: never emptied, judged as any change.
    let (path, bound) = t.bound("qa-over", "over.docx", &old, "wo", &saved);
    assert_eq!(bound, Bound::Taken { fetch: true });
    OWN_SAVE_BREAKS.store(true, Ordering::SeqCst);
    assert_ne!(own_save_fetched(&path).0, saved);
    own_save_landed(&t.db, "qa-over", "wo", &saved);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(&path, &edit).unwrap();
    assert_eq!(t.judge("qa-over", &path), SyncFolderContent::Changed { base: Some(2) });
    assert_eq!(own_save::verify(&t.db, "qa-over", &path), Verified::Theirs);
    assert!(t.db.poison("qa-over").unwrap().is_none());
    assert_eq!(std::fs::read(&path).unwrap(), edit);

    // A save that left the queue without landing, placed broken: its place is not "changed" (0a4615384 forgot the
    // record and left the bytes to the scan); it goes back once the poison step has emptied it.
    let (path, bound) = t.bound("qa-dead", "dead.docx", &old, "wd", &saved);
    assert_eq!(bound, Bound::Taken { fetch: true });
    OWN_SAVE_BREAKS.store(true, Ordering::SeqCst);
    assert_ne!(own_save_fetched(&path).0, saved);
    t.db.test_execute("DELETE FROM operation_queue WHERE op_id = 'op-wd'")
        .unwrap();
    t.db.test_execute(&format!(
        "UPDATE files SET status = 'local', size_bytes = {}, modified_at = 1700000500 WHERE file_id = 'qa-dead'",
        old.len()
    ))
    .unwrap();
    assert_eq!(t.judge("qa-dead", &path), SyncFolderContent::OwnPlacement);
    assert_eq!(own_save::verify(&t.db, "qa-dead", &path), Verified::Failed);
    let dead = t.db.list_dead_place_writes().unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(own_save::revert(&t.db, &dead[0], &path), Reverted::Later("poisoned"));
    assert_eq!(
        poison::sweep_poisoned(&t.db, &t.qa.root, SweepKind::Tick),
        vec![("qa-dead".to_string(), Emptied::Emptied)]
    );
    assert_eq!(
        own_save::revert(&t.db, &dead[0], &path),
        Reverted::Emptied { kept: false }
    );
    assert_eq!(t.db.own_placement("qa-dead").unwrap(), None);
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        old.len() as u64,
        "the row's size"
    );
    t.serve("qa-dead", &old);
    placeholders::hydrate_placeholder(&path).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), old);
}

/// The same platform rule on the engine's two other ways of giving a copy a smaller size: another device's smaller
/// version reaching a copy held here (the stale-copy refresh), and a freed copy whose size a failed fetch corrects.
/// Before the fix the next fetch of each lost its last page, and the server's fetch then read those bytes back as
/// the agreed content of the version.
#[test]
fn own_save_native_another_devices_smaller_version_is_fetched_whole() {
    let t = OwnSaveQa::new();
    let (old, new) = (own_save_fill(17_611, 5), own_save_fill(17_525, 6));
    let mut broken = Vec::new();
    let mut fetched = |what: &str, id: &str, path: &Path| {
        t.serve(id, &new);
        placeholders::hydrate_placeholder(path).unwrap();
        let bytes = std::fs::read(path).unwrap();
        if bytes != new {
            broken.push(format!("{what}: {}", own_save_differs(&bytes, &new)));
        }
    };

    // Held here, in sync, agreed at version 1; version 2 is smaller.
    let path = t.qa.path("stale.docx");
    std::fs::write(&path, &old).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, "qa-stale").unwrap();
    t.db.test_execute(&format!(
        "INSERT INTO files (file_id, path, status, item_kind, size_bytes, modified_at, current_version,
                            local_base_version, local_hash, fetched_min_version, pin_state)
         VALUES ('qa-stale', 'stale.docx', 'local', 'file', {}, 1700000500, 2, 1, '{}', 0, 'inherit')",
        new.len(),
        sha256_hex(&old)
    ))
    .unwrap();
    let copy = t.db.stale_agreed_copy("qa-stale").unwrap().expect("the rule names it");
    assert!(matches!(
        stale_copy::refresh(&t.db, &copy, &path),
        Refreshed::Emptied { kept: false }
    ));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), new.len() as u64);
    fetched("held here, then a smaller version", "qa-stale", &path);

    // Freed, then the size correction a failed fetch makes (`resize_placeholder`).
    let path = t.qa.path("freed.docx");
    std::fs::write(&path, &old).unwrap();
    placeholders::convert_to_in_sync_placeholder(&path, "qa-freed").unwrap();
    assert!(placeholders::dehydrate_placeholder(&path).unwrap() > 0);
    assert_eq!(census_of(&path), (OnDisk::Nothing, true, false));
    placeholders::resize_placeholder(&path, new.len() as i64).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().len(), new.len() as u64);
    assert_eq!(census_of(&path), (OnDisk::Nothing, true, false));
    fetched("freed, then a smaller version", "qa-freed", &path);

    // The same for a copy kept on this PC, freed or held: the platform refuses the flag on a pinned file
    // (0x80070188), and the size update alone dropped the pin (measured 2026-12-18, the pre-fix call: a kept file
    // came out unpinned, and the freed one lost its last page at the next fetch). The pin comes off for the update
    // and goes back after it.
    for (id, name, freed) in [
        ("qa-kept", "kept.docx", true),
        ("qa-kept-held", "kept-held.docx", false),
    ] {
        let path = t.qa.path(name);
        std::fs::write(&path, &old).unwrap();
        placeholders::convert_to_in_sync_placeholder(&path, id).unwrap();
        if freed {
            assert!(placeholders::dehydrate_placeholder(&path).unwrap() > 0);
        }
        placeholders::set_pin_state(&path, true, false).unwrap();
        placeholders::resize_placeholder(&path, new.len() as i64).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), new.len() as u64);
        assert_eq!(
            census_of(&path),
            (OnDisk::Nothing, true, true),
            "empty, in sync, still kept"
        );
        fetched(
            if freed {
                "kept and freed, then a smaller version"
            } else {
                "kept and held, then a smaller version"
            },
            id,
            &path,
        );
        assert!(census_of(&path).2, "still kept after its fetch");
    }

    assert!(broken.is_empty(), "copies that were not fetched whole: {broken:#?}");
}
