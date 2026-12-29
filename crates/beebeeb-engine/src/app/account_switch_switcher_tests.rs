//! dc-167's red test, at the engine: A signs in, B is added, then A, B, A by the switcher. No switch asks for the
//! twelve words (each account's key comes back from its own R4 slot); signing out of A forgets A's key slot and
//! parked session and keeps B's. Every name is invented.

use std::sync::Arc;

use super::*;
use crate::host::ChannelHost;
use crate::identity::TEST;
use crate::keychain::{SecretBytes, SessionToken};
use crate::signin::memory_store::MemoryCredentials;
use crate::state_paths;

type TestEngine = Engine<MemoryCredentials>;

const A: &str = "0c000000-0000-4000-8000-00000000000a";
const B: &str = "0c000000-0000-4000-8000-00000000000b";
const A_KEY: [u8; 32] = [0xA1; 32];
const B_KEY: [u8; 32] = [0xB2; 32];

struct Pc {
    engine: Arc<TestEngine>,
    _temp: tempfile::TempDir,
}

impl Pc {
    fn new() -> Pc {
        let _ = state_paths::init_for_test();
        let temp = tempfile::tempdir().unwrap();
        let state_dir = temp.path().join("state");
        std::fs::create_dir_all(&state_dir).unwrap();
        let (host, _messages) = ChannelHost::new(|| {});
        let config = super::super::EngineConfig {
            account_id: "dc167-install-slot".into(),
            state_dir: state_dir.clone(),
            api_base: "http://127.0.0.1:9".into(),
        };
        let opened = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(
            state_paths::STATE_DIR_OVERRIDE.scope(state_dir, async move {
                Engine::open(&TEST, config, host, MemoryCredentials::default())
            }),
        );
        Pc {
            engine: Arc::new(opened.expect("the handle opens")),
            _temp: temp,
        }
    }

    /// A first sign-in of `user_id` on this PC as the sign-in leaves it: token, email, owner, then the key proven
    /// with the twelve words and bound to the account. Then the start's restore.
    fn first_sign_in(&self, user_id: &str, key: &[u8; 32]) {
        let vault = self.engine.vault();
        vault.install_session(SessionToken::new(format!("token-of-{user_id}")).unwrap()).unwrap();
        vault.store_account_email(&format!("{user_id}@example.eu")).unwrap();
        vault.bind_session_owner(user_id).unwrap();
        vault.store_wrapped_master_key(SecretBytes::new_master_key(key)).unwrap();
        vault.bind_vault_key_owner(user_id).unwrap();
        self.engine.restore();
    }

    fn install(&self) -> <MemoryCredentials as CredentialStores>::Store {
        self.engine.stores.for_account(self.engine.identity, &self.engine.config.account_id)
    }

    fn working_key(&self) -> Option<Vec<u8>> {
        self.install().load_wrapped_master_key().unwrap().map(|k| k.expose_for_crypto().to_vec())
    }

    fn kept_key(&self, user_id: &str) -> Option<Vec<u8>> {
        self.install().load_account_key(user_id).unwrap().map(|k| k.expose_for_crypto().to_vec())
    }

    fn token(&self) -> Option<String> {
        self.install().load_session_token().unwrap().map(|t| t.expose_for_request().to_string())
    }

    fn listed(&self) -> Vec<(String, bool)> {
        self.engine.accounts_on_this_pc().into_iter().map(|a| (a.user_id, a.current)).collect()
    }

    /// After a switch to `user_id`: its session and its own key are the install slot's, and nothing asks for the
    /// twelve words.
    fn is_current_without_the_twelve_words(&self, user_id: &str, key: &[u8; 32], gate: GateState) {
        assert_ne!(gate, GateState::NeedsRecoveryPhrase, "a switch to {user_id} asked for the twelve words");
        assert_ne!(gate, GateState::SignedOut);
        assert_eq!(self.token(), Some(format!("token-of-{user_id}")));
        assert_eq!(self.working_key(), Some(key.to_vec()));
        assert_eq!(self.engine.vault().vault_key_owner().unwrap().as_deref(), Some(user_id));
        assert_eq!(
            crate::signin::key_owner::stored_key_state(&self.engine.vault()),
            crate::signin::key_owner::StoredKey::Usable
        );
        assert_eq!(self.engine.account_email(), Some(format!("{user_id}@example.eu")));
    }
}

