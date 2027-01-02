//! What a start does with a database that was moved aside, and with the staged copies an account switch cannot ask about.
//! Every name is invented.

use super::*;
use crate::app::{KeptFromLostFolder, LostFolderWord};
use crate::config::{CONFIG_DIR_OVERRIDE, DesktopConfig};
use crate::local_state::RebuiltCheck;

/// A file where the app stages.
fn staged(pc: &Pc, name: &str, bytes: &[u8]) -> PathBuf {
    let folder = pc.engine.staging_folders().remove(0);
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The database of a lost folder, with one edit that was never sent and whose copy was not kept.
fn a_database_moved_aside(pc: &Pc, copy: &Path) -> PathBuf {
    let aside = pc.engine.config.state_dir.join("state.db.lost-folder");
    let db = StateDb::open(&aside).unwrap();
    row(&db, IDS[0], "Letter.txt", false, 3);
    db.set_owner(&owner()).unwrap();
    db.enqueue_operation(&PendingOperation {
        payload_path: Some(copy.to_string_lossy().into_owned()),
        base_version: Some(3),
        ..queued("op-aside", OperationKind::UploadVersion, IDS[0], None)
    })
    .unwrap();
    aside
}

fn with_settings(test: impl FnOnce()) {
    let settings = tempfile::tempdir().unwrap();
    CONFIG_DIR_OVERRIDE.sync_scope(settings.path().to_path_buf(), test);
}

fn kept(pc: &Pc) -> KeptFromLostFolder {
    match pc.engine.lost_folder_word() {
        Some(LostFolderWord::Kept(kept)) => kept,
        other => panic!("something was kept: {other:?}"),
    }
}

#[test]
fn what_a_database_moved_aside_had_to_send_is_kept_and_told_once_before_it_goes() {
    with_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&owner());
        let copy = staged(&pc, "copy", b"typed, never sent");
        let aside = a_database_moved_aside(&pc, &copy);
        RebuiltCheck::owe(&pc.engine.config.state_dir).unwrap();

        let _ = pc.start();
        let told = kept(&pc);
        assert_eq!((told.files, told.others, told.of_another_account), (1, 0, false));
        let folder = told.folder.unwrap();
        assert_eq!(std::fs::read(folder.join("Letter.txt")).unwrap(), b"typed, never sent");
        assert!(!copy.exists());
        assert!(aside.exists(), "the check of the files on disk is still owed");
        let note = DesktopConfig::load_for(&TEST).unwrap().kept_unsent_untold;
        assert_eq!(note.map(|note| note.files), Some(1), "told also after a restart");

        pc.engine.forget_lost_folder_word();
        RebuiltCheck::finish(&pc.engine.config.state_dir).unwrap();
        let _ = pc.start();
        assert!(!aside.exists());
        assert_eq!(pc.engine.lost_folder_word(), None, "told once");
        let files = listing(folder.parent().unwrap());
        assert_eq!(files.iter().filter(|name| name.ends_with(".txt")).count(), 1, "kept once");
    });
}

/// While what was kept earlier is still to be told, and while a sealed copy is beside it, a database stays.
#[test]
fn a_database_moved_aside_stays_while_something_needs_it() {
    with_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&owner());
        let copy = staged(&pc, "copy", b"typed, never sent");
        let aside = a_database_moved_aside(&pc, &copy);
        let earlier = LostFolderWord::Kept(KeptFromLostFolder {
            files: 2,
            ..Default::default()
        });
        pc.engine.set_lost_folder_word(Some(earlier.clone()));
        let _ = pc.start();
        assert_eq!(pc.engine.lost_folder_word(), Some(earlier));
        assert!(copy.exists() && aside.exists());

        pc.engine.forget_lost_folder_word();
        let sealed = pc.engine.config.state_dir.join("state.db.lost-folder.unsent");
        std::fs::create_dir(&sealed).unwrap();
        std::fs::write(sealed.join("op.sealed"), b"BBSN").unwrap();
        let _ = pc.start();
        assert_eq!(kept(&pc).files, 1);
        assert!(!copy.exists());
        assert!(aside.exists());
    });
}

