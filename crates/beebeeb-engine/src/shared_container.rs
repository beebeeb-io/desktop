//! 0.9.4: the folder "Shared with me" at the top of the sync folder. The app makes it for what others shared with this
//! person; it is no item of the account. It is never made there, and nothing directly in it is sent.
//!
//! It has no row and no name on it on disk, so its place is what says that it is this folder: the top level has only one
//! entry of that name. A folder of the person's own that is called the same in the account keeps its name there and gets
//! another place here ([`own_leaf`]).

use std::collections::HashMap;

/// Its name, in the sync folder and in front of the path of every shared row.
pub(crate) const NAME: &str = "Shared with me";

/// Whether this build shows it as a folder on disk (test builds follow Windows). Elsewhere the two never meet.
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
    let id: Vec<char> = file_id.chars().filter(char::is_ascii_alphanumeric).collect();
    let end: String = id[id.len().saturating_sub(4)..].iter().collect();
    format!("{} ({})", name.trim_matches('/'), end.to_ascii_lowercase())
}

/// The name on this PC of the shared folder `file_id`, which its owner calls `name`. Two shares can have one name, and what
/// is put in a folder goes to the people of that folder, so each has a place of its own: the second one gets
/// [`beside`]'s name and keeps it. `places`: where the shared items are now, by id, each as [`place_of`] gives it.
pub(crate) fn shared_leaf(name: String, file_id: &str, places: &HashMap<String, String>) -> String {
    if !ON_DISK {
        return name;
    }
    let (here, other_name) = (place_of(&name), beside(&name, file_id));
    let own = places.get(file_id);
    if own == Some(&here) {
        return name;
    }
    let taken = places.iter().any(|(id, place)| id != file_id && *place == here);
    if taken || own == Some(&place_of(&other_name)) { other_name } else { name }
}

/// The place of the shared item called `leaf`, whatever its case.
pub(crate) fn place_of(leaf: &str) -> String {
    format!("{NAME}/{}", leaf.trim_matches('/')).to_lowercase()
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
            let leaf = shared_leaf(name.to_string(), id, &places);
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
        assert_eq!(shared_leaf("Budget".into(), SECOND, &alone), "Budget (a002)");
    }
}
