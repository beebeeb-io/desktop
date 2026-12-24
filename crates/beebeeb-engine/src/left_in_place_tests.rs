//! The notes of staged copies that stay where they are: every name is invented.

use super::*;

/// A staging folder with one copy, and a database whose queue names it when `queued`.
fn staged(queued: bool) -> (tempfile::TempDir, PathBuf, StateDb) {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("staging").join("copy-1");
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&copy, b"typed").unwrap();
    let db = StateDb::open(dir.path().join("state.db")).unwrap();
    if queued {
        db.track_staged_payload(&copy.to_string_lossy(), None, false).unwrap();
    }
    (dir, copy, db)
}

fn folder_of(copy: &Path) -> Vec<PathBuf> {
    vec![copy.parent().unwrap().to_path_buf()]
}

#[test]
fn a_copy_that_is_left_is_known_by_its_path_and_its_name() {
    let (_dir, copy, _db) = staged(false);
    assert!(!is_left(&copy));
    leave(&copy).unwrap();
    assert!(is_left(&copy));
    assert_eq!(names_in([copy.parent().unwrap()]).unwrap(), [copy.file_name().unwrap()]);
    forget(&copy);
    assert!(!is_left(&copy));
    assert!(!copy.parent().unwrap().join(NOTES).exists());
}

#[test]
fn a_move_never_replaces_a_file() {
    let (dir, copy, _db) = staged(false);
    let to = dir.path().join("taken");
    std::fs::write(&to, b"another").unwrap();
    assert_eq!(carry(&copy, &to).unwrap_err().kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&to).unwrap(), b"another");
    assert_eq!(std::fs::read(&copy).unwrap(), b"typed");
}

/// The app stopped after the move and before the rows were cleared: the copy is its account's again.
#[test]
fn a_move_that_stopped_halfway_is_taken_back() {
    let (dir, copy, db) = staged(true);
    let to = dir.path().join("kept.txt");
    carry(&copy, &to).unwrap();
    assert!(!copy.exists());

    settle(&db, Vec::new());

    assert_eq!(std::fs::read(&copy).unwrap(), b"typed");
    assert!(!to.exists() && !is_left(&copy));
}

/// The rows are cleared: a file that was moved stays there, one that was left keeps its note.
#[test]
fn a_switch_that_finished_keeps_what_it_moved_and_what_it_left() {
    let (dir, copy, db) = staged(false);
    let to = dir.path().join("kept.txt");
    carry(&copy, &to).unwrap();
    settle(&db, folder_of(&copy));
    assert_eq!(std::fs::read(&to).unwrap(), b"typed");
    assert!(!is_left(&copy), "nothing is here any more");

    std::fs::write(&copy, b"typed").unwrap();
    leave(&copy).unwrap();
    settle(&db, folder_of(&copy));
    assert!(copy.exists() && is_left(&copy));
    forget(&copy);
}

/// An older version knows no notes: on a Mac its clean-up cannot delete the file. The note's end is the lock's too.
#[cfg(target_os = "macos")]
#[test]
fn a_file_that_is_left_is_locked_until_its_note_goes() {
    let (_dir, copy, _db) = staged(false);
    leave(&copy).unwrap();
    assert!(std::fs::remove_file(&copy).is_err());
    forget(&copy);
    std::fs::remove_file(&copy).unwrap();
}

/// The app stopped between the note and the clear: a copy a row names is cleaned up as any other once it is sent.
#[test]
fn a_note_of_a_copy_a_row_names_goes() {
    let (_dir, copy, db) = staged(true);
    leave(&copy).unwrap();
    settle(&db, Vec::new());
    assert!(copy.exists() && !is_left(&copy));
}

/// The clean-up of copies no row names leaves the file, and takes the others.
#[cfg(unix)]
#[test]
fn the_clean_up_at_a_start_leaves_the_file() {
    use std::os::unix::fs::PermissionsExt;
    let (_dir, copy, db) = staged(false);
    let staging = copy.parent().unwrap();
    std::fs::set_permissions(staging, std::fs::Permissions::from_mode(0o700)).unwrap();
    let orphan = staging.join("copy-2");
    std::fs::write(&orphan, b"nobody's").unwrap();
    leave(&copy).unwrap();
    crate::staged_payload::sweep_unreferenced(&db, &[staging.to_path_buf()]).unwrap();
    assert!(copy.exists() && !orphan.exists());
    forget(&copy);
}
