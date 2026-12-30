//! What a pass over the lines says of the places it left and filled.

use super::*;
use crate::state_db::ItemKind;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// The entries of a sync folder: the id each one names, by its place. The ones in `in_use` cannot be renamed.
struct Entries {
    here: RefCell<BTreeMap<String, String>>,
    in_use: &'static [&'static str],
}

impl Disk for Entries {
    fn seen(&self, rel: &str) -> Seen {
        self.here.borrow().get(rel).map_or(Seen::Nothing, |id| Seen::Names(id.clone()))
    }
    fn spelled(&self, rel: &str) -> bool {
        self.here.borrow().contains_key(rel)
    }
    fn rename(&self, from: &str, to: &str, is_it: &dyn Fn(&Seen) -> bool) -> Renamed {
        let found = self.seen(from);
        if !is_it(&found) {
            return Renamed::Gone;
        }
        if matches!(&found, Seen::Names(id) if self.in_use.contains(&id.as_str())) {
            return Renamed::InUse;
        }
        if self.spelled(to) {
            return Renamed::Taken;
        }
        let mut here = self.here.borrow_mut();
        let all = std::mem::take(&mut *here);
        *here = all
            .into_iter()
            .map(|(rel, id)| match rel.strip_prefix(from) {
                Some(below) if below.is_empty() || below.starts_with('/') => (format!("{to}{below}"), id),
                _ => (rel, id),
            })
            .collect();
        Renamed::Done
    }
    fn let_go(&self, _row: &FileEntry) -> bool {
        true
    }
}

struct Pc {
    db: StateDb,
    disk: Entries,
    _temp: tempfile::TempDir,
}

impl Pc {
    /// The folder `d` with the files `a` and `b` in it, each under its own id.
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let pc = Self {
            db: StateDb::open(temp.path().join("state.db")).unwrap(),
            disk: Entries { here: RefCell::default(), in_use: &[] },
            _temp: temp,
        };
        pc.add("d", "d", None, ItemKind::Folder);
        pc.add("a", "d/a", Some("d"), ItemKind::File);
        pc.add("b", "d/b", Some("d"), ItemKind::File);
        pc
    }

    fn add(&self, id: &str, path: &str, parent: Option<&str>, kind: ItemKind) {
        self.row(id, path, parent, kind);
        self.disk.here.borrow_mut().insert(path.into(), id.into());
    }

    fn row(&self, id: &str, path: &str, parent: Option<&str>, kind: ItemKind) {
        let entry = FileEntry {
            file_id: id.into(),
            path: path.into(),
            status: FileStatus::Local,
            size_bytes: 5,
            modified_at: 1,
            content_hash: None,
            remote_updated_at: 1,
            parent_id: parent.map(str::to_string),
            item_kind: kind.clone(),
        };
        self.db
            .upsert_file_with_contract(&entry, |contract| {
                contract.parent_id = parent.map(str::to_string);
                contract.item_kind = kind;
            })
            .unwrap();
    }

    /// The account has the file `id` at `path` in `d` now.
    fn renamed_elsewhere(&self, id: &str, path: &str) {
        self.row(id, path, Some("d"), ItemKind::File);
        assert!(self.db.moved_place(id).unwrap().is_some(), "a line says where the entry of {id} is");
    }

    fn follow(&self) -> Followed {
        follow(&self.db, &self.disk, 1_000, &|| false).unwrap()
    }
}

