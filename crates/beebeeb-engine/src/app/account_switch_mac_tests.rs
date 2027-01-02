//! The account switch where the synced files are in the system's own storage (a Mac's File Provider domain), at the
//! engine: account A signed out and B starts. The port is a fake of that system, so this runs on every OS. Every name
//! is invented.

use super::*;
use crate::account_binding::DiscardRefused;
use crate::app::{KeptFromLostFolder, LostFolderWord};

/// A Finder location that can be taken out, or cannot; nothing is ever in the sync folder.
struct MacPort {
    stays: bool,
    asked: AtomicU32,
}

impl MacPort {
    fn new(stays: bool) -> Self {
        Self { stays, asked: AtomicU32::new(0) }
    }
}

impl SyncRootPort for MacPort {
    fn registration(&self, _folder: &Path) -> Registration {
        Registration::Nobody
    }
    fn register(&self, _folder: &Path) -> Result<(), Option<i32>> {
        Err(Some(CODE))
    }
    fn engine_lock_held(&self, _state_dir: &Path) -> bool {
        false
    }
    fn items_are_in_system_storage(&self) -> bool {
        true
    }
    fn remove_synced_items(&self, _db: &StateDb, _folder: &Path, _unasked: &[String]) -> Result<(), String> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if self.stays { Err("it stays".into()) } else { Ok(()) }
    }
}

const STARTED: Result<crate::app::SyncStart, SyncStartRefused> =
    Err(SyncStartRefused::RegistrationFailed { code: Some(CODE) });

/// A synced two files and signed out; one is in its Trash. B signs in.
fn a_signed_out(pc: &Pc) {
    let db = pc.db();
    row(&db, IDS[0], "Notes of A.txt", false, 3);
    row(&db, IDS[1], "Old of A.txt", false, 3);
    db.set_owner(&owner()).unwrap();
    drop(db);
    execute(pc, &format!("UPDATE files SET status = 'trashing' WHERE file_id = '{}'", IDS[1]));
    pc.sign_in(&other());
}

fn execute(pc: &Pc, sql: &str) {
    rusqlite::Connection::open(pc.state_db()).unwrap().execute(sql, []).unwrap();
}

/// An edit Finder handed over that was never sent: its only bytes are the staged copy.
fn an_unsent_edit(pc: &Pc, bytes: &[u8]) -> PathBuf {
    let staged = crate::local_state::disposable_cache_roots(&TEST)
        .into_iter()
        .next()
        .unwrap()
        // A folder of its own: a start in another test settles the notes in the folders its rows name.
        .join(format!("switch-mac-{}-{}", std::process::id(), pc.temp.path().file_name().unwrap().to_string_lossy()))
        .join(pc.temp.path().file_name().unwrap());
    std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
    std::fs::write(&staged, bytes).unwrap();
    pc.db()
        .enqueue_operation(&PendingOperation {
            payload_path: Some(staged.to_string_lossy().into_owned()),
            base_version: Some(3),
            ..queued("op-mac-edit", OperationKind::UploadVersion, IDS[0], None)
        })
        .unwrap();
    execute(pc, "UPDATE operation_queue SET write_id = 'w-mac', write_origin = 'minted'");
    staged
}

fn a_rename(pc: &Pc) {
    pc.db()
        .enqueue_operation(&queued("op-mac-rename", OperationKind::RenameFile, IDS[0], None))
        .unwrap();
}

#[test]
fn with_nothing_unsent_the_second_account_starts_and_the_first_can_come_back() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let port = MacPort::new(false);

    assert_eq!(pc.engine.start_sync_with(pc.root(), &port), STARTED);

    assert_eq!(port.asked.load(Ordering::SeqCst), 1, "the location went first");
    assert_eq!(pc.db().owner().unwrap(), Some(other()));
    assert!(!pc.contents().join("\n").contains("of A"), "no name of A's is left");
    assert_eq!(pc.engine.lost_folder_word(), None, "nothing to tell");

    // The first account again: over the second's data, the same way.
    row(&pc.db(), IDS[2], "Notes of B.txt", false, 1);
    pc.sign_in(&owner());
    assert_eq!(pc.engine.start_sync_with(pc.root(), &port), STARTED);
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert!(!pc.contents().join("\n").contains("of B"));
}