/// The red test: A, add B, switch to A, switch to B, switch to A. No twelve words, three times.
#[test]
fn account_switch_three_switches_never_ask_for_the_twelve_words() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    assert_eq!(pc.listed(), vec![(A.to_string(), true)]);

    pc.engine.add_another_account().unwrap();
    assert_eq!(pc.engine.gate(), GateState::SignedOut, "the sign-in shows for the new account");
    assert_eq!(pc.listed(), vec![(A.to_string(), false)], "A still signed in on this PC");
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "A's key in A's slot");
    pc.first_sign_in(B, &B_KEY);
    assert_eq!(pc.listed(), vec![(B.to_string(), true), (A.to_string(), false)]);

    for (who, key) in [(A, &A_KEY), (B, &B_KEY), (A, &A_KEY)] {
        let gate = pc.engine.switch_account(who).unwrap();
        pc.is_current_without_the_twelve_words(who, key, gate);
    }
    assert_eq!(pc.listed(), vec![(A.to_string(), true), (B.to_string(), false)]);
    assert_eq!(pc.kept_key(B), Some(B_KEY.to_vec()), "B's key in B's slot");
}

/// A left this PC's working place for another account and signs in again: its own kept key is there to be asked about
/// before anything of the new session is stored, and only under A's id.
#[test]
fn an_account_that_comes_back_has_its_key_read_before_its_session_is_stored() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();

    assert_eq!(pc.token(), None, "no session is stored yet");
    assert_eq!(pc.engine.read_own_kept_key(A).map(|key| *key), Some(A_KEY));
    assert!(pc.engine.read_own_kept_key(B).is_none());
}

/// Sign out of A while B is current: A's slot and parked session are gone; B's session and key stay.
#[test]
fn account_switch_signing_out_of_a_parked_account_keeps_the_other() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);

    pc.engine.sign_out_parked_account(A).unwrap();

    assert_eq!(pc.kept_key(A), None, "A's key slot is gone");
    assert_eq!(pc.listed(), vec![(B.to_string(), true)]);
    assert_eq!(pc.engine.switch_account(A), Err(SwitchRefused::NotOnThisPc));
    assert_eq!(pc.kept_key(B), Some(B_KEY.to_vec()), "B's slot kept");
    assert_eq!(pc.token(), Some(format!("token-of-{B}")));
    assert_eq!(pc.working_key(), Some(B_KEY.to_vec()));
}

/// Sign out of the current account (the plain sign-out): only it is forgotten; A, parked, still switches back in
/// without the twelve words.
#[test]
fn account_switch_signing_out_of_the_current_account_keeps_the_parked_one() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);

    pc.engine.sign_out_keeping_local_data().unwrap();

    assert_eq!(pc.kept_key(B), None, "B's key slot is gone");
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "A's slot kept");
    assert_eq!(pc.listed(), vec![(A.to_string(), false)]);
    let gate = pc.engine.switch_account(A).unwrap();
    pc.is_current_without_the_twelve_words(A, &A_KEY, gate);
}

/// The parked slot's name follows the R4 slot's rule: a server id only, never a path or an email.
#[test]
fn account_switch_parked_slots_are_named_by_server_id_only() {
    assert_eq!(parked_slot_name(A).as_deref(), Some(&*format!("parked-session-{A}")));
    assert_eq!(parked_slot_name("a@example.eu"), None);
    assert_eq!(parked_slot_name("../x"), None);
    assert_eq!(parked_slot_name(""), None);
}

/// Review e1-app 1: A parks for "Add another account", then the app restarts before B signs in. The start's finish of
/// a clear cut short must not take A's kept key: A still switches back in without the twelve words.
#[test]
fn account_switch_a_restart_after_add_another_account_keeps_the_parked_key() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();

    let _ = pc.engine.vault_at_start();

    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "A's kept key survived the start");
    assert_eq!(pc.listed(), vec![(A.to_string(), false)]);
    let gate = pc.engine.switch_account(A).unwrap();
    pc.is_current_without_the_twelve_words(A, &A_KEY, gate);
}

const FILE: &str = "11111111-1111-4111-8111-111111111111";

impl Pc {
    fn keep_a_draft(&self, words: &str) {
        let text = super::super::office_recovery::mark_text(words);
        self.engine.put_office_snapshot_for(self.engine.acct.session_generation(), FILE, 3, &text).unwrap();
    }