fn places(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[test]
fn a_rename_names_the_place_it_left_and_the_one_it_filled() {
    let pc = Pc::new();
    pc.renamed_elsewhere("a", "d/new");
    let done = pc.follow();
    assert_eq!((done.moved, done.ended, done.waiting, done.unsure), (1, 0, 0, false), "{done:?}");
    assert_eq!((done.left, done.filled), (places(&["d/a"]), places(&["d/new"])));
    assert_eq!(pc.disk.seen("d/new"), Seen::Names("a".into()));
    assert_eq!(pc.follow(), Followed::default(), "nothing is left to do");
}

#[test]
fn two_that_change_places_end_right_and_name_both() {
    let pc = Pc::new();
    pc.renamed_elsewhere("a", "d/b");
    pc.renamed_elsewhere("b", "d/a");
    let done = pc.follow();
    assert_eq!((done.moved, done.waiting, done.unsure), (2, 0, false), "{done:?}");
    // No temporary name is among them.
    assert_eq!((done.left, done.filled), (places(&["d/a", "d/b"]), places(&["d/a", "d/b"])));
    assert_eq!(pc.disk.seen("d/a"), Seen::Names("b".into()));
    assert_eq!(pc.disk.seen("d/b"), Seen::Names("a".into()));
    assert!(!pc.db.any_moved_place().unwrap());
}

#[test]
fn two_that_cannot_change_places_yet_name_none() {
    let mut pc = Pc::new();
    pc.disk.in_use = &["b"];
    pc.renamed_elsewhere("a", "d/b");
    pc.renamed_elsewhere("b", "d/a");
    let done = pc.follow();
    assert_eq!((done.moved, done.ended, done.unsure), (0, 0, false), "{done:?}");
    assert_eq!((done.left, done.filled), (places(&[]), places(&[])));
    assert_eq!(pc.disk.seen("d/a"), Seen::Names("a".into()));
}

#[test]
fn a_moved_folder_is_its_own_two_places_and_not_what_is_in_it() {
    let pc = Pc::new();
    pc.row("d", "e", None, ItemKind::Folder);
    pc.row("a", "e/a", Some("d"), ItemKind::File);
    pc.row("b", "e/b", Some("d"), ItemKind::File);
    let done = pc.follow();
    assert_eq!((done.moved, done.ended, done.unsure), (1, 0, false), "{done:?}");
    assert_eq!((done.left, done.filled), (places(&["d"]), places(&["e"])));
    assert_eq!(pc.disk.seen("e/a"), Seen::Names("a".into()));
}

#[test]
fn a_line_that_ends_without_a_move_names_the_place_of_its_row() {
    let pc = Pc::new();
    pc.renamed_elsewhere("a", "d/new");
    // The entry is there already.
    pc.disk.here.borrow_mut().remove("d/a");
    pc.disk.here.borrow_mut().insert("d/new".into(), "a".into());
    let done = pc.follow();
    assert_eq!((done.moved, done.ended, done.unsure), (0, 1, false), "{done:?}");
    assert_eq!((done.left, done.filled), (places(&["d/a"]), places(&["d/new"])));
}

#[test]
fn a_folder_whose_line_ends_without_a_move_asks_for_everything() {
    let pc = Pc::new();
    pc.row("d", "e", None, ItemKind::Folder);
    pc.disk.here.replace(BTreeMap::from([("e".to_string(), "d".to_string())]));
    let done = pc.follow();
    assert_eq!((done.moved, done.ended, done.unsure), (0, 1, true), "{done:?}");
}

#[test]
fn a_folder_two_rows_have_but_for_case_asks_for_everything() {
    let pc = Pc::new();
    // On disk both are `d`: a file in this one can wait for the name that comes free.
    pc.row("other", "D", None, ItemKind::Folder);
    pc.renamed_elsewhere("a", "d/new");
    let done = pc.follow();
    assert_eq!((done.moved, done.unsure), (1, true), "{done:?}");
}

#[test]
fn a_folder_that_moves_after_a_place_in_it_was_noted_asks_for_everything() {
    let mut done = Followed::default();
    done.renamed("d/a", "x", false);
    assert!(!done.unsure);
    done.renamed("dd", "y", true);
    assert!(!done.unsure, "another folder");
    done.renamed("D", "e", true);
    assert!(done.unsure, "`d/a` is somewhere else now");
}

#[test]
fn a_pass_that_was_stopped_asks_for_everything() {
    let pc = Pc::new();
    pc.renamed_elsewhere("a", "d/new");
    let done = follow(&pc.db, &pc.disk, 1_000, &|| true).unwrap();
    assert!(done.unsure && done.moved == 0, "{done:?}");
}