/// While the location is there, or the system does not say, nothing of the first account's is touched.
#[test]
fn a_location_that_stays_changes_nothing() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A");
    let contents = pc.contents();
    let port = MacPort::new(true);

    assert_eq!(pc.engine.start_sync_with(pc.root(), &port), Err(SyncStartRefused::OtherAccountsData));
    assert_eq!(
        pc.engine.keep_aside_and_switch_with(pc.root(), &port),
        Err(DiscardRefused::KeepFailed)
    );

    assert_eq!(pc.contents(), contents);
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert_eq!(std::fs::read(&staged).unwrap(), b"typed by A");
}

/// Unsent work is asked about, and nothing of it moves before the person answered. Its own account signs in to it as
/// it was.
#[test]
fn unsent_changes_are_asked_about_and_stay_for_their_account() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A");
    let contents = pc.contents();
    let port = MacPort::new(false);

    assert_eq!(
        pc.engine.start_sync_with(pc.root(), &port),
        Err(SyncStartRefused::LeftoverFilesOfAnotherAccount)
    );

    assert_eq!(pc.contents(), contents);
    assert_eq!(std::fs::read(&staged).unwrap(), b"typed by A");
    pc.sign_in(&owner());
    assert_eq!(pc.engine.start_sync_with(pc.root(), &port), STARTED);
    assert!(pc.contents().join("\n").contains("op-mac-edit"), "it still waits to be sent");
}

/// "Keep them aside": the edit is in a new folder of the app's kept folder with its bytes, the person is told what was
/// kept and what could not be, and the second account's start goes on.
#[test]
fn keep_aside_copies_the_unsent_changes_tells_it_and_starts() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), kept_told_and_started);
}

fn kept_told_and_started() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A, never sent");
    a_rename(&pc);

    let done = pc.engine.keep_aside_and_switch_with(pc.root(), &MacPort::new(false)).unwrap();

    assert_eq!((done.kept, done.start), (1, STARTED));
    let all = pc.engine.config.state_dir.join(crate::sign_out::kept_names::KEPT_FOLDER_NAME);
    assert_eq!(done.kept_in.parent(), Some(&*all), "in the app's kept folder, never beside the private one");
    assert_eq!(std::fs::read(done.kept_in.join("Notes of A.txt")).unwrap(), b"typed by A, never sent");
    assert_eq!(
        pc.engine.lost_folder_word(),
        Some(LostFolderWord::Kept(KeptFromLostFolder {
            files: 1,
            others: 1,
            sealed: 0,
            damaged: 0,
            in_place: 0,
            in_place_folder: None,
            folder: Some(done.kept_in.clone()),
            of_another_account: true,
        }))
    );
    // Told once, also when the app ends before the window could.
    let config = || crate::config::DesktopConfig::load_for(&TEST).unwrap();
    assert_eq!(config().kept_unsent_folder.as_deref(), done.kept_in.to_str());
    let word = pc.engine.lost_folder_word();
    *pc.engine.lost_folder.lock().unwrap() = None;
    pc.engine.recall_lost_folder_word();
    assert_eq!(pc.engine.lost_folder_word(), word);
    pc.engine.forget_lost_folder_word();
    pc.engine.recall_lost_folder_word();
    assert_eq!(pc.engine.lost_folder_word(), None);
    assert!(config().kept_unsent_folder.is_some(), "Settings still names it");
    assert!(!staged.exists(), "the staged copy went with the rows");
    assert_eq!(pc.db().owner().unwrap(), Some(other()));
    assert!(!pc.contents().join("\n").contains("op-mac"), "nothing of A's is sent for B");
}

