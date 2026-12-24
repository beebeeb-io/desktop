//! w26-account-switch (v5 bug 6), at the engine: account A signed out of this PC (its local data stays, bound to it,
//! as a sign-out keeps it) and account B starts sync. B must start clean and never see A's names; whatever of A's
//! needs a person's answer (a queued change, a file of unknown content), or cannot be compared by user id, keeps the
//! refusal with every row and file as it was. The sync folder's items go through the port, here a fake. Every name is
//! invented.

use super::*;
use crate::config::DesktopConfig;

/// A name of account A's that account B must never see, in a row or on disk.
const A_NAME: &str = "Secret plans of A.docx";

/// What the fake does when the engine asks it to remove A's items from the sync folder.
#[derive(Clone, Copy, PartialEq)]
enum Removal {
    /// Delete every item under the folder (a fake of the Windows purge).
    Works,
    /// Refuse, deleting nothing.
    Fails,
}

/// Windows' answers as the account switch needs them: nobody's folder, a registration that refuses with [`CODE`] (so a
/// start that got past the binding is seen without an engine), and a removal that counts its asks.
struct SwitchPort {
    removal: Removal,
    removals: AtomicU32,
    registers: AtomicU32,
    /// w28: a file a person drops at `(path, bytes)` right after the engine was told nothing is there, before the
    /// removal runs (the window between the check and the purge).
    dropped_after_the_check: std::sync::Mutex<Option<(String, Vec<u8>)>>,
}

impl SwitchPort {
    fn new(removal: Removal) -> Self {
        Self {
            removal,
            removals: AtomicU32::new(0),
            registers: AtomicU32::new(0),
            dropped_after_the_check: std::sync::Mutex::new(None),
        }
    }
}

impl SyncRootPort for SwitchPort {
    fn registration(&self, _folder: &Path) -> Registration {
        Registration::Nobody
    }
    fn register(&self, _folder: &Path) -> Result<(), Option<i32>> {
        self.registers.fetch_add(1, Ordering::SeqCst);
        Err(Some(CODE))
    }
    fn engine_lock_held(&self, _state_dir: &Path) -> bool {
        false
    }
    /// A fake of Windows' answer: an item that is there with bytes in it.
    fn may_hold_bytes(&self, folder: &Path, path: &str) -> bool {
        let answer = std::fs::metadata(folder.join(path)).is_ok_and(|item| item.len() > 0);
        let mut dropped = self.dropped_after_the_check.lock().unwrap();
        if dropped.as_ref().is_some_and(|(at, _)| at == path) {
            let (at, bytes) = dropped.take().unwrap();
            std::fs::write(folder.join(at), bytes).unwrap();
        }
        answer
    }
    /// A fake of the Windows purge's contract (w28): it refuses, deleting nothing, when an item is at a path of
    /// `unasked` (the engine was told nothing was there, so whatever is now is not the first account's to delete);
    /// otherwise it deletes every item under the folder.
    fn remove_synced_items(&self, _db: &StateDb, folder: &Path, unasked: &[String]) -> Result<(), String> {
        self.removals.fetch_add(1, Ordering::SeqCst);
        if self.removal == Removal::Fails {
            return Err("refused".to_string());
        }
        if unasked.iter().any(|path| folder.join(path.trim_start_matches('/')).symlink_metadata().is_ok()) {
            return Err("an item that was not there".to_string());
        }
        for entry in std::fs::read_dir(folder).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
            } else {
                std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
}

/// This PC after A synced and signed out: A's rows (the server named them), one of them on disk, A recorded as the
/// owner. Nothing is queued.
fn a_signed_out(pc: &Pc, owner: &Identity) {
    let db = pc.db();
    row(&db, IDS[0], A_NAME, false, 3);
    row(&db, IDS[1], "Taxes 2026", true, 3);
    db.set_owner(owner).unwrap();
    drop(db);
    // A row synced the usual way knows its content; a bare row is a file of unknown content (the guarded set).
    rusqlite::Connection::open(pc.state_db())
        .unwrap()
        .execute("UPDATE files SET local_hash = 'h', fetched_min_version = 0 WHERE item_kind = 'file'", [])
        .unwrap();
    std::fs::write(pc.root().join(A_NAME), b"ten bytes!").unwrap();
    std::fs::create_dir_all(pc.root().join("Taxes 2026")).unwrap();
}

fn start_with(pc: &Pc, port: &SwitchPort) -> Result<crate::app::SyncStart, SyncStartRefused> {
    pc.engine.start_sync_with(pc.root(), port)
}

fn nothing_of_a_left(pc: &Pc) {
    let rows = pc.contents().join("\n");
    assert!(!rows.contains(A_NAME) && !rows.contains("Taxes 2026"), "A's names in B's rows:\n{rows}");
    assert_eq!(listing(&pc.root()), Vec::<String>::new(), "A's items are gone from the folder");
}

/// The bug itself: B signs in over A's data and gets past the binding, to the registration, with A's rows and items
/// gone and B recorded as the owner.
#[test]
fn a_second_account_starts_clean_and_never_sees_the_first_ones_names() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    assert_eq!(port.removals.load(Ordering::SeqCst), 1);
    assert_eq!(port.registers.load(Ordering::SeqCst), 1, "the start went on to the registration");
    assert_eq!(pc.db().owner().unwrap(), Some(other()), "B owns the local data now");
    nothing_of_a_left(&pc);
}

