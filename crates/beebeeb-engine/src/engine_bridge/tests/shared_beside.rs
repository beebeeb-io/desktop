//! What others change in a shared folder comes in while a long step runs (`engine_bridge/shared_roots/beside.rs`). What must
//! hold: nothing is taken away, and nothing with an unsent change is written over.

use super::*;
use crate::test_api::fake_shared::{OLD, PLAN, SharedDrive, TEAM, Uploaded};

/// The member's PC, with what is shared with it.
struct Pc {
    drive: SharedDrive,
    bridge: EngineBridge,
    looked: SharesBeside,
    _dir: tempfile::TempDir,
}

impl Pc {
    async fn new(before_the_first_look: impl FnOnce(&SharedDrive)) -> Self {
        let drive = SharedDrive::start(Uploaded::WithoutMetadata);
        before_the_first_look(&drive);
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(StateDb::open(dir.path().join("state.db")).unwrap());
        let (token, key) = (drive.member.session_token.clone(), drive.member.master_key);
        let api = Arc::new(ApiClient::new(drive.api.base.clone(), token, key));
        let bridge = EngineBridge::new(&crate::identity::TEST, db, api);
        bridge.refresh_shared_roots().await.unwrap();
        assert!(bridge.db().get_file(TEAM).unwrap().is_some());
        Self { drive, bridge, looked: SharesBeside::default(), _dir: dir }
    }

    /// One look beside a step: the items it changed.
    async fn look(&mut self) -> Vec<String> {
        let mut changed = Vec::new();
        self.bridge.refresh_shared_folders_beside(&Default::default(), &mut self.looked, &mut changed).await.unwrap();
        changed
    }

    fn version(&self, id: &str) -> i64 {
        self.bridge.db().get_file_contract_state(id).unwrap().unwrap().current_version
    }
}

#[tokio::test]
async fn a_new_folder_and_a_new_version_of_somebody_else_come_in() {
    let mut pc = Pc::new(|drive| assert!(drive.owner.trash_item(OLD))).await;
    assert!(pc.bridge.db().get_file(OLD).unwrap().is_none());
    assert!(pc.look().await.is_empty(), "nothing changed yet");
    let before = pc.version(PLAN);
    assert!(pc.drive.owner.restore_item(OLD));
    pc.drive.owner.push_newer_version(PLAN, b"the words of somebody else\n").unwrap();
    let mut changed = pc.look().await;
    changed.sort();
    assert_eq!(changed, [PLAN, OLD]);
    assert!(pc.version(PLAN) > before);
    let folder = pc.bridge.db().get_file(OLD).unwrap().expect("the folder is here");
    assert!(folder.is_dir() && folder.path.ends_with("/Old"), "{}", folder.path);
    assert!(pc.look().await.is_empty(), "each change is told once");
    assert!(pc.drive.changes_sent().is_empty());
}

#[tokio::test]
async fn an_item_with_an_unsent_change_waits_and_comes_with_a_later_look() {
    let mut pc = Pc::new(|_| {}).await;
    let before = pc.version(PLAN);
    let save = PendingOperation {
        op_id: "save".into(),
        kind: OperationKind::UploadVersion,
        file_id: Some(PLAN.into()),
        parent_id: Some(TEAM.into()),
        target_path: None,
        metadata_json: None,
        payload_path: None,
        base_version: Some(before),
        base_object_version_id: None,
        attempts: 0,
        max_attempts: 5,
        next_retry_at: 0,
        last_error: None,
        backup_source_key: None,
        created_at: 1,
        updated_at: 1,
    };
    pc.bridge.db().enqueue_operation(&save).unwrap();
    pc.drive.owner.push_newer_version(PLAN, b"the words of somebody else\n").unwrap();
    assert!(pc.look().await.is_empty());
    assert_eq!(pc.version(PLAN), before, "the save here is made from this version");
    pc.bridge.db().remove_operation("save").unwrap();
    assert_eq!(pc.look().await, [PLAN]);
    assert!(pc.version(PLAN) > before);
}

#[tokio::test]
async fn an_item_its_owner_took_out_stays_until_the_tick() {
    let mut pc = Pc::new(|_| {}).await;
    assert!(pc.drive.owner.trash_item(PLAN));
    for _ in 0..2 {
        assert!(pc.look().await.is_empty());
        assert!(pc.bridge.db().get_file(PLAN).unwrap().is_some());
    }
}

#[tokio::test]
async fn an_ended_share_waits_for_the_tick() {
    const SHARE: &str = "4a823d35-3ae2-4fc7-8266-76209640b001";
    let dir = tempfile::tempdir().unwrap();
    let server = VersionedServerMock::start();
    let shares = |invites: serde_json::Value| {
        server.state.lock().unwrap().incoming_invites = Some(serde_json::json!({ "invites": invites }));
    };
    shares(serde_json::json!([{
        "status": "approved", "id": "invite-b", "file_id": SHARE, "is_folder_share": true, "can_write": true
    }]));
    let bridge = test_bridge_with_api(&dir.path().join("state.db"), server.base_url.clone(), [111u8; 32]);
    bridge.refresh_shared_roots().await.unwrap();
    assert!(bridge.db().get_file(SHARE).unwrap().is_some());

    shares(serde_json::json!([]));
    let mut changed = Vec::new();
    bridge.refresh_shared_folders_beside(&Default::default(), &mut SharesBeside::default(), &mut changed).await.unwrap();
    assert!(changed.is_empty());
    assert!(bridge.db().get_file(SHARE).unwrap().is_some(), "nothing is taken away beside a step");

    let outcome = bridge.refresh_shared_roots().await.unwrap();
    assert_eq!(outcome.removed_shared_file_ids, [SHARE]);
    assert!(bridge.db().get_file(SHARE).unwrap().is_none());
    drop(server.finish());
}
