//! `Engine::remake_preview_for` (dm-160) against the fake previews server: an own file's remake uploads one sealed
//! blob at the asked px, which opens to a JPEG of that long edge and is kept as the Preview slot; another's file and a
//! changed version are refused with nothing sent. Every name, key and picture is invented.

use std::sync::Arc;

use super::super::{Engine, EngineConfig};
use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::config::{DesktopConfig, CONFIG_DIR_OVERRIDE};
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::photo_previews::encode;
use crate::preview_store::{PictureFormat, PictureSlot};
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_db::{FileEntry, FileStatus, ItemKind, StateDb};
use crate::test_api::fake_account::{account_handler, FakeAccount, TEST_PHRASE};
use crate::test_api::fake_previews::PreviewRoutes;
use crate::test_api::{FakeApi, Request};

type TestEngine = Engine<MemoryCredentials>;

const OWN: &str = "d0000000-0000-4000-8000-0000000000a1";
/// A foreign-class id (version 8): never the owner's.
const FOREIGN: &str = "d0000000-0000-8000-8000-0000000000a2";

struct World {
    api: FakeApi,
    account: Arc<FakeAccount>,
    previews: Arc<PreviewRoutes>,
    engine: Arc<TestEngine>,
    config_dir: tempfile::TempDir,
    _db_dir: tempfile::TempDir,
}

fn world(tag: &str) -> World {
    let (account, _) = FakeAccount::register(&format!("{tag}@example.eu"), "an invented password", TEST_PHRASE);
    let account = Arc::new(account);
    let previews = Arc::new(PreviewRoutes::new(account.clone()));
    previews.list_media(&[OWN, FOREIGN]);
    let (routes, own) = (previews.clone(), account_handler(account.clone()));
    let api = FakeApi::start(Arc::new(move |req: &Request| {
        routes.answer(req).unwrap_or_else(|| own(req))
    }));
    let state_dir = crate::state_paths::init_for_test();
    let (host, _messages) = ChannelHost::new(|| {});
    let config = EngineConfig {
        account_id: format!("an-invented-{tag}-slot"),
        state_dir,
        api_base: api.base.clone(),
    };
    let engine = Arc::new(Engine::open(&TEST, config, host, MemoryCredentials::default()).expect("opens"));
    {
        let _writes = engine.writes.write().unwrap();
        engine
            .acct
            .advance_session_generation_holding_session_write_lock(SessionTransition::Write);
        *engine.acct.session.lock().unwrap() = Some(Session {
            token: account.session_token.clone(),
            master_key: account.master_key,
            email: Some(account.email.clone()),
        });
        engine.remember_session_user_id(Some(account.user_id.clone()));
        engine.set_auth_present(true);
    }
    let db_dir = tempfile::tempdir().unwrap();
    let db = StateDb::open(db_dir.path().join("state.db")).unwrap();
    for (id, name) in [
        (OWN, "Photos/Invented harbour.jpg"),
        (FOREIGN, "Photos/Invented dune.jpg"),
    ] {
        let entry = FileEntry {
            file_id: id.to_string(),
            path: name.to_string(),
            status: FileStatus::Local,
            size_bytes: 10,
            modified_at: 1_000,
            content_hash: None,
            remote_updated_at: 0,
            parent_id: None,
            item_kind: ItemKind::File,
        };
        db.upsert_file_with_contract(&entry, |contract| contract.item_kind = ItemKind::File)
            .unwrap();
    }
    db.set_owner(&Identity::new(Some(&account.user_id), Some(&account.email)))
        .unwrap();
    engine.use_local_state_for_test(db_dir.path().join("state.db"));
    World {
        api,
        account,
        previews,
        engine,
        config_dir: tempfile::tempdir().unwrap(),
        _db_dir: db_dir,
    }
}

impl World {
    fn remake(&self, id: &str, version: i64, px: u32) -> Result<crate::preview_store::StoredPicture, PreviewsRefused> {
        let upright = encode::decode(&crate::photo_previews::tests::jpeg(3000, 2000)).unwrap();
        let session = self.engine.session_turn();
        CONFIG_DIR_OVERRIDE.sync_scope(self.config_dir.path().to_path_buf(), || {
            DesktopConfig::update_for(&TEST, |_| (false, ())).unwrap();
            self.engine.remake_preview_for(session, id, version, &upright, px)
        })
    }

    fn kept(&self, id: &str) -> Option<crate::preview_store::StoredPicture> {
        let session = self.engine.session_turn();
        CONFIG_DIR_OVERRIDE.sync_scope(self.config_dir.path().to_path_buf(), || {
            self.engine.stored_picture_for(session, id, PictureSlot::Preview)
        })
    }

    fn puts(&self) -> Vec<Request> {
        self.api
            .requests()
            .into_iter()
            .filter(|req| req.method == "PUT" && req.path.contains("/thumbnail/preview"))
            .collect()
    }
}