/// A queued change of A's that is no item in the folder (a rename) needs A's answer: nothing is removed, B stays
/// refused, every row and file as it was. (A queued edit or new file is the person's to keep aside: RC2-5.)
#[test]
fn a_queued_change_of_the_first_account_keeps_the_refusal_and_deletes_nothing() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    pc.db()
        .enqueue_operation(&PendingOperation {
            base_version: Some(3),
            ..queued("op-rename", OperationKind::RenameFile, IDS[0], None)
        })
        .unwrap();
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    assert_eq!(port.removals.load(Ordering::SeqCst), 0);
    assert_eq!(port.registers.load(Ordering::SeqCst), 0);
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// A file of unknown content is never deleted unasked (sign-out's D11 rule): the same refusal.
#[test]
fn a_file_of_unknown_content_keeps_the_refusal_and_deletes_nothing() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    pc.db().put_unknown_orphan(A_NAME, IDS[0], false).unwrap();
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    assert_eq!(port.removals.load(Ordering::SeqCst), 0);
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// A name of A's the database lists with no agreed content (a document made in the app: the row is there, the folder
/// holds no bytes of it).
const A_MADE_IN_THE_APP: &str = "Budget of A.docx";

/// w27 (the Windows test machine: a document A made in the app kept B out, "guarded file"): a file of unknown content with no bytes on
/// this PC holds nothing a person could lose, so it does not keep B out. It goes with A's other rows.
#[test]
fn a_file_of_unknown_content_with_no_bytes_on_this_pc_does_not_keep_the_second_account_out() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    row(&pc.db(), IDS[2], A_MADE_IN_THE_APP, false, 1);
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    assert_eq!(port.removals.load(Ordering::SeqCst), 1);
    assert_eq!(pc.db().owner().unwrap(), Some(other()), "B owns the local data now");
    assert!(!pc.contents().join("\n").contains(A_MADE_IN_THE_APP), "A's name is in B's rows");
    nothing_of_a_left(&pc);
}

/// w28 (the window w27 left): a file made at a guarded path after the check said "no bytes" and before the removal
/// is not A's synced item. The removal refuses, B stays refused, and the file keeps every byte.
#[test]
fn a_file_made_between_the_check_and_the_removal_survives_and_the_second_account_is_refused() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    row(&pc.db(), IDS[2], A_MADE_IN_THE_APP, false, 1);
    let contents = pc.contents();
    let mut files = listing(&pc.root());
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);
    *port.dropped_after_the_check.lock().unwrap() = Some((A_MADE_IN_THE_APP.to_string(), b"typed by B just now".to_vec()));

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    assert_eq!(port.removals.load(Ordering::SeqCst), 1, "the removal was asked, and refused");
    assert_eq!(port.registers.load(Ordering::SeqCst), 0);
    assert_eq!(
        std::fs::read(pc.root().join(A_MADE_IN_THE_APP)).unwrap(),
        b"typed by B just now",
        "the file made during the switch is untouched"
    );
    assert_eq!(pc.db().owner().unwrap(), Some(owner()), "no row was cleared");
    assert_eq!(pc.contents(), contents);
    files.push(A_MADE_IN_THE_APP.to_string());
    files.sort();
    let mut now = listing(&pc.root());
    now.sort();
    assert_eq!(now, files, "nothing else was removed either");
}