    fn draft(&self) -> Option<String> {
        let session = self.engine.acct.session_generation();
        self.engine.office_snapshots_for(session).unwrap().first()?;
        let plain = self.engine.take_office_snapshot_for(session, FILE).unwrap();
        super::super::office_recovery::text_of(&plain).map(String::from)
    }
}

/// Unsaved work kept on this PC outlives a switch away and back, and the other account's sign-out; neither account
/// sees the other's.
#[test]
fn account_switch_keeps_each_accounts_unsaved_work() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.keep_a_draft("typed by A");
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    assert_eq!(pc.draft(), None, "A's is not B's");
    pc.keep_a_draft("typed by B");

    pc.engine.switch_account(A).unwrap();
    assert_eq!(pc.draft().as_deref(), Some("typed by A"));
    pc.engine.switch_account(B).unwrap();
    assert_eq!(pc.draft().as_deref(), Some("typed by B"));

    pc.engine.sign_out_keeping_local_data().unwrap();
    pc.engine.switch_account(A).unwrap();
    assert_eq!(pc.draft().as_deref(), Some("typed by A"));
}

/// Signing out of an account that waits deletes the unsaved work that waits with it.
#[test]
fn account_switch_signing_out_of_a_parked_account_deletes_its_unsaved_work() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.keep_a_draft("typed by A");
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);

    pc.engine.sign_out_parked_account(A).unwrap();

    let folder = pc.engine.config.state_dir.join("office-recovery");
    assert_eq!(std::fs::read_dir(folder).map_or(0, |entries| entries.count()), 0);
}

/// Something typed while the switch stops sync refuses it: asked again before the session is parked.
#[test]
fn account_switch_an_edit_made_while_it_runs_refuses_it() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    // Nothing at the first question, one editor at the second.
    let asked = AtomicUsize::new(0);
    pc.engine.set_office_unsaved_probe(Arc::new(move || asked.fetch_add(1, Ordering::SeqCst).min(1)));
    assert_eq!(pc.engine.add_another_account(), Err(SwitchRefused::UnsavedEdits));
    assert_eq!(pc.listed(), vec![(A.to_string(), true)]);
    assert!(pc.engine.has_session(), "still signed in");
}

/// A waits in the list and B is in use; A signs out while the credential store removes no key.
fn a_signed_out_with_its_key_kept() -> Pc {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    pc.engine.stores.refuse_key_deletes(true);
    assert_eq!(pc.engine.sign_out_parked_account(A), Ok(()));
    assert_eq!(pc.listed(), vec![(B.to_string(), true)], "A left the list");
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "the store kept A's key");
    assert!(pc.note().exists());
    pc
}

impl Pc {
    fn note(&self) -> std::path::PathBuf {
        self.engine.config.state_dir.join("accounts-to-forget")
    }
}

/// While the store does not let the session token go, a waiting account keeps everything; afterwards it signs out.
#[test]
fn account_switch_a_refused_sign_out_of_a_waiting_account_changes_nothing() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    let items = pc.engine.stores.len();
    pc.engine.stores.refuse_token_deletes(true);

    assert_eq!(pc.engine.sign_out_parked_account(A), Err(SwitchRefused::Store));
    assert_eq!(pc.engine.stores.len(), items);
    assert_eq!(pc.listed(), vec![(B.to_string(), true), (A.to_string(), false)], "A still waits");
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "with its key");
    assert!(!pc.note().exists());

    pc.engine.stores.refuse_token_deletes(false);
    assert_eq!(pc.engine.sign_out_parked_account(A), Ok(()));
    assert_eq!(pc.kept_key(A), None);
}

/// The token went, the key stayed and no note could be written: the answer says it is unfinished, and the same press
/// finishes it later.
#[test]
fn account_switch_a_sign_out_that_stopped_part_way_says_so() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    // The note is written here first, then renamed: a folder in its place refuses it.
    let in_the_way = pc.engine.config.state_dir.join("accounts-to-forget.new");
    std::fs::create_dir_all(&in_the_way).unwrap();
    pc.engine.stores.refuse_key_deletes(true);

    assert_eq!(pc.engine.sign_out_parked_account(A), Err(SwitchRefused::StoreHalfway));
    assert_eq!(pc.engine.switch_account(A), Err(SwitchRefused::NotOnThisPc), "its token is gone");
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()));

    std::fs::remove_dir(&in_the_way).unwrap();
    pc.engine.stores.refuse_key_deletes(false);
    assert_eq!(pc.engine.sign_out_parked_account(A), Ok(()));
    assert_eq!(pc.kept_key(A), None);
}

