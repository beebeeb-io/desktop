//! The plan has no dialog any more (ACC-05): the plan card on Account shows the facts and ends with Manage on
//! beebeeb.io. `DW-0708` still arrives (a link to it lands on Account), so `arrive` closes `Dialog::Plan` if a
//! caller left it open; `PLAN_PAGE` is the address name the card opens.

use super::{AccountUi, Dialog};

/// The name the shell holds the plan page's address under (`Intent::Web`).
pub const PLAN_PAGE: &str = "plan";

/// The dialog was just asked for (`go`): it is not drawn; the plan is on the page. Never opens the website itself.
pub fn arrive(ui: &mut AccountUi) -> bool {
    if ui.dialog == Some(Dialog::Plan) {
        ui.dialog = None;
    }
    false
}
