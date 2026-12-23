//! 0.9.4: the folder "Shared with me" at the top of the sync folder. The app makes it for what others shared with this
//! person; it is no item of the account. It is never made there, and nothing directly in it is sent.
//!
//! It has no row and no name on it on disk, so its place is what says that it is this folder: the top level has only one
//! entry of that name. A folder of the person's own that is called the same in the account keeps its name there and gets
//! another place here ([`own_leaf`]).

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

/// The name on this PC of an own item called `name` in the folder at `folder` ('' at the top level): the account's, but
/// for one that has the container's name at the top level.
pub(crate) fn own_leaf(folder: &str, name: String) -> String {
    if ON_DISK && folder.trim_matches('/').is_empty() && is_container(&name) {
        beside(&name)
    } else {
        name
    }
}

/// [`own_leaf`]'s other name for `name`.
pub(crate) fn beside(name: &str) -> String {
    format!("{} (2)", name.trim_matches('/'))
}

/// Whether nothing of the person's own can get the name `name` in the folder `parent_id` here.
pub(crate) fn has_the_name(parent_id: Option<&str>, name: &str) -> bool {
    ON_DISK && parent_id.is_none() && is_container(name)
}