/// The app stopped before an edit it had copied became a queued change. While its source holds the same bytes there is
/// nothing to ask; once it does not, the copy is asked about and kept like any other unsent edit.
#[test]
fn an_edit_that_never_reached_the_queue_is_kept_like_one_that_did() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        for source_changed in [false, true] {
            let pc = Pc::new();
            a_signed_out(&pc);
            let staged = an_unsent_edit(&pc, b"typed by A");
            let source = pc.temp.path().join("Letter of A.txt");
            std::fs::write(&source, b"typed by A").unwrap();
            pc.db()
                .track_staged_payload(&staged.to_string_lossy(), source.to_str(), false)
                .unwrap();
            execute(&pc, "DELETE FROM operation_queue");
            let port = MacPort::new(false);
            if !source_changed {
                assert_eq!(pc.engine.start_sync_with(pc.root(), &port), STARTED);
                assert!(!staged.exists());
                continue;
            }
            std::fs::write(&source, b"typed by B").unwrap();

            assert_eq!(
                pc.engine.start_sync_with(pc.root(), &port),
                Err(SyncStartRefused::LeftoverFilesOfAnotherAccount)
            );
            assert_eq!(std::fs::read(&staged).unwrap(), b"typed by A");

            let done = pc.engine.keep_aside_and_switch_with(pc.root(), &port).unwrap();
            assert_eq!((done.kept, done.start), (1, STARTED));
            assert_eq!(std::fs::read(done.kept_in.join("Letter of A.txt")).unwrap(), b"typed by A");
            assert!(!staged.exists());
            assert_eq!(pc.db().owner().unwrap(), Some(other()));
        }
    });
}

/// The start that throws the first account's data away also removes its database that was moved aside, whatever check of
/// the files on disk is still owed. One that is there while the first account's data stays is not looked at.
#[test]
fn the_first_accounts_database_moved_aside_goes_with_its_data() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let state_dir = pc.engine.config.state_dir.clone();
        let aside = state_dir.join("state.db.lost-folder");
        let db = StateDb::open(&aside).unwrap();
        row(&db, IDS[0], "Notes of A.txt", false, 3);
        db.set_owner(&owner()).unwrap();
        drop(db);
        crate::local_state::RebuiltCheck::owe(&state_dir).unwrap();
        let staged = an_unsent_edit(&pc, b"typed by A");

        let port = MacPort::new(false);
        assert_eq!(
            pc.engine.start_sync_with(pc.root(), &port),
            Err(SyncStartRefused::LeftoverFilesOfAnotherAccount)
        );
        assert!(aside.exists());

        let done = pc.engine.keep_aside_and_switch_with(pc.root(), &port).unwrap();
        assert_eq!((done.kept, done.start), (1, STARTED));
        assert!(!staged.exists());
        assert!(!aside.exists());
    });
}

/// The app ends, or the disk refuses, at the last step: the first account still owns its data, the copy that was made
/// stays, and the same answer finishes it later.
#[test]
fn a_clear_that_fails_leaves_the_data_with_its_owner_and_can_be_asked_again() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A");
    execute(
        &pc,
        "CREATE TRIGGER mac_locked BEFORE INSERT ON sync_state WHEN NEW.key = 'finder_domain_gone'
         BEGIN SELECT RAISE(ABORT, 'locked'); END",
    );
    let port = MacPort::new(false);

    assert_eq!(
        pc.engine.keep_aside_and_switch_with(pc.root(), &port),
        Err(DiscardRefused::KeepFailed)
    );
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    let all = pc.engine.config.state_dir.join(crate::sign_out::kept_names::KEPT_FOLDER_NAME);
    let first = std::fs::read_dir(&all).unwrap().next().unwrap().unwrap().path();
    assert_eq!(std::fs::read(first.join("Notes of A.txt")).unwrap(), b"typed by A", "the copy stays");
    assert_eq!(std::fs::read(&staged).unwrap(), b"typed by A", "and its account can still send it");

    execute(&pc, "DROP TRIGGER mac_locked");
    let done = pc.engine.keep_aside_and_switch_with(pc.root(), &port).unwrap();
    assert_eq!((done.kept, done.start), (1, STARTED));
    assert_eq!(pc.db().owner().unwrap(), Some(other()));
}