/// The staged copies of the previous account nobody can be asked about by name: a save made in the app and a sealed
/// document are kept and told; one with a file's name is left for the question.
#[test]
fn copies_without_a_name_or_sealed_are_set_apart() {
    with_settings(|| {
        let pc = Pc::new();
        let db = pc.db();
        db.set_owner(&owner()).unwrap();
        let track = |copy: &Path, source: &str| {
            db.track_staged_payload(&copy.to_string_lossy(), Some(source), false).unwrap();
        };
        let plain = staged(&pc, "11111111-plain", b"typed in the app");
        track(&plain, "viewer-edit");
        let sealed = staged(&pc, "22222222-sealed", b"BBSN\x01\x01 and more");
        track(&sealed, "viewer-edit");
        let named = staged(&pc, "33333333-named", b"typed in another app");
        track(&named, &pc.root().join("Letter.txt").to_string_lossy());

        assert!(!pc.engine.set_copies_apart(&db, &owner(), &pc.root()));
        assert!(plain.exists() && sealed.exists(), "its own account's copies stay");

        assert!(!pc.engine.set_copies_apart(&db, &other(), &pc.root()));
        let told = kept(&pc);
        assert_eq!((told.files, told.sealed, told.of_another_account), (1, 1, true));
        let folder = told.folder.unwrap();
        assert!(folder.starts_with(pc.temp.path()), "beside the sync folder");
        assert_eq!(std::fs::read(folder.join("Unnamed 11111111")).unwrap(), b"typed in the app");
        assert!(!plain.exists() && !sealed.exists());
        assert!(named.exists());
        let left: Vec<String> = db.unfinished_copies().unwrap().into_iter().map(|copy| copy.path).collect();
        assert_eq!(left, [named.to_string_lossy().into_owned()]);
        let apart = listing(&pc.engine.config.state_dir);
        assert!(apart.iter().any(|name| name.ends_with("staged-copy-22222222-sealed.sealed")), "{apart:?}");
    });
}

/// Another account is asked to try again while the copies wait for an earlier word to be shown, and no more once they are kept.
#[test]
fn a_start_that_can_keep_the_copies_later_says_try_again() {
    with_settings(|| {
        let pc = Pc::new();
        let db = pc.db();
        db.set_owner(&owner()).unwrap();
        let copy = staged(&pc, "44444444-plain", b"typed in the app");
        db.track_staged_payload(&copy.to_string_lossy(), Some("viewer-edit"), false).unwrap();
        drop(db);
        pc.sign_in(&other());
        pc.engine.set_lost_folder_word(Some(LostFolderWord::Kept(KeptFromLostFolder {
            files: 2,
            ..Default::default()
        })));
        assert_eq!(pc.start(), Err(SyncStartRefused::Other));
        assert!(copy.exists());
        assert_eq!(pc.db().owner().unwrap(), Some(owner()));

        pc.engine.forget_lost_folder_word();
        assert_ne!(pc.start(), Err(SyncStartRefused::Other));
        assert_eq!(kept(&pc).files, 1);
        assert!(!copy.exists());
    });
}

