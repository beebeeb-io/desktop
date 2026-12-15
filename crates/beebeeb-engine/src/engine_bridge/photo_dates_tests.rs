//! fa2-photos: the dates of a photo's row.
//!
//! The server's `created_at` is kept from every list that carries it, and no operation moves it. A thumbnail the server
//! stored (it sends `{id, has_thumbnail}`, names no version and bumps no time of the row) leaves the row's own times
//! alone, in the live tick's real path (`prepare_owned_sync_op`, then `apply_sync_op`); a new version still takes this
//! PC's clock, as before. The lane's run 2 (2026-12-14) showed a photo taken on 2026-11-08 under "Today 21:25" after its
//! thumbnails were replaced: the op's enrichment made it look like a version op, and the apply stamped the clock.

use super::*;
use crate::api_client::SyncOp;

const KEY: [u8; 32] = [37u8; 32];
const PHOTO: &str = "0e000000-0000-4000-8000-0000000000f2";
/// 2019-02-09 12:00:00 UTC: when the phone says the photo was taken, as the server sent it.
const TAKEN: i64 = 1_549_713_600;
const TAKEN_TEXT: &str = "2019-02-09T12:00:00+00:00";
/// 2026-11-08 09:30:00 UTC: when the upload ended on the server (`updated_at`).
const LISTED: i64 = 1_794_130_200;
const NOW: i64 = 1_797_000_000;

fn bridge_in(dir: &Path) -> (Arc<StateDb>, EngineBridge) {
    let db = Arc::new(StateDb::open(dir.join("state.db")).unwrap());
    let api = Arc::new(ApiClient::new("http://127.0.0.1:9".into(), "token".into(), KEY));
    let bridge = EngineBridge::new(&crate::identity::TEST, db.clone(), api);
    (db, bridge)
}

#[allow(deprecated)]
fn name() -> String {
    beebeeb_core::encrypt::encrypt_name(
        &beebeeb_core::kdf::MasterKey::from_bytes(KEY),
        PHOTO,
        "IMG_0001.heic",
        Some("image/heic"),
    )
    .unwrap()
}

/// The photo as a snapshot lists it.
fn node() -> serde_json::Value {
    serde_json::json!({
        "id": PHOTO, "parent_id": serde_json::Value::Null, "name_encrypted": name(), "size_bytes": 1_200_000,
        "is_folder": false, "version_number": 1, "is_trashed": false,
        "created_at": TAKEN_TEXT, "updated_at": LISTED,
    })
}

fn list(bridge: &EngineBridge) {
    process_metadata_row(bridge, &node(), "", NOW, RowSource::Snapshot, &mut Vec::new()).unwrap();
}

fn local(db: &StateDb) {
    let mut row = db.get_file(PHOTO).unwrap().unwrap();
    row.status = FileStatus::Local;
    db.upsert_file(&row).unwrap();
}

/// What `sync_tick` does with one op: the enrichment, then the apply.
async fn tick(bridge: &EngineBridge, dir: &Path, op: SyncOp) {
    let op = crate::engine_bridge::syncflow::prepare_owned_sync_op(bridge, &op)
        .await
        .expect("the op is prepared")
        .expect("the op is carried through");
    crate::engine_bridge::syncflow::apply_sync_op(bridge, dir, &op, NOW, &mut Vec::new()).expect("the op is applied");
}

fn thumbnail_ops() -> Vec<SyncOp> {
    vec![
        SyncOp {
            seq_id: 11,
            op_type: "file_update".into(),
            payload: serde_json::json!({ "id": PHOTO, "has_thumbnail": true }),
        },
        SyncOp {
            seq_id: 12,
            op_type: "file_update".into(),
            payload: serde_json::json!({ "id": PHOTO, "has_large_thumbnail": true }),
        },
    ]
}

#[tokio::test]
async fn a_listed_row_keeps_the_servers_creation_time_and_an_op_leaves_it() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    assert_eq!(db.server_created_at(PHOTO).unwrap(), None);
    list(&bridge);
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
    assert_eq!(db.get_file(PHOTO).unwrap().unwrap().modified_at, LISTED);
    // An op names no creation time: the stored one stays, whatever the op is.
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
    // A list again (the row is skipped as unchanged) still says it.
    local(&db);
    list(&bridge);
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
}

#[tokio::test]
async fn a_thumbnail_the_server_stored_does_not_move_a_photo_not_on_this_mac() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert_eq!(
        (row.modified_at, row.remote_updated_at),
        (LISTED, LISTED),
        "a thumbnail op stamped this PC's clock on the row"
    );
}

#[tokio::test]
async fn a_thumbnail_the_server_stored_does_not_move_a_downloaded_photo() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    local(&db);
    for op in thumbnail_ops() {
        tick(&bridge, dir.path(), op).await;
    }
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert_eq!(
        (row.modified_at, row.remote_updated_at),
        (LISTED, LISTED),
        "a thumbnail op stamped this PC's clock on the row"
    );
}

/// The guard the other way: an op that names a version is a new version, and takes this PC's clock as it always did.
#[tokio::test]
async fn a_new_version_still_takes_this_pcs_clock() {
    let dir = tempfile::tempdir().unwrap();
    let (db, bridge) = bridge_in(dir.path());
    list(&bridge);
    let op = SyncOp {
        seq_id: 13,
        op_type: "file_update".into(),
        payload: serde_json::json!({
            "id": PHOTO, "name_encrypted": name(), "size_bytes": 1_300_000, "version_number": 2,
            "current_object_version_id": "ov-2",
        }),
    };
    tick(&bridge, dir.path(), op).await;
    let row = db.get_file(PHOTO).unwrap().unwrap();
    assert!(
        row.modified_at > LISTED,
        "a new version is a change as of now: {}",
        row.modified_at
    );
    assert_eq!(row.size_bytes, 1_300_000);
    // And still the same capture time.
    assert_eq!(db.server_created_at(PHOTO).unwrap(), Some(TAKEN));
}