#[test]
fn a_remake_of_an_own_file_sends_one_sealed_jpeg_at_the_asked_px_and_keeps_it() {
    let world = world("remake1");
    let made = world.remake(OWN, 0, 1280).expect("remade");
    assert_eq!(
        (made.slot, made.format, made.px, made.version),
        (PictureSlot::Preview, PictureFormat::Jpeg, 1280, 0)
    );
    assert_eq!(world.puts().len(), 1);
    let stored = world.previews.stored(OWN).expect("on the server");
    assert_eq!(stored.px, 1280);
    assert!(
        !stored.body.starts_with(&[0xFF, 0xD8]),
        "sealed, never the JPEG's bytes"
    );
    let plain = seal::open_preview(&world.account.master_key, OWN, &stored.body).expect("opens");
    let picture = image::load_from_memory_with_format(&plain, image::ImageFormat::Jpeg).unwrap();
    assert_eq!(picture.width().max(picture.height()), 1280);
    // The store answers the Preview slot at that px.
    let kept = world.kept(OWN).expect("kept");
    assert_eq!((kept.px, kept.format, kept.version), (1280, PictureFormat::Jpeg, 0));
    assert_eq!(kept.server_bytes, Some(stored.body.len() as u64));
    assert_eq!(kept.bytes.as_slice(), plain.as_slice());
}

#[test]
fn another_ones_file_is_refused_with_nothing_sent() {
    let world = world("remake2");
    assert_eq!(world.remake(FOREIGN, 0, 1920).unwrap_err(), PreviewsRefused::Failed);
    assert!(world.puts().is_empty());
    assert!(world.kept(FOREIGN).is_none());
}

#[test]
fn a_version_that_changed_is_refused_with_nothing_sent() {
    let world = world("remake3");
    assert_eq!(world.remake(OWN, 7, 1920).unwrap_err(), PreviewsRefused::Failed);
    assert!(world.puts().is_empty());
    assert!(world.kept(OWN).is_none());
}

#[test]
fn a_429_with_retry_after_is_waited_out_then_the_remake_succeeds() {
    let world = world("remake4");
    world.previews.rate_limit_next(1, 1);
    let began = std::time::Instant::now();
    let made = world.remake(OWN, 0, 1280).expect("remade after the wait");
    assert!(
        began.elapsed() >= std::time::Duration::from_secs(1),
        "waited the Retry-After"
    );
    assert_eq!((made.px, made.slot), (1280, PictureSlot::Preview));
    // The refused send and the one that went through.
    assert_eq!(world.puts().len(), 2);
    assert_eq!(world.previews.stored(OWN).expect("on the server").px, 1280);
    assert!(world.kept(OWN).is_some());
}

#[test]
fn a_429_past_the_bounded_retries_is_failed_and_nothing_is_kept() {
    let world = world("remake5");
    // More refusals than the bound allows: the first send plus MAX_429_RETRIES (3) more, then it gives up.
    world.previews.rate_limit_next(10, 1);
    assert_eq!(world.remake(OWN, 0, 1280).unwrap_err(), PreviewsRefused::Failed);
    assert_eq!(world.puts().len(), 4, "one send and three retries, no more");
    assert!(world.previews.stored(OWN).is_none());
    assert!(world.kept(OWN).is_none());
}

#[test]
fn an_older_viewer_preview_is_replaced_the_next_look_shows_the_new_facts_and_no_second_make_is_needed() {
    let world = world("remake6");
    let session = world.engine.session_turn();
    let look = || {
        CONFIG_DIR_OVERRIDE.sync_scope(world.config_dir.path().to_path_buf(), || {
            world.engine.preview_states_for(session).unwrap()[OWN].clone()
        })
    };
    // An older HEIC preview on the server, listed at a unix-seconds version; the viewer kept it at that version.
    world.previews.set_version(OWN, 1_700_000_000, 10);
    world.previews.store(OWN, "heic", 640, vec![9; 300]);
    let old = look();
    assert_eq!((old.px, old.format.is_some()), (Some(640), true));
    let kept_old = crate::preview_store::StoredPicture {
        version: 1_700_000_000,
        content_version: 0,
        slot: PictureSlot::Preview,
        format: PictureFormat::Heic,
        px: 640,
        server_bytes: Some(300),
        bytes: zeroize::Zeroizing::new(vec![1; 50]),
    };
    CONFIG_DIR_OVERRIDE.sync_scope(world.config_dir.path().to_path_buf(), || {
        world.engine.keep_picture_for(session, OWN, kept_old).unwrap();
    });
    // The remake (current_version 0) succeeds although the store held a newer-numbered entry.
    let made = world.remake(OWN, 0, 1920).expect("remade");
    assert_eq!(world.puts().len(), 1);
    let kept = world.kept(OWN).expect("kept");
    assert_eq!((kept.px, kept.format), (1920, PictureFormat::Jpeg));
    assert_eq!(kept.bytes.as_slice(), made.bytes.as_slice());
    // The next look: the new size and format, not the 60 s old answer; the stored preview is the kept one.
    let new = look();
    assert_eq!((new.px, new.bytes), (Some(1920), Some(kept.server_bytes.unwrap())));
    let again = CONFIG_DIR_OVERRIDE.sync_scope(world.config_dir.path().to_path_buf(), || {
        world.engine.stored_preview_for(session, OWN, &new).unwrap()
    });
    assert_eq!((again.format, again.px), (PictureFormat::Jpeg, 1920));
    assert_eq!(world.puts().len(), 1, "nothing more is uploaded");
}