/// An edit whose staged copy no longer holds what was saved is still the only copy there is: it is kept as it is, with a
/// name that says so, and counted apart.
#[test]
fn a_damaged_copy_is_kept_as_it_is_and_counted_apart() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A, half of it");
    record_another_hash(&pc, &staged);

    let done = pc.engine.keep_aside_and_switch_with(pc.root(), &MacPort::new(false)).unwrap();

    assert_eq!(
        std::fs::read(done.kept_in.join("Notes of A (may be damaged).txt")).unwrap(),
        b"typed by A, half of it"
    );
    let Some(LostFolderWord::Kept(kept)) = pc.engine.lost_folder_word() else { panic!("it is told") };
    assert_eq!((kept.files, kept.damaged, kept.others), (0, 1, 0));
    assert_eq!(pc.db().owner().unwrap(), Some(other()));
}

/// One that cannot even be read stays with its account, and the question that opens again names it. The account's own
/// start forgets that.
#[test]
fn a_copy_that_cannot_be_read_changes_nothing_and_is_named() {
    let pc = Pc::new();
    a_signed_out(&pc);
    let staged = an_unsent_edit(&pc, b"typed by A");
    unreadable(&staged);
    let port = MacPort::new(false);

    assert_eq!(
        pc.engine.keep_aside_and_switch_with(pc.root(), &port),
        Err(DiscardRefused::KeepFailed)
    );

    let named = |pc: &Pc| match pc.engine.lost_folder_word() {
        Some(LostFolderWord::Unreadable(files)) => files.names,
        word => panic!("{word:?}"),
    };
    assert_eq!(named(&pc), ["Notes of A.txt"]);
    let printed = format!("{:?}", pc.engine.lost_folder_word());
    assert!(!printed.contains("Notes") && !printed.contains("switch-mac"), "no name or path in a log: {printed}");
    assert_eq!(pc.db().owner().unwrap(), Some(owner()));
    assert!(pc.contents().join("\n").contains("op-mac-edit"));
    assert!(staged.exists());
    assert_eq!(
        pc.engine.start_sync_with(pc.root(), &port),
        Err(SyncStartRefused::LeftoverFilesOfAnotherAccount)
    );
    assert_eq!(named(&pc), ["Notes of A.txt"]);
    pc.sign_in(&owner());
    assert_eq!(pc.engine.start_sync_with(pc.root(), &port), STARTED);
    assert_eq!(pc.engine.lost_folder_word(), None);
    std::fs::remove_dir(&staged).unwrap();
}

