//! The keys of the other accounts on this computer (`kept_keys_api.rs`), on a real handle with credentials in memory.
//! Every name is invented.

use std::sync::Arc;

use super::*;
use crate::account::SessionTransition;
use crate::account_binding::Identity;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::keychain::{AuthSecretStore, SecretBytes, SessionToken};
use crate::session::Session;
use crate::signin::memory_store::MemoryCredentials;
use crate::state_paths;

const ME: &str = "0c000000-0000-4000-8000-00000000000a";
const B: &str = "0c000000-0000-4000-8000-00000000000b";
const C: &str = "0c000000-0000-4000-8000-00000000000c";
const MY_KEY: [u8; 32] = [0xA1; 32];
const SLOT: &str = "kept-keys-install-slot";

struct Pc {
    engine: Arc<Engine<MemoryCredentials>>,
    credentials: MemoryCredentials,
    _temp: tempfile::TempDir,
}

impl Pc {
    /// `ME` is signed in with an open screen; `B` and `C` have a kept key.
    fn new() -> Pc {
        let _ = state_paths::init_for_test();
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let (host, _messages) = ChannelHost::new(|| {});
        let config = super::super::EngineConfig {
            account_id: SLOT.into(),
            state_dir: state_dir.clone(),
            api_base: "http://127.0.0.1:9".into(),
        };
        let credentials = MemoryCredentials::default();
        let stores = credentials.clone();
        let opened = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(
            state_paths::STATE_DIR_OVERRIDE.scope(state_dir, async move { Engine::open(&TEST, config, host, stores) }),
        );
        let pc = Pc { engine: Arc::new(opened.expect("the handle opens")), credentials, _temp: temp };
        let vault = pc.engine.vault();
        vault.install_session(SessionToken::new("an-invented-token").unwrap()).unwrap();
        vault.bind_session_owner(ME).unwrap();
        vault.store_wrapped_master_key(SecretBytes::new_master_key(&MY_KEY)).unwrap();
        vault.bind_vault_key_owner(ME).unwrap();
        for (user_id, key) in [(B, [0xB2; 32]), (C, [0xC3; 32])] {
            pc.install().save_account_key(user_id, SecretBytes::new_master_key(&key)).unwrap();
        }
        {
            let _writes = pc.engine.writes.write().unwrap();
            pc.engine.acct.advance_session_generation_holding_session_write_lock(SessionTransition::Write);
            *pc.engine.acct.session.lock().unwrap() =
                Some(Session { token: "an-invented-token".into(), master_key: MY_KEY, email: None });
        }
        pc
    }

    fn install(&self) -> <MemoryCredentials as CredentialStores>::Store {
        self.engine.stores.for_account(self.engine.identity, SLOT)
    }

    fn forget(&self) -> Result<usize, ()> {
        self.engine.forget_other_accounts_keys(self.engine.acct.session_generation())
    }

    /// Who has a kept key, sorted.
    fn kept(&self) -> Vec<String> {
        let mut kept = self.install().accounts_with_a_key().unwrap();
        kept.sort();
        kept
    }

    /// The local data is `owner`'s, and a file of it was never compared.
    fn waiting_changes_of(&self, owner: &Identity) {
        let db = StateDb::open(state_paths::state_db_path_from_state_dir(&self.engine.config.state_dir)).unwrap();
        db.set_owner(owner).unwrap();
        db.put_unknown_orphan("Invented notes.txt", "0c000000-0000-4000-8000-0000000000f1", false).unwrap();
    }
}

#[test]
fn the_keys_of_the_other_accounts_are_counted_and_go_and_the_own_one_stays() {
    let pc = Pc::new();
    let reads = pc.credentials.key_reads();

    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(2));
    assert_eq!(pc.forget(), Ok(2));
    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(0));
    assert_eq!(pc.credentials.key_reads(), reads, "no key was read");

    assert_eq!(pc.kept(), [ME]);
    let install = pc.install();
    assert_eq!(install.load_wrapped_master_key().unwrap().unwrap().expose_for_crypto(), MY_KEY);
    assert_eq!(install.load_vault_key_owner().unwrap().as_deref(), Some(ME));
    assert_eq!(install.load_session_token().unwrap().unwrap().expose_for_request(), "an-invented-token");
    assert_eq!(install.load_session_owner().unwrap().as_deref(), Some(ME));
}

#[test]
fn a_session_of_nobody_known_or_another_session_removes_nothing() {
    let pc = Pc::new();
    let earlier = pc.engine.acct.session_generation();
    {
        let _writes = pc.engine.writes.write().unwrap();
        pc.engine.acct.advance_session_generation_holding_session_write_lock(SessionTransition::Write);
    }
    assert_eq!(pc.engine.forget_other_accounts_keys(earlier), Err(()), "the session on screen is another one");

    pc.install().delete_session_owner().unwrap();
    assert_eq!(pc.engine.other_accounts_with_a_key(), None);
    assert_eq!(pc.forget(), Err(()));
    assert_eq!(pc.kept(), [ME, B, C]);
}

#[test]
fn a_key_that_stays_is_told() {
    let pc = Pc::new();
    pc.credentials.refuse_key_deletes(true);
    assert_eq!(pc.forget(), Err(()));
    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(2));
}

#[test]
fn an_account_that_waits_in_the_account_list_keeps_its_key() {
    let pc = Pc::new();
    let session = SessionToken::new("another-invented-token").unwrap();
    pc.engine.parked_store(B).unwrap().save_session_token(&session).unwrap();
    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(1));
    assert_eq!(pc.forget(), Ok(1));
    assert_eq!(pc.kept(), [ME, B]);
}

#[test]
fn an_account_whose_changes_wait_here_keeps_its_key() {
    let pc = Pc::new();
    pc.waiting_changes_of(&Identity::new(Some(B), Some("b@example.eu")));
    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(1));
    assert_eq!(pc.forget(), Ok(1));
    assert_eq!(pc.kept(), [ME, B]);
}

#[test]
fn changes_that_name_no_account_keep_every_key() {
    let pc = Pc::new();
    pc.waiting_changes_of(&Identity::new(None, Some("someone@example.eu")));
    assert_eq!(pc.engine.other_accounts_with_a_key(), None);
    assert_eq!(pc.forget(), Err(()));

    let pc = Pc::new();
    std::fs::write(state_paths::state_db_path_from_state_dir(&pc.engine.config.state_dir), b"not a database").unwrap();
    assert_eq!(pc.engine.other_accounts_with_a_key(), None);
    assert_eq!(pc.forget(), Err(()));
    assert_eq!(pc.kept(), [ME, B, C]);
}

#[test]
fn the_own_changes_keep_nobody_elses_key() {
    let pc = Pc::new();
    pc.waiting_changes_of(&Identity::new(Some(ME), None));
    assert_eq!(pc.engine.other_accounts_with_a_key(), Some(2));
}