/// w29 (the Windows test machine: A's old CLI-replaced files, never opened here, kept B out 5/5): a file of unknown content whose item
/// is there but holds no bytes (a cloud placeholder nothing was fetched into) is a synced item like any other. The
/// removal is asked to delete it, and B starts.
#[test]
fn a_file_of_unknown_content_that_is_an_empty_placeholder_goes_with_the_rest() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    row(&pc.db(), IDS[2], A_MADE_IN_THE_APP, false, 1);
    std::fs::write(pc.root().join(A_MADE_IN_THE_APP), b"").unwrap();
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    assert_eq!(pc.db().owner().unwrap(), Some(other()), "B owns the local data now");
    nothing_of_a_left(&pc);
}

/// The same row with bytes in the folder may be A's unsent edit: never deleted unasked (D11). B stays refused, every
/// row and file as it was.
#[test]
fn a_file_of_unknown_content_with_bytes_on_this_pc_keeps_the_refusal_and_deletes_nothing() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    row(&pc.db(), IDS[2], A_MADE_IN_THE_APP, false, 1);
    std::fs::write(pc.root().join(A_MADE_IN_THE_APP), b"typed by A, not sent").unwrap();
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::UnsentFileOfAnotherAccount));

    assert_eq!(port.removals.load(Ordering::SeqCst), 0);
    assert_eq!(port.registers.load(Ordering::SeqCst), 0);
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// Only two user ids that differ prove another account: an owner recorded by an email alone is task 2267's case (the
/// proof, nothing deleted).
#[test]
fn an_owner_known_by_email_alone_is_never_removed() {
    let pc = Pc::new();
    a_signed_out(&pc, &Identity::new(None, Some("owner@example.eu")));
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    assert_eq!(port.removals.load(Ordering::SeqCst), 0);
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// A removal the folder refuses leaves A's owner in place: B stays refused, no row is cleared.
#[test]
fn a_removal_that_fails_keeps_the_refusal_and_the_owner() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Fails);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    assert_eq!(port.removals.load(Ordering::SeqCst), 1);
    assert_eq!(port.registers.load(Ordering::SeqCst), 0);
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// A signs back in: the data is A's own, nothing is removed, the start goes on.
#[test]
fn the_same_account_signing_back_in_keeps_everything() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    let (contents, files) = (pc.contents(), listing(&pc.root()));
    pc.sign_in(&owner());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    assert_eq!(port.removals.load(Ordering::SeqCst), 0);
    assert_eq!(pc.contents(), contents);
    assert_eq!(listing(&pc.root()), files);
}

/// A chosen backup folder with its tag, as `app::bindings::backup_folders` makes one.
fn chosen(name: &str, owner: &Identity) -> crate::backup::sources::ChosenFolder {
    crate::backup::sources::ChosenFolder {
        name: name.to_string(),
        path: PathBuf::from(format!("C:/Invented/{name}")),
        owner: crate::app::bindings::backup_folders::owner_tag(owner),
        folder_id: Some(format!("folder-of-{name}")),
    }
}

/// desktop.toml as a session leaves it: `who`'s chosen folder (with its switch), its selective-sync ids, and the address
/// the sign-in form prefills.
fn settings_of(who: &Identity, name: &str) {
    let path = DesktopConfig::path_for(&TEST).unwrap();
    DesktopConfig::update_at(&path, |config| {
        config.backup_chosen_folders.push(chosen(name, who));
        config.known_folder_backup.push(format!("custom:{name}"));
        config.excluded_folder_ids = Some(vec![format!("vault-folder-of-{name}")]);
        config.last_signed_in_email = who.email.clone();
        (true, ())
    })
    .unwrap();
}

fn settings_now() -> DesktopConfig {
    DesktopConfig::load_for(&TEST).unwrap()
}