/// "Go on anyway": what can be read is kept, the switch goes on, and the one that could not is counted. Without the
/// question first, the same answer changes nothing.
#[test]
fn going_on_without_an_unreadable_copy_keeps_the_rest() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let staged = an_unsent_edit(&pc, b"typed by A");
        let other_file = staged.with_extension("new");
        std::fs::write(&other_file, b"a new file of A").unwrap();
        row(&pc.db(), IDS[2], "New of A.txt", false, 0);
        pc.db()
            .enqueue_operation(&PendingOperation {
                payload_path: Some(other_file.to_string_lossy().into_owned()),
                ..queued("op-mac-new", OperationKind::UploadFile, IDS[2], None)
            })
            .unwrap();
        unreadable(&staged);
        let port = MacPort::new(false);

        assert_eq!(
            pc.engine.keep_the_rest_and_switch_with(pc.root(), &port),
            Err(DiscardRefused::KeepFailed),
            "nobody was told of it yet"
        );
        assert_eq!(pc.db().owner().unwrap(), Some(owner()));

        let done = pc.engine.keep_the_rest_and_switch_with(pc.root(), &port).unwrap();

        assert_eq!(done.start, STARTED);
        assert_eq!(std::fs::read(done.kept_in.join("New of A.txt")).unwrap(), b"a new file of A");
        let Some(LostFolderWord::Kept(kept)) = pc.engine.lost_folder_word() else { panic!("it is told") };
        // The disk gives a folder no second name, so what was there was moved.
        assert_eq!((kept.files, kept.damaged, kept.others, kept.in_place), (1, 1, 0, 0));
        assert!(done.kept_in.join("Notes of A (may be damaged).txt").exists() && !staged.exists());
        assert_eq!(pc.db().owner().unwrap(), Some(other()));
    });
}

/// Another copy turns unreadable between two answers: it is asked about with the first one, and the next answer is about
/// both.
#[test]
fn an_answer_about_an_unreadable_copy_is_not_asked_again() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let staged = an_unsent_edit(&pc, b"typed by A");
        let other_file = staged.with_extension("new");
        std::fs::write(&other_file, b"a new file of A").unwrap();
        row(&pc.db(), IDS[2], "New of A.txt", false, 0);
        pc.db()
            .enqueue_operation(&PendingOperation {
                payload_path: Some(other_file.to_string_lossy().into_owned()),
                ..queued("op-mac-new", OperationKind::UploadFile, IDS[2], None)
            })
            .unwrap();
        let port = MacPort::new(false);
        let named = || match pc.engine.lost_folder_word() {
            Some(LostFolderWord::Unreadable(files)) => files.names,
            word => panic!("{word:?}"),
        };

        unreadable(&staged);
        assert_eq!(pc.engine.keep_aside_and_switch_with(pc.root(), &port), Err(DiscardRefused::KeepFailed));
        assert_eq!(named(), ["Notes of A.txt"]);
        assert!(matches!(pc.engine.lost_folder_word(), Some(LostFolderWord::Unreadable(files)) if files.other_files));

        unreadable(&other_file);
        assert_eq!(pc.engine.keep_the_rest_and_switch_with(pc.root(), &port), Err(DiscardRefused::KeepFailed));
        let mut both = named();
        both.sort();
        assert_eq!(both, ["New of A.txt", "Notes of A.txt"]);
        assert!(matches!(pc.engine.lost_folder_word(), Some(LostFolderWord::Unreadable(files)) if !files.other_files));
        assert_eq!(pc.db().owner().unwrap(), Some(owner()));

        let done = pc.engine.keep_the_rest_and_switch_with(pc.root(), &port).unwrap();

        assert_eq!(done.start, STARTED);
        let Some(LostFolderWord::Kept(kept)) = pc.engine.lost_folder_word() else { panic!("it is told") };
        assert_eq!((kept.files, kept.damaged, kept.others), (0, 2, 0));
        assert_eq!(pc.db().owner().unwrap(), Some(other()));
        assert!(!staged.exists() && !other_file.exists());
    });
}

