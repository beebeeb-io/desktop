//! 0.9.3: the row of an item in the Trash keeps its path, and is no twin and no parent of what a person makes now.

use super::*;

fn trashed(row: Row) -> Row {
    Row { trashed: true, ..row }
}

fn trash(op_id: &str, file_id: &str) -> Op {
    Op {
        op_id: op_id.to_string(),
        kind: "trash_file".to_string(),
        file_id: Some(file_id.to_string()),
        ..Op::default()
    }
}

#[test]
fn a_new_folder_with_a_trashed_folders_name_is_sent_as_it_is() {
    let rows = [trashed(folder("old", None, "Reports", true)), folder("new", None, "Reports", false)];
    let create = create_folder("op-new", "new", None);
    for ops in [vec![create.clone()], vec![trash("op-old", "old"), create]] {
        let (units, counts) = run(&rows, &ops);
        assert_eq!(units, vec![], "with {} ops", ops.len());
        assert_eq!(counts.replay, 1);
    }
}

#[test]
fn a_new_folder_is_matched_to_the_live_folder_not_the_trashed_one() {
    let rows = [
        trashed(folder("old", None, "Reports", true)),
        folder("live", None, "Reports", true),
        folder("new", None, "Reports", false),
    ];
    let (units, _) = run(&rows, &[create_folder("op-new", "new", None)]);
    assert_eq!(units, vec![remap("new", "live", "op-new", &[])]);
}

#[test]
fn a_new_file_with_a_trashed_files_name_is_sent_as_it_is() {
    let rows = [trashed(file("old", None, "a.txt", true, 2)), file("new", None, "a.txt", false, 0)];
    let (units, counts) = run(&rows, &[upload("op-new", "new", None)]);
    assert_eq!((units, counts.file_twin), (vec![], 0));
}

#[test]
fn a_create_with_no_parent_goes_to_the_live_folder_at_its_path_never_a_trashed_one() {
    let op = Op {
        target_path: Some("Reports/a.txt".into()),
        ..upload("op-new", "new", None)
    };
    let new = file("new", None, "Reports/a.txt", false, 0);
    let old = trashed(folder("old", None, "Reports", true));
    let (units, _) = run(
        &[old.clone(), folder("live", None, "Reports", true), new.clone()],
        std::slice::from_ref(&op),
    );
    assert_eq!(
        units,
        vec![Unit::ResolveParent {
            op_id: "op-new".into(),
            file_id: Some("new".into()),
            parent: "live".into(),
        }]
    );
    let (units, counts) = run(&[old, new], &[op]);
    assert_eq!((units, counts.parent_unresolved), (vec![Unit::Hold { op_id: "op-new".into() }], 1));
}
