//! Tests for `damage_note.rs`: a note names the file it is about, and is not taken for one about another list.

use super::super::local_state_tests::damage_the_pages_of_rows;
use super::super::{
    StateDbCheck, StateDbWholeRead, move_corrupt_state_db_aside, read_state_db_whole, state_db_is_to_be_read_whole,
};
use super::*;
use crate::state_db::StateDb;

fn damage() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT), None)
}

/// A damaged list that was put aside, with a new one in its place. The answer is the note about the first, as it was
/// before the move.
fn put_one_aside(state: &Path) -> Vec<u8> {
    let list = state.join("state.db");
    damage_the_pages_of_rows(&list);
    note_damage(&StateDb::open(&list).unwrap(), &damage());
    assert!(state_db_is_to_be_read_whole(state));
    assert_eq!(read_state_db_whole(state), StateDbWholeRead::Damaged);
    let note = std::fs::read(path_in(state)).unwrap();
    assert!(matches!(
        move_corrupt_state_db_aside(state).unwrap(),
        StateDbCheck::MovedAside(_)
    ));
    StateDb::open(&list).unwrap();
    note
}

#[test]
fn a_note_that_stays_behind_leaves_the_new_list_where_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let left = put_one_aside(state);
    std::fs::write(path_in(state), &left).unwrap();

    assert!(!state_db_is_to_be_read_whole(state));
    assert_eq!(move_corrupt_state_db_aside(state).unwrap(), StateDbCheck::Sound);
    assert!(state.join("state.db").exists());
    assert!(!path_in(state).exists(), "a note about another file goes");
    assert_eq!(
        crate::moved_aside::list(state).unwrap().len(),
        1,
        "one list was put aside, once"
    );
}

#[test]
fn a_note_that_asks_for_a_read_of_another_file_asks_nothing_of_this_one() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let (list, other) = (state.join("state.db"), state.join("other.db"));
    StateDb::open(&list).unwrap();
    StateDb::open(&other).unwrap();
    write(state, &other, false).unwrap();
    assert!(!state_db_is_to_be_read_whole(state));
    write(state, &list, false).unwrap();
    assert!(state_db_is_to_be_read_whole(state));
}

#[test]
fn damage_in_the_new_list_is_found_with_an_old_note_there() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let list = state.join("state.db");
    let left = put_one_aside(state);

    // A run meets a page: the note about the first list gives way to one about this list.
    damage_the_pages_of_rows(&list);
    std::fs::write(path_in(state), &left).unwrap();
    note_damage(&StateDb::open(&list).unwrap(), &damage());
    assert!(state_db_is_to_be_read_whole(state));
    assert!(matches!(
        move_corrupt_state_db_aside(state).unwrap(),
        StateDbCheck::MovedAside(_)
    ));

    // One that does not open at all needs no note.
    std::fs::write(&list, vec![0xABu8; 8192]).unwrap();
    std::fs::write(path_in(state), &left).unwrap();
    assert!(matches!(
        move_corrupt_state_db_aside(state).unwrap(),
        StateDbCheck::MovedAside(_)
    ));
    assert_eq!(
        crate::moved_aside::list(state).unwrap().len(),
        3,
        "every list is still there"
    );
}

#[test]
fn a_note_in_the_older_form_is_about_the_list_that_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path();
    let list = state.join("state.db");
    StateDb::open(&list).unwrap();

    std::fs::write(path_in(state), b"").unwrap();
    assert!(state_db_is_to_be_read_whole(state));
    note_damage(&StateDb::open(&list).unwrap(), &damage());
    assert_eq!(
        std::fs::read(path_in(state)).unwrap(),
        b"",
        "the note that is there is enough"
    );
    assert_eq!(move_corrupt_state_db_aside(state).unwrap(), StateDbCheck::Sound);

    std::fs::write(path_in(state), DAMAGE_NOTE_DAMAGED).unwrap();
    assert!(!state_db_is_to_be_read_whole(state));
    assert!(matches!(
        move_corrupt_state_db_aside(state).unwrap(),
        StateDbCheck::MovedAside(_)
    ));
}

#[test]
fn a_note_that_was_not_written_whole_asks_for_a_read() {
    for text in ["damaged 12", "damaged 1 2 x", "read", "\0\0\0"] {
        assert_eq!(
            DamageNote::from_bytes(text.as_bytes()),
            DamageNote {
                damaged: false,
                file: None
            },
            "{text:?}"
        );
    }
    let named = DamageNote::from_bytes(b"damaged 1 2 -");
    assert!(named.damaged && named.names_a_file());
}

#[test]
fn the_number_and_the_time_say_which_file_it_is() {
    let file = ListFile {
        volume: 1,
        number: 2,
        made: Some(3),
    };
    assert!(
        file.is_the_same_as(&ListFile { volume: 9, ..file }),
        "a volume can get another number"
    );
    assert!(!file.is_the_same_as(&ListFile { number: 9, ..file }));
    assert!(
        !file.is_the_same_as(&ListFile { made: Some(9), ..file }),
        "a number can be given out again"
    );
    let no_time = ListFile { made: None, ..file };
    assert!(file.is_the_same_as(&no_time));
    assert!(!file.is_the_same_as(&ListFile { volume: 9, ..no_time }));
}