#[test]
fn only_a_refusal_that_touched_nothing_says_so() {
    for why in [
        SwitchRefused::NotOnThisPc,
        SwitchRefused::UnsavedEdits,
        SwitchRefused::EngineStillRunning,
        SwitchRefused::CurrentUnknown,
        SwitchRefused::Store,
        SwitchRefused::StoreHalfway,
    ] {
        assert_eq!(why.words().contains("Nothing was changed"), why == SwitchRefused::Store, "{}", why.kind());
    }
}

/// The next start removes the key the store kept; the account in use is untouched.
#[test]
fn account_switch_the_next_start_removes_what_the_store_kept() {
    let pc = a_signed_out_with_its_key_kept();

    pc.engine.restore();
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()), "refused again");
    assert!(pc.note().exists(), "the note waits for the next start");

    pc.engine.stores.refuse_key_deletes(false);
    pc.engine.restore();
    assert_eq!(pc.kept_key(A), None);
    assert!(!pc.note().exists());
    assert_eq!(pc.token(), Some(format!("token-of-{B}")));
    assert_eq!(pc.working_key(), Some(B_KEY.to_vec()));
    assert_eq!(pc.kept_key(B), Some(B_KEY.to_vec()));
}

/// A signs in again before the next start: its key stays.
#[test]
fn account_switch_an_account_that_signed_in_again_keeps_its_key() {
    let pc = a_signed_out_with_its_key_kept();
    pc.engine.stores.refuse_key_deletes(false);
    pc.engine.add_another_account().unwrap();
    pc.engine.drop_account_to_forget(A);
    assert!(!pc.note().exists());
    pc.first_sign_in(A, &A_KEY);

    pc.engine.restore();

    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()));
    assert_eq!(pc.working_key(), Some(A_KEY.to_vec()));
}

/// A note that names the account in use only goes.
#[test]
fn account_switch_a_note_never_takes_the_key_of_the_account_in_use() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    assert!(pc.engine.note_account_to_forget(A));

    pc.engine.restore();

    assert_eq!(pc.token(), Some(format!("token-of-{A}")));
    assert_eq!(pc.working_key(), Some(A_KEY.to_vec()));
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()));
    assert!(!pc.note().exists());
}

/// A note that names an account waiting with its session only goes: it still switches in.
#[test]
fn account_switch_a_note_never_takes_the_key_of_an_account_that_waits() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    assert!(pc.engine.note_account_to_forget(A));

    pc.engine.restore();

    assert!(!pc.note().exists());
    let gate = pc.engine.switch_account(A).unwrap();
    pc.is_current_without_the_twelve_words(A, &A_KEY, gate);
}

/// Without a note a start removes nothing.
#[test]
fn account_switch_a_start_without_a_note_changes_nothing() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.add_another_account().unwrap();
    pc.first_sign_in(B, &B_KEY);
    let items = pc.engine.stores.len();

    pc.engine.restore();

    assert_eq!(pc.engine.stores.len(), items);
    assert_eq!(pc.listed(), vec![(B.to_string(), true), (A.to_string(), false)]);
    assert_eq!(pc.kept_key(A), Some(A_KEY.to_vec()));
    assert_eq!(pc.kept_key(B), Some(B_KEY.to_vec()));
    assert!(!pc.note().exists());
}

/// The sign-out of the account in use that the store broke off says so, and Try again finishes it.
#[test]
fn account_switch_a_sign_out_that_broke_off_is_finished_by_try_again() {
    let pc = Pc::new();
    pc.first_sign_in(A, &A_KEY);
    pc.engine.stores.refuse_key_deletes(true);
    assert!(pc.engine.sign_out_keeping_local_data().is_err());
    assert_eq!(pc.engine.gate(), GateState::KeyStoreUnavailable);
    assert!(pc.engine.sign_out_is_unfinished());

    pc.engine.stores.refuse_key_deletes(false);
    assert_eq!(pc.engine.recheck_gate(), GateState::SignedOut);
    assert!(!pc.engine.sign_out_is_unfinished());
    assert_eq!(pc.working_key(), None);
    assert_eq!(pc.kept_key(A), None);
}