/// The file cannot be moved either: it stays where it is, the person is told where, and no clean-up takes it, not at the
/// switch and not at a later start.
#[test]
fn an_unreadable_copy_that_cannot_be_moved_stays_and_is_told() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let staged = an_unsent_edit(&pc, b"typed by A");
        unreadable(&staged);
        // A file at the kept folder's place: no folder can be made for the copy.
        let all = pc.engine.config.state_dir.join(crate::sign_out::kept_names::KEPT_FOLDER_NAME);
        std::fs::write(&all, b"").unwrap();
        let port = MacPort::new(false);
        assert!(pc.engine.keep_aside_and_switch_with(pc.root(), &port).is_err());

        let done = pc.engine.keep_the_rest_and_switch_with(pc.root(), &port).unwrap();

        assert_eq!((done.kept, done.start), (0, STARTED));
        let word = pc.engine.lost_folder_word();
        let Some(LostFolderWord::Kept(kept)) = &word else { panic!("it is told") };
        assert_eq!((kept.files, kept.damaged, kept.others, kept.in_place), (0, 0, 0, 1));
        assert_eq!(kept.in_place_folder.as_deref(), staged.parent());
        assert_eq!(pc.db().owner().unwrap(), Some(other()));
        assert!(staged.exists() && crate::left_in_place::is_left(&staged));
        assert!(!crate::is_disposable_cache_path(&TEST, &staged), "no clean-up takes it");
        // Told also after a restart.
        *pc.engine.lost_folder.lock().unwrap() = None;
        pc.engine.recall_lost_folder_word();
        assert_eq!(pc.engine.lost_folder_word(), word);
        crate::left_in_place::forget(&staged);
        std::fs::remove_dir(&staged).unwrap();
    });
}

/// The rows could not be cleared after the file was moved: at the next start it is its account's again, where the row says.
#[test]
fn a_moved_copy_goes_back_when_the_data_stays() {
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let staged = an_unsent_edit(&pc, b"typed by A");
        unreadable(&staged);
        execute(
            &pc,
            "CREATE TRIGGER mac_locked BEFORE INSERT ON sync_state WHEN NEW.key = 'finder_domain_gone'
             BEGIN SELECT RAISE(ABORT, 'locked'); END",
        );
        let port = MacPort::new(false);
        assert!(pc.engine.keep_aside_and_switch_with(pc.root(), &port).is_err());
        assert_eq!(pc.engine.keep_the_rest_and_switch_with(pc.root(), &port), Err(DiscardRefused::KeepFailed));
        assert_eq!(pc.db().owner().unwrap(), Some(owner()));

        assert_eq!(
            pc.engine.start_sync_with(pc.root(), &port),
            Err(SyncStartRefused::LeftoverFilesOfAnotherAccount)
        );

        assert!(staged.exists() && !crate::left_in_place::is_left(&staged));
        std::fs::remove_dir(&staged).unwrap();
    });
}

/// A copy no program may read, but the disk can still name: it is in the kept folder with the same bytes.
#[cfg(unix)]
#[test]
fn a_copy_without_permission_is_kept_under_a_second_name() {
    use std::os::unix::fs::PermissionsExt;
    let settings = tempfile::tempdir().unwrap();
    crate::config::CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), || {
        let pc = Pc::new();
        a_signed_out(&pc);
        let staged = an_unsent_edit(&pc, b"typed by A");
        let allow = |path: &Path, mode| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        allow(&staged, 0o000);
        if std::fs::read(&staged).is_ok() {
            return; // Run as root: everything can be read.
        }
        let port = MacPort::new(false);
        assert!(pc.engine.keep_aside_and_switch_with(pc.root(), &port).is_err());

        let done = pc.engine.keep_the_rest_and_switch_with(pc.root(), &port).unwrap();

        let copy = done.kept_in.join("Notes of A (may be damaged).txt");
        allow(&copy, 0o600);
        assert_eq!(std::fs::read(&copy).unwrap(), b"typed by A");
        assert!(!staged.exists(), "only the second name is left");
    });
}

/// Something is there, and its bytes cannot be read: a folder at its place.
fn unreadable(staged: &Path) {
    std::fs::remove_file(staged).unwrap();
    std::fs::create_dir(staged).unwrap();
}

/// The staged copy's row, with a hash its bytes do not have.
fn record_another_hash(pc: &Pc, staged: &Path) {
    let path = staged.to_string_lossy();
    pc.db().track_staged_payload(&path, None, true).unwrap();
    pc.db().set_staged_payload_hash(&path, &"0".repeat(64)).unwrap();
}
