//! Whether a Mac may ask for an item's Finder location: only for what is in Finder.
//! Must not call the File Provider.

use crate::state_db::Namespace;

/// "Show in Finder" for an id this Mac's state database does not know. Nothing to resolve.
pub const ITEM_NOT_KNOWN: &str = "That item is not known on this Mac yet.";

/// The id of the folder "Shared with me". It is not a row in the state database; Finder has it while something is shared
/// and the folder is switched on (`state_db::fp_shared`).
pub const SHARED_WITH_ME_PSEUDO_FOLDER: &str = crate::state_db::fp_shared::FP_SHARED_WITH_ME;

/// "Show in Finder" for a shared item that is not in Finder: the folder "Shared with me" is not there, or the item is on
/// its way to its owner's Trash. A Mac doesn't ask the File Provider for its location then: macOS may fail the lookup
/// (a toast for a result that was offered).
pub const SHARED_NOT_IN_FINDER: &str = "Files shared with you are not in Finder; they open in the web app.";

/// Whether a Mac may ask for an item's Finder location. `in_finder` reads from the state database whether Finder has the
/// item ([`item_in_finder`]). What is not in Finder is refused, and a lookup that fails is refused too, so the File
/// Provider is asked only about what it has. The id is checked here, before any bridge call.
pub fn finder_may_show(
    item_id: &str,
    in_finder: impl FnOnce(&str) -> Result<Option<bool>, String>,
) -> Result<(), String> {
    match in_finder(item_id)? {
        Some(true) => Ok(()),
        Some(false) => Err(SHARED_NOT_IN_FINDER.to_string()),
        None => Err(ITEM_NOT_KNOWN.to_string()),
    }
}

/// Whether the item is one Finder has, for [`finder_may_show`]: `Some(false)` is a shared one while the folder "Shared
/// with me" is not in Finder, or on its way to its owner's Trash. `None`: neither a row nor an alias.
pub fn item_in_finder(db: &crate::state_db::StateDb, item_id: &str) -> Result<Option<bool>, String> {
    use crate::state_db::fp_shared::FpShared;
    let failed = |error| format!("read item: {error}");
    let shown = || db.fp_shared().map(|folder| folder == FpShared::Shown).map_err(failed);
    if item_id == SHARED_WITH_ME_PSEUDO_FOLDER {
        return shown().map(Some);
    }
    let landed_as = db.resolve_alias(item_id).map_err(failed)?;
    let id = landed_as.as_deref().unwrap_or(item_id);
    let Some(contract) = db.get_file_contract_state(id).map_err(failed)? else {
        return Ok(None);
    };
    if contract.namespace != Namespace::SharedWithMe {
        return Ok(Some(true));
    }
    let leaves = db
        .get_file(id)
        .map_err(failed)?
        .is_none_or(|row| row.status == crate::state_db::FileStatus::Trashing);
    Ok(Some(!leaves && shown()?))
}

/// The namespace of the row `item_id` names. A provisional id whose
/// create has landed (an old quick-search result, a request after the system applied the swap)
/// is followed to the server file it became (spec 2026-10-09 §7.1), and that row decides.
/// `Ok(None)`: neither a row nor an alias.
pub fn item_namespace(db: &crate::state_db::StateDb, item_id: &str) -> Result<Option<Namespace>, String> {
    let landed_as = db
        .resolve_alias(item_id)
        .map_err(|error| format!("read item: {error}"))?;
    db.get_file_contract_state(landed_as.as_deref().unwrap_or(item_id))
        .map(|state| state.map(|state| state.namespace))
        .map_err(|error| format!("read item: {error}"))
}