/// A corrupt database names nothing: the staged copies nothing else names are kept and told, and then it goes. One
/// the database in use names stays, and one a lost folder's database names is that one's.
#[test]
fn what_a_corrupt_database_had_to_send_is_kept_and_told_before_it_goes() {
    with_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&owner());
        let aside = pc.engine.config.state_dir.join("state.db.corrupt");
        std::fs::write(&aside, b"not a database, for longer than the header of one is".repeat(20)).unwrap();
        let plain = staged(&pc, "55555555-plain", b"typed, never sent");
        let sealed = staged(&pc, "66666666-sealed", b"BBSN\x01\x01 and more");
        let live = staged(&pc, "77777777-live", b"still to be sent");
        let db = pc.db();
        db.set_owner(&owner()).unwrap();
        db.track_staged_payload(&live.to_string_lossy(), None, false).unwrap();
        drop(db);
        let lost = staged(&pc, "88888888-lost", b"of a lost folder");
        let lost_aside = a_database_moved_aside(&pc, &lost);

        let _ = pc.start();
        let told = kept(&pc);
        assert_eq!((told.files, told.sealed, told.of_another_account), (1, 1, false));
        let folder = told.folder.unwrap();
        assert_eq!(listing(&folder), ["Unnamed 55555555"]);
        assert_eq!(std::fs::read(folder.join("Unnamed 55555555")).unwrap(), b"typed, never sent");
        let note = DesktopConfig::load_for(&TEST).unwrap().kept_unsent_untold;
        assert_eq!(note.map(|note| (note.files, note.sealed)), Some((1, 1)), "told also after a restart");
        assert!(!plain.exists() && !sealed.exists() && !aside.exists());
        assert!(live.exists() && lost.exists() && lost_aside.exists());
    });
}

#[test]
fn a_corrupt_database_stays_while_its_copies_cannot_be_kept() {
    with_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&owner());
        let aside = pc.engine.config.state_dir.join("state.db.corrupt");
        std::fs::write(&aside, b"not a database, for longer than the header of one is".repeat(20)).unwrap();
        let copy = staged(&pc, "99999999-plain", b"typed, never sent");
        // A file where the folder for the kept copies goes.
        let kept_root = pc.engine.kept_root().unwrap();
        std::fs::write(&kept_root, b"in the way").unwrap();
        let _ = pc.start();
        assert_eq!(pc.engine.lost_folder_word(), None);
        assert!(copy.exists() && aside.exists());

        std::fs::remove_file(&kept_root).unwrap();
        let _ = pc.start();
        assert_eq!(kept(&pc).files, 1);
        assert!(!copy.exists() && !aside.exists());
    });
}

/// A page of rows is damaged and the list still says whose it is: what it had to send is that account's, also when another
/// one signed in.
#[test]
fn what_a_damaged_list_of_another_account_had_to_send_is_not_the_sessions() {
    with_settings(|| {
        let pc = Pc::new();
        pc.sign_in(&other());
        let copy = staged(&pc, "12121212-plain", b"typed, never sent");
        let aside = pc.engine.config.state_dir.join("state.db.corrupt");
        {
            let db = StateDb::open(&aside).unwrap();
            db.set_owner(&owner()).unwrap();
            for n in 0..400 {
                let queued = queued(&format!("op-{n}"), OperationKind::UploadVersion, "marker-file", None);
                db.enqueue_operation(&PendingOperation { last_error: Some("marker-".repeat(20)), ..queued }).unwrap();
            }
            let conn = db.hold_lock_for_test();
            let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0)).unwrap();
            assert_eq!(busy, 0, "the whole log is in the database");
        }
        let mut bytes = std::fs::read(&aside).unwrap();
        let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
        let pages = bytes.chunks_mut(page_size).skip(1).filter(|page| page.windows(14).any(|part| part == b"marker-marker-"));
        assert!(pages.map(|page| page[..100].fill(0xFF)).count() > 0);
        std::fs::write(&aside, bytes).unwrap();
        let damaged = StateDb::open(&aside).unwrap();
        assert!(damaged.waiting_rows_and_copies().is_err(), "what it had to send cannot be read");
        assert_eq!(damaged.owner().unwrap(), Some(owner()), "whose it is can");
        drop(damaged);

        let _ = pc.start();
        let told = kept(&pc);
        assert_eq!((told.files, told.of_another_account), (1, true));
        assert!(!copy.exists());
        let settings = DesktopConfig::load_for(&TEST).unwrap();
        assert_eq!(settings.kept_unsent_for(&owner()).len(), 1, "its own account is shown the folder");
        assert!(settings.kept_unsent_for(&other()).iter().all(|(_, own)| !own), "and the other is never told it is theirs");
    });
}
