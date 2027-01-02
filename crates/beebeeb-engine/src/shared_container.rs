//! 0.9.4: the folder "Shared with me" at the top of the sync folder. The app makes it for what others shared with this
//! person; it is no item of the account. It is never made there, and nothing directly in it is sent.
//!
//! It has no row and no name on it on disk, so its place is what says that it is this folder: the top level has only one
//! entry of that name. A folder of the person's own that is called the same in the account keeps its name there and gets
//! another place here ([`own_leaf`]).

use std::collections::HashMap;

/// Its name, in the sync folder and in front of the path of every shared row.
pub(crate) const NAME: &str = "Shared with me";

/// Whether this build shows it as a folder on disk (test builds follow Windows). In Finder an own item of that
/// name is only shown under another one (`ipc_socket/shared_items.rs`).
const ON_DISK: bool = crate::state_db::FOLLOWS_PLACES;

/// Whether `rel`, a path in the sync folder or of a row, is the container itself (Windows reads names whatever their case).
pub(crate) fn is_container(rel: &str) -> bool {
    rel.trim_matches('/').eq_ignore_ascii_case(NAME)
}

/// Whether `rel` is directly in the container: the place of a shared item, and of nothing else.
pub(crate) fn is_directly_in(rel: &str) -> bool {
    rel.trim_matches('/').rsplit_once('/').is_some_and(|(folder, _)| is_container(folder))
}

/// The first two names of `rel`, a path in the container: where the shared item is that it is in or is itself.
pub(crate) fn shared_item_of(rel: &str) -> Option<&str> {
    let rel = rel.trim_matches('/');
    let (first, rest) = rel.split_once('/')?;
    if !is_container(first) {
        return None;
    }
    let end = rest.find('/').unwrap_or(rest.len());
    Some(&rel[..first.len() + 1 + end])
}

/// The name on this PC of the own item `file_id`, called `name`, in the folder at `folder` ('' at the top level): the
/// account's, but for one that has the container's name at the top level.
pub(crate) fn own_leaf(folder: &str, name: String, file_id: &str) -> String {
    if ON_DISK && folder.trim_matches('/').is_empty() && is_container(&name) {
        beside(&name, file_id)
    } else {
        name
    }
}

/// [`own_leaf`]'s other name for `name`: with the end of the item's id, so that two such folders, or one the person
/// called "Shared with me (2)", never share a place, and one item gets the same name every time.
pub(crate) fn beside(name: &str, file_id: &str) -> String {
    format!("{}{}", name.trim_matches('/'), mark(file_id, 4))
}

/// What [`beside`] puts after a name: the last `len` characters of the item's id.
fn mark(file_id: &str, len: usize) -> String {
    let id: Vec<char> = file_id.chars().filter(char::is_ascii_alphanumeric).collect();
    let end: String = id[id.len().saturating_sub(len)..].iter().collect();
    format!(" ({})", end.to_ascii_lowercase())
}

/// How much of the id [`shared_leaf`] puts after a name: as little as makes a place of its own.
const MARKS: [usize; 3] = [4, 12, 32];

/// The name on this PC of the shared folder `file_id`, which its owner calls `name`. Two shares can have one name, and what
/// is put in a folder goes to the people of that folder, so each has a place of its own: the second one gets
/// [`beside`]'s name and keeps it. `places`: where the shared items are now, by id, each as [`place_of`] gives it.
/// `on_disk`: the folders in the container by their place, each with the item it names. One that names another item, or
/// none, has its name taken too, whatever the rows say.
pub(crate) fn shared_leaf(
    name: String,
    file_id: &str,
    places: &HashMap<String, String>,
    on_disk: &HashMap<String, Option<String>>,
) -> String {
    if !ON_DISK {
        return name;
    }
    let mut names = vec![name.clone()];
    names.extend(MARKS.map(|len| format!("{}{}", name.trim_matches('/'), mark(file_id, len))));
    let own = places.get(file_id);
    let taken = |leaf: &String| {
        let here = place_of(leaf);
        places.iter().any(|(id, place)| id != file_id && *place == here)
            || on_disk.get(&here).is_some_and(|item| item.as_deref() != Some(file_id))
    };
    let at = names.iter().position(|leaf| own == Some(&place_of(leaf)));
    let at = at.or_else(|| names.iter().position(|leaf| !taken(leaf)));
    at.map_or(name, |at| names.swap_remove(at))
}

