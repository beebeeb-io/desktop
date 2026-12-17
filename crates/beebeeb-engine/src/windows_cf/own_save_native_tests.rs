//! Drive-complete win-04, the Windows-native half on a QA sync root (a child of the LD-0105 rungs: their QA root and
//! census are reused): the copy in the sync folder takes a save made in the app, a fetch of it is served that save
//! from this PC, and a save that is gone gives the place back. Bytes that are a change are never touched.

use super::*;
use crate::state_db::{FileStatus, PlaceWrite, StateDb};
use crate::windows_cf::own_save::{self, Bound, Reverted, Served};

/// The database and root the QA provider's fetch answers from (one test uses it).
static OWN_SAVE: Mutex<Option<(std::sync::Arc<StateDb>, PathBuf)>> = Mutex::new(None);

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
    // SAFETY: the keys of this live request.
    match unsafe { own_save::serve_record(&db, &file_id, fetch, || false) } {
        // SAFETY: the keys of this live request.
        Served::NoRecord => unsafe { fail_transfer(r.connection, r.transfer, r.request, r.offset, r.length) },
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
