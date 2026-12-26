//! 0.9.4: the folder "Shared with me" at the top of the sync folder. The app makes it for what others shared with this
//! person; it is no item of the account. It is never made there, and nothing directly in it is sent.
//!
//! It has no row and no name on it on disk, so its place is what says that it is this folder: the top level has only one
//! entry of that name. A folder of the person's own that is called the same in the account keeps its name there and gets
//! another place here ([`own_leaf`]).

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
    let id: Vec<char> = file_id.chars().filter(char::is_ascii_alphanumeric).collect();
    let end: String = id[id.len().saturating_sub(4)..].iter().collect();
    format!("{} ({})", name.trim_matches('/'), end.to_ascii_lowercase())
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