/// The name to send for the shared folder `file_id`, renamed here to `leaf`: what [`shared_leaf`] put after it is of this
/// PC alone.
pub(crate) fn without_mark<'a>(leaf: &'a str, file_id: &str) -> &'a str {
    MARKS.iter().find_map(|len| leaf.strip_suffix(&mark(file_id, *len))).filter(|name| !name.is_empty()).unwrap_or(leaf)
}

/// The place of the shared item called `leaf`, whatever its case.
pub(crate) fn place_of(leaf: &str) -> String {
    format!("{NAME}/{}", leaf.trim_matches('/')).to_lowercase()
}

/// [`beside`] for a file too: in front of its extension, so that it still opens with its own app.
pub(crate) fn beside_as(name: &str, file_id: &str, is_folder: bool) -> String {
    let name = name.trim_matches('/');
    match name.rsplit_once('.') {
        Some((stem, extension))
            if !is_folder && !stem.is_empty() && (1..=16).contains(&extension.len()) && !extension.contains(' ') =>
        {
            format!("{}.{extension}", beside(stem, file_id))
        }
        _ => beside(name, file_id),
    }
}

/// Whether nothing of the person's own can get the name `name` in the folder `parent_id` here.
pub(crate) fn has_the_name(parent_id: Option<&str>, name: &str) -> bool {
    ON_DISK && parent_id.is_none() && is_container(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIRST: &str = "4a823d35-3ae2-4fc7-8266-76209640a001";
    const SECOND: &str = "4a823d35-3ae2-4fc7-8266-76209640a002";

    #[test]
    fn two_shared_folders_with_one_name_have_two_places_and_keep_them() {
        let mut places = HashMap::new();
        let mut look = |name: &str, id: &str| {
            let leaf = shared_leaf(name.to_string(), id, &places, &HashMap::new());
            places.insert(id.to_string(), place_of(&leaf));
            leaf
        };
        assert_eq!(look("Budget", FIRST), "Budget");
        assert_eq!(look("budget", SECOND), "budget (a002)");
        // In whatever order the next list names them, and by the name the folder has here.
        assert_eq!(look("budget", SECOND), "budget (a002)");
        assert_eq!(look("budget (a002)", SECOND), "budget (a002)");
        assert_eq!(look("Budget", FIRST), "Budget");
        // Another name of its owner's is free.
        assert_eq!(look("Plans", SECOND), "Plans");

        // The first share ended: the second one stays where it is.
        let alone = HashMap::from([(SECOND.to_string(), place_of("Budget (a002)"))]);
        assert_eq!(shared_leaf("Budget".into(), SECOND, &alone, &HashMap::new()), "Budget (a002)");
    }

    #[test]
    fn a_name_that_is_taken_with_its_mark_gets_a_longer_one() {
        let places = HashMap::from([
            (FIRST.to_string(), place_of("Budget")),
            ("another".to_string(), place_of("Budget (a002)")),
        ]);
        assert_eq!(shared_leaf("Budget".into(), SECOND, &places, &HashMap::new()), "Budget (76209640a002)");
    }

    #[test]
    fn a_folder_of_another_item_on_disk_has_its_name() {
        let leaf = |places: &[(&str, &str)], item: Option<&str>| {
            let places = places.iter().map(|(id, leaf)| (id.to_string(), place_of(leaf))).collect();
            let on_disk = HashMap::from([(place_of("Budget"), item.map(str::to_string))]);
            shared_leaf("Budget".into(), SECOND, &places, &on_disk)
        };
        // One of an item that is no share now, an ordinary one, and one that could not be read.
        assert_eq!(leaf(&[], Some("ended")), "Budget (a002)");
        assert_eq!(leaf(&[], None), "Budget (a002)");
        // Its own.
        assert_eq!(leaf(&[], Some(SECOND)), "Budget");
        // A share that has a row keeps its place.
        assert_eq!(leaf(&[(SECOND, "Budget")], Some("ended")), "Budget");
        assert_eq!(leaf(&[(SECOND, "Budget (a002)")], Some(SECOND)), "Budget (a002)");
    }

    #[test]
    fn the_mark_of_this_pc_is_never_in_the_name_that_is_sent() {
        assert_eq!(without_mark("Budget (a002)", SECOND), "Budget");
        assert_eq!(without_mark("Budget 2027 (76209640a002)", SECOND), "Budget 2027");
        assert_eq!(without_mark("Budget (a001)", SECOND), "Budget (a001)");
        assert_eq!(without_mark("Budget (2)", SECOND), "Budget (2)");
    }
}
