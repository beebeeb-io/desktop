//! dm-154: a sign-out wipes the preview store. Every name is invented.

use super::*;
use crate::account::SessionTransition;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::preview_store::PictureFormat;
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;

const FILE: &str = "0190d8a6-1b2c-7d3e-8f40-0123456789ab";

fn engine_with_a_session(account: &str) -> Engine<MemoryCredentials> {
    let (host, _messages) = ChannelHost::new(|| {});
    let config = super::super::EngineConfig {
        account_id: account.into(),
        state_dir: crate::state_paths::init_for_test(),
        api_base: "http://127.0.0.1:9".into(),
    };
    let engine = Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("the handle opens");
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: "an-invented-token".into(),
            master_key: [7; 32],
            email: None,
        });
    }
    engine
}

fn picture() -> StoredPicture {
    StoredPicture {
        version: 1,
        content_version: 0,
        slot: PictureSlot::Medium,
        format: PictureFormat::Jpeg,
        px: 256,
        server_bytes: None,
        bytes: Zeroizing::new(vec![9u8; 2000]),
    }
}

fn folder_files(engine: &Engine<MemoryCredentials>) -> usize {
    std::fs::read_dir(crate::preview_store::account_dir(
        &engine.config.state_dir,
        &engine.config.account_id,
    ))
    .map(|rd| rd.flatten().count())
    .unwrap_or(0)
}

#[test]
fn a_sign_out_wipes_the_preview_store() {
    let engine = engine_with_a_session("an-invented-slot-preview-out");
    let session = engine.acct.session_generation();
    engine.keep_picture_for(session, FILE, picture()).expect("kept");
    assert!(folder_files(&engine) > 0);
    assert!(engine.stored_picture_for(session, FILE, PictureSlot::Medium).is_some());
    engine.sign_out_keeping_local_data().expect("signed out");
    assert_eq!(folder_files(&engine), 0, "no picture file is left");
}

#[test]
fn a_session_end_wipes_the_store_of_the_account_the_session_belonged_to() {
    let mut engine = engine_with_a_session("an-invented-slot-preview-owner");
    let session = engine.acct.session_generation();
    engine.keep_picture_for(session, FILE, picture()).expect("kept");
    let owner_files = folder_files(&engine);
    assert!(owner_files > 0);
    // After a switch the config names another account; the wipe must still take the session's own store.
    let owner_dir = crate::preview_store::account_dir(&engine.config.state_dir, engine.acct.id.as_str());
    engine.config.account_id = "another-account-slot".into();
    engine.wipe_preview_store_at_session_end();
    assert!(!owner_dir.exists() || std::fs::read_dir(&owner_dir).unwrap().count() == 0);
}

/// fixall C3: the fill's "is it kept" does not open or touch the entry, and the usage follows the keeps.
#[test]
fn asking_whether_a_picture_is_kept_leaves_its_lru_time() {
    let engine = engine_with_a_session("an-invented-slot-preview-kept");
    let session = engine.acct.session_generation();
    assert!(!engine.picture_is_stored_for(session, FILE, PictureSlot::Medium));
    engine.keep_picture_for(session, FILE, picture()).expect("kept");
    let dir = crate::preview_store::account_dir(&engine.config.state_dir, &engine.config.account_id);
    let path = std::fs::read_dir(&dir).unwrap().flatten().next().unwrap().path();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(past)
        .unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert!(engine.picture_is_stored_for(session, FILE, PictureSlot::Medium));
    assert!(!engine.picture_is_stored_for(session, FILE, PictureSlot::Preview));
    assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), before);
    let usage = engine.preview_store_usage_for(session).expect("a session");
    assert_eq!((usage.count, usage.bytes), (1, std::fs::metadata(&path).unwrap().len()));
    // Not for a session that is not the one in memory.
    engine.sign_out_keeping_local_data().expect("signed out");
    assert!(!engine.picture_is_stored_for(session, FILE, PictureSlot::Medium));
}