/// The account's vault ids and address in desktop.toml go with its data; its chosen backup folders and their switches
/// stay, tagged as its own (S13: it finds them on again), and every entry of B's own stays.
#[test]
fn the_first_accounts_folder_backups_stay_when_its_data_goes() {
    let a = Identity::new(Some("user-w27-settings-a"), Some("w27-settings-a@example.eu"));
    let b = Identity::new(Some("user-w27-settings-b"), Some("w27-settings-b@example.eu"));
    let pc = Pc::new();
    a_signed_out(&pc, &a);
    settings_of(&a, "w27-a-photos");
    let path = DesktopConfig::path_for(&TEST).unwrap();
    DesktopConfig::update_at(&path, |config| {
        config.backup_chosen_folders.push(chosen("w27-b-music", &b));
        config.known_folder_backup.push("custom:w27-b-music".to_string());
        (true, ())
    })
    .unwrap();
    pc.sign_in(&b);
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    let config = settings_now();
    let names: Vec<&str> = config.backup_chosen_folders.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"w27-a-photos"), "A's chosen folder stays in desktop.toml: {names:?}");
    assert!(names.contains(&"w27-b-music"), "B's own chosen folder stays: {names:?}");
    assert!(config.backup_enabled_for(Some(&a), "custom:w27-a-photos"), "A's switch stays");
    assert!(config.backup_enabled_for(Some(&b), "custom:w27-b-music"), "B's switch stays");
    assert!(!config.backup_enabled_for(Some(&b), "custom:w27-a-photos"), "A's switch is not B's");
    assert_ne!(config.last_signed_in_email.as_deref(), Some("w27-settings-a@example.eu"), "A's address stays");
}

/// An account whose work waits for a person keeps its entries in desktop.toml as it keeps everything else.
#[test]
fn a_refused_switch_keeps_the_first_accounts_entries_in_the_settings_file() {
    let a = Identity::new(Some("user-w27-kept-a"), Some("w27-kept-a@example.eu"));
    let pc = Pc::new();
    a_signed_out(&pc, &a);
    pc.db().put_unknown_orphan(A_NAME, IDS[0], false).unwrap();
    settings_of(&a, "w27-kept-photos");
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData));

    let names: Vec<String> = settings_now().backup_chosen_folders.into_iter().map(|f| f.name).collect();
    assert!(names.iter().any(|name| name == "w27-kept-photos"), "{names:?}");
}

/// w28's the Windows test machine probe, at the engine with the REAL Windows port (the purge, the exclusive handles, NTFS): the same
/// switch as above, but the file a person makes lands inside the real window between the check and the purge, in a
/// folder the purge walks. Windows only (the unit run on the Windows test machine reaches it).
#[cfg(target_os = "windows")]
mod real_purge {
    use super::*;
    use crate::sync_root_port::OsSyncRoots;

    const FOLDER: &str = "Plans of A";
    const MADE_IN_THE_APP: &str = "Plans of A/Budget of A.docx";

    /// The OS's own answers (`OsSyncRoots`), but for a file dropped at `MADE_IN_THE_APP` the moment the check has
    /// answered "nothing is there": exactly what a person's save does between the check and the purge.
    struct DropsAfterTheCheck {
        os: OsSyncRoots,
        drop_bytes: &'static [u8],
        dropped: AtomicU32,
        registers: AtomicU32,
    }

    impl SyncRootPort for DropsAfterTheCheck {
        fn registration(&self, _folder: &Path) -> Registration {
            Registration::Nobody
        }
        fn register(&self, _folder: &Path) -> Result<(), Option<i32>> {
            self.registers.fetch_add(1, Ordering::SeqCst);
            Err(Some(CODE))
        }
        fn engine_lock_held(&self, _state_dir: &Path) -> bool {
            false
        }
        fn may_hold_bytes(&self, folder: &Path, path: &str) -> bool {
            let answer = self.os.may_hold_bytes(folder, path);
            if !answer && path.trim_start_matches('/') == MADE_IN_THE_APP && self.dropped.fetch_add(1, Ordering::SeqCst) == 0 {
                std::fs::write(folder.join(MADE_IN_THE_APP), self.drop_bytes).unwrap();
            }
            answer
        }
        fn remove_synced_items(&self, db: &StateDb, folder: &Path, unasked: &[String]) -> Result<(), String> {
            self.os.remove_synced_items(db, folder, unasked)
        }
    }

