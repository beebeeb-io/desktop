//! The skin of the settings: macOS or Windows (`design/desktop-settings-2026-12`, "Dialogs, menus, states").
//!
//! The layout differences between the two are a runtime choice, so one render leg can draw both
//! (`--skin mac|win` on `--snap` and `--gate-export`, dev builds only). Words stay the compile-time
//! `beebeeb_engine::os_words` macros: a Linux render draws Linux words and proves geometry.
//!
//! | | macOS | Windows |
//! | --- | --- | --- |
//! | Dialog | a sheet under the title bar | centred, radius 8 |
//! | Button order | Cancel, then the action | the action, then Cancel |
//! | Search hint | `⌘F` | `Ctrl+F` |

use std::sync::atomic::{AtomicU8, Ordering};

use crate::theme::tokens::Theme;
use rune::{row, El};

use super::dialog::{self, Dialog, Foot, Head, Sub};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skin {
    Mac,
    Windows,
}

/// 0: none (the target OS), 1: Mac, 2: Windows. Set once at start, by `--skin`.
static OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// `mac` or `win` (also `windows`); anything else is no skin.
pub fn parse(word: &str) -> Option<Skin> {
    match word {
        "mac" | "macos" => Some(Skin::Mac),
        "win" | "windows" => Some(Skin::Windows),
        _ => None,
    }
}

/// Draws every settings window in `skin` instead of the target OS's (renders only).
pub fn set_override(skin: Option<Skin>) {
    let v = match skin {
        None => 0,
        Some(Skin::Mac) => 1,
        Some(Skin::Windows) => 2,
    };
    OVERRIDE.store(v, Ordering::Relaxed);
}

/// The skin in force: the `--skin` of a render, else the target OS's.
pub fn current() -> Skin {
    match OVERRIDE.load(Ordering::Relaxed) {
        1 => Skin::Mac,
        2 => Skin::Windows,
        _ => native(),
    }
}

/// The target OS's own skin.
pub const fn native() -> Skin {
    if cfg!(target_os = "windows") {
        Skin::Windows
    } else {
        Skin::Mac
    }
}

impl Skin {
    /// A dialog's two buttons in this skin's order: macOS puts Cancel first and the action last, Windows the action
    /// first and Cancel last.
    pub fn dialog_buttons(self, cancel: El, action: El) -> Vec<El> {
        self.order(cancel, action).into()
    }

    /// [`Self::dialog_buttons`] for any two things.
    pub fn order<T>(self, cancel: T, action: T) -> [T; 2] {
        match self {
            Skin::Mac => [cancel, action],
            Skin::Windows => [action, cancel],
        }
    }

    /// The index of the action among `dialog_buttons`' result (the button Enter presses).
    pub fn action_index(self) -> usize {
        match self {
            Skin::Mac => 1,
            Skin::Windows => 0,
        }
    }

    /// The shortcut hint in the search field.
    pub fn search_hint(self) -> &'static str {
        match self {
            Skin::Mac => "\u{2318}F",
            Skin::Windows => "Ctrl+F",
        }
    }

    /// A dialog over a settings page: a sheet attached under the title bar on macOS, centred on Windows (the card's
    /// radius 8 and its button band are the dialog kit's `Card`). `cancel` and `action` are put in this skin's
    /// order; Enter presses the action.
    #[allow(clippy::too_many_arguments)] // one slot per part of the board's dialog
    pub fn dialog(
        self,
        name: &str,
        width: f32,
        title: &str,
        sub: Option<&str>,
        body: Vec<El>,
        cancel: El,
        action: El,
        t: &Theme,
    ) -> El {
        self.sheet(
            Some(self.action_index()),
            false,
            name,
            width,
            title,
            sub,
            body,
            cancel,
            action,
            t,
        )
    }

    /// [`Self::dialog`] that asks before something happens (`role="alertdialog"`): Enter presses the action.
    #[allow(clippy::too_many_arguments)] // one slot per part of the board's dialog
    pub fn question(
        self,
        name: &str,
        width: f32,
        title: &str,
        sub: Option<&str>,
        body: Vec<El>,
        cancel: El,
        action: El,
        t: &Theme,
    ) -> El {
        self.sheet(
            Some(self.action_index()),
            true,
            name,
            width,
            title,
            sub,
            body,
            cancel,
            action,
            t,
        )
    }

    /// [`Self::question`] for a destructive action: Enter presses nothing (the board never lets it remove).
    #[allow(clippy::too_many_arguments)] // one slot per part of the board's dialog
    pub fn dialog_destructive(
        self,
        name: &str,
        width: f32,
        title: &str,
        sub: Option<&str>,
        body: Vec<El>,
        cancel: El,
        action: El,
        t: &Theme,
    ) -> El {
        self.sheet(None, true, name, width, title, sub, body, cancel, action, t)
    }

    #[allow(clippy::too_many_arguments)]
    fn sheet(
        self,
        enter: Option<usize>,
        alert: bool,
        name: &str,
        width: f32,
        title: &str,
        sub: Option<&str>,
        body: Vec<El>,
        cancel: El,
        action: El,
        t: &Theme,
    ) -> El {
        let d = Dialog {
            enter,
            alert,
            // The Mac sheet hangs from the title bar with no band behind its buttons; Windows keeps the card.
            attached: self == Skin::Mac,
            // Both skins keep 20 from the card's edge, as the board draws (win-26).
            side: Some(dialog::SETTINGS_SIDE),
            head: Head::Title {
                title,
                sub: sub.map(Sub::Wrap),
            },
            body,
            foot: Foot::Row(self.dialog_buttons(cancel, action)),
            ..Dialog::new("dlg", name, width)
        };
        let card = dialog::dialog(d, t);
        match self {
            Skin::Windows => dialog::scrim(0.0, card, t),
            // A sheet hangs from the top edge of the content, centred across it.
            Skin::Mac => row()
                .key("scrim")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .justify_center()
                .items_start()
                .fill(super::settings_dialog::scrim_color(t))
                .child(card),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_order_follows_the_skin() {
        assert_eq!(Skin::Mac.order("cancel", "action"), ["cancel", "action"]);
        assert_eq!(Skin::Windows.order("cancel", "action"), ["action", "cancel"]);
        assert_eq!(Skin::Mac.action_index(), 1);
        assert_eq!(Skin::Windows.action_index(), 0);
    }

    #[test]
    fn the_flag_names_a_skin() {
        // (The override itself is a process-wide switch: not flipped here, other tests draw the sidebar.)
        assert_eq!(parse("win"), Some(Skin::Windows));
        assert_eq!(parse("mac"), Some(Skin::Mac));
        assert_eq!(parse("linux"), None);
    }
}