    #[test]
    fn a_file_dropped_in_the_folder_during_the_switch_survives_and_the_second_account_is_refused() {
        let pc = Pc::new();
        let db = pc.db();
        row(&db, IDS[1], FOLDER, true, 3);
        row(&db, IDS[2], MADE_IN_THE_APP, false, 1);
        db.set_owner(&owner()).unwrap();
        drop(db);
        std::fs::create_dir(pc.root().join(FOLDER)).unwrap();
        let contents = pc.contents();
        pc.sign_in(&other());
        let port = DropsAfterTheCheck {
            os: OsSyncRoots::new(&crate::identity::TEST),
            drop_bytes: b"made during the switch",
            dropped: AtomicU32::new(0),
            registers: AtomicU32::new(0),
        };

        let started = pc.engine.start_sync_with(pc.root(), &port);

        assert_eq!(port.dropped.load(Ordering::SeqCst), 1, "the file was dropped after the check");
        assert_eq!(
            std::fs::read(pc.root().join(MADE_IN_THE_APP)).unwrap(),
            b"made during the switch",
            "the file made during the switch keeps every byte"
        );
        assert!(pc.root().join(FOLDER).is_dir());
        assert_eq!(started, Err(SyncStartRefused::OtherAccountsData), "the second account is refused");
        assert_eq!(port.registers.load(Ordering::SeqCst), 0);
        assert_eq!(pc.db().owner().unwrap(), Some(owner()), "no row was cleared");
        assert_eq!(pc.contents(), contents);
    }
}

/// dc-014: the share pins and the guide mark a sign-out keeps, of A, of a third account C on this PC, and A's vault key
/// with A's tag (a token-only sign-in of B leaves it: `key_owner::remove_foreign_key`).
mod account_switch_order {
    use super::*;
    use crate::keychain::SecretBytes;

    const C_ID: &str = "user-dc014-third";

    fn pins_of(pc: &Pc, who: &str) -> Vec<String> {
        let conn = rusqlite::Connection::open(pc.state_db()).unwrap();
        let mut rows = conn
            .prepare("SELECT key FROM sync_state WHERE key LIKE 'share_%' OR key LIKE 'guide_done:%' ORDER BY key")
            .unwrap();
        let keys: Vec<String> = rows.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        keys.into_iter().filter(|key| key.contains(who)).collect()
    }

    /// A signed out with its settings, pins and key on this PC, and C's pins beside them; B signed in.
    fn a_left_everything(pc: &Pc, a: &Identity) {
        a_signed_out(pc, a);
        settings_of(a, &photos(a));
        let db = pc.db();
        for id in [a.user_id.clone().unwrap(), C_ID.to_string()] {
            db.set_share_sealed_key(&id, "invite-1", "aa").unwrap();
            db.set_share_offered_key(&id, "invite-2", "bb").unwrap();
            db.set_guide_done(&id).unwrap();
        }
        drop(db);
        let vault = pc.engine.vault();
        vault.store_wrapped_master_key(SecretBytes::new_master_key(&[0xA1; 32])).unwrap();
        vault.bind_vault_key_owner(a.user_id.as_deref().unwrap()).unwrap();
        assert_eq!(pins_of(pc, a.user_id.as_deref().unwrap()).len(), 3);
        pc.sign_in(&other());
    }

    /// desktop.toml is one file for every test: each test has its own A, and so its own folder name.
    fn photos(a: &Identity) -> String {
        format!("{}-photos", a.user_id.as_deref().unwrap())
    }

    fn a_photos_in_settings(a: &Identity) -> bool {
        settings_now().backup_chosen_folders.iter().any(|f| f.name == photos(a))
    }

    /// The red test of the clear: it fails (the database refuses its last write, as a locked file would), so B is
    /// refused and A's settings, A's pins, every other account's pins and A's key are exactly as they were.
    #[test]
    fn a_clear_that_fails_leaves_the_first_accounts_settings_pins_and_key() {
        let a = Identity::new(Some("user-dc014-failed-a"), Some("dc014-failed-a@example.eu"));
        let pc = Pc::new();
        a_left_everything(&pc, &a);
        rusqlite::Connection::open(pc.state_db())
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER dc014_locked BEFORE INSERT ON sync_state WHEN NEW.key = 'finder_domain_gone'
                 BEGIN SELECT RAISE(ABORT, 'locked'); END;",
            )
            .unwrap();
        let port = SwitchPort::new(Removal::Works);

        assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::OtherAccountsData), "B is refused, with words");

        assert_eq!(pc.db().owner().unwrap(), Some(a.clone()), "A still owns the local data");
        assert!(a_photos_in_settings(&a), "A's settings stay");
        assert_eq!(pins_of(&pc, a.user_id.as_deref().unwrap()).len(), 3, "A's pins stay");
        assert_eq!(pins_of(&pc, C_ID).len(), 3, "C's pins stay");
        assert_eq!(pc.engine.vault().vault_key_owner().unwrap(), a.user_id.clone(), "A's key stays");
    }

    /// A clean switch forgets A's pins and A's key, and only A's: C's pins stay. A's folder backups stay.
    #[test]
    fn a_clean_switch_forgets_only_the_first_accounts_rows_and_its_key() {
        let a = Identity::new(Some("user-dc014-clean-a"), Some("dc014-clean-a@example.eu"));
        let pc = Pc::new();
        a_left_everything(&pc, &a);
        let port = SwitchPort::new(Removal::Works);

        assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

        assert_eq!(pc.db().owner().unwrap(), Some(other()));
        assert!(a_photos_in_settings(&a), "A's chosen folder stays, tagged as its own (S13)");
        assert_eq!(pins_of(&pc, a.user_id.as_deref().unwrap()), Vec::<String>::new(), "A's pins go");
        assert_eq!(pins_of(&pc, C_ID).len(), 3, "another account's pins stay");
        assert_eq!(pc.engine.vault().vault_key_owner().unwrap(), None, "A's key goes, last");
        assert!(!pc.engine.vault().has_vault_key().unwrap_or(false));
    }
}

/// Review e1-app 2: a cached copy of A's that cannot be deleted (here a directory under the cache root, which
/// `remove_file` refuses) keeps A's owner record and rows: B stays refused and A's rows still name their copy, so a
/// later start tries the delete again.
#[test]
fn a_cached_copy_that_cannot_be_deleted_keeps_the_owner_record() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    let stuck = crate::local_state::disposable_cache_roots(&TEST)
        .into_iter()
        .next()
        .unwrap()
        .join(format!("a-switch-stuck-{}", std::process::id()));
    std::fs::create_dir_all(stuck.join("held")).unwrap();
    std::fs::write(stuck.join("held").join("x"), b"x").unwrap();
    rusqlite::Connection::open(pc.state_db())
        .unwrap()
        .execute("UPDATE files SET cache_path = ?1 WHERE file_id = ?2", rusqlite::params![stuck.to_str().unwrap(), IDS[0]])
        .unwrap();
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    let started = start_with(&pc, &port);

    let _ = std::fs::remove_dir_all(&stuck);
    assert!(started.is_err() && !matches!(started, Err(SyncStartRefused::RegistrationFailed { .. })), "{started:?}");
    assert_eq!(pc.db().owner().unwrap(), Some(owner()), "A's owner record stays");
    assert!(pc.contents().join("\n").contains(A_NAME), "A's rows stay");
}

#[path = "own_data_start_backup_owner_tests.rs"]
mod backup_owner;

/// The first account has an item in its Trash (its row says so, nothing is queued for it): the second account starts
/// clean, as over any other synced row.
#[test]
fn an_item_in_the_first_accounts_trash_keeps_nobody_out() {
    let pc = Pc::new();
    a_signed_out(&pc, &owner());
    rusqlite::Connection::open(pc.state_db())
        .unwrap()
        .execute("UPDATE files SET status = 'trashing' WHERE item_kind = 'file'", [])
        .unwrap();
    pc.sign_in(&other());
    let port = SwitchPort::new(Removal::Works);

    assert_eq!(start_with(&pc, &port), Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) }));

    assert_eq!(pc.db().owner().unwrap(), Some(other()), "B owns the local data now");
    nothing_of_a_left(&pc);
}
