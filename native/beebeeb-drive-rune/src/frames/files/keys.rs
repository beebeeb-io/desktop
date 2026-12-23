//! The Files frames' keyboard. The list's keys work with focus on the list or nowhere; an open menu
//! takes the arrows, Enter and Escape; a focused field, button or switch keeps its own keys.
//!
//! | Key | Does |
//! | --- | --- |
//! | Up, Down (+Shift) | select the next row (extend the range), and scroll it into view |
//! | Home, End | the first, the last row |
//! | PageUp, PageDown (+Shift) | a page of rows up, down |
//! | Alt+Up | the parent folder |
//! | F6, Shift+F6 | the next, previous pane (`ui::focus::pane`: toolbar, list, details) |
//! | Ctrl+A | select every row |
//! | Enter | open: a folder in place, a file in its app |
//! | Space | Preview (DW-0408) of a file; nothing on a folder |
//! | Alt+Enter, F2 | Details (DW-0411); Rename in the row (DW-0410: Enter saves, Esc cancels) |
//! | Delete (⌘⌫ on a Mac: `shell::host::trash_key`) | Move to Trash, with Undo |
//! | Ctrl+Z, Ctrl+D | Undo the move to Trash; Duplicate |
//! | Menu, Shift+F10 | the file menu, at the selected row |
//! | Ctrl+Shift+N, Ctrl+N, Ctrl+O | New folder, New file, Upload files (nothing in a folder that takes no additions) |
//! | Ctrl+, | Settings (DW-0701); Ctrl+1..7 are the window's (`shell::host::shell_keys`, RC2-8) |
//! | Alt+Shift+P | the details panel |
//! | Alt+Left, Backspace; Alt+Right | back; forward |
//! | Ctrl+F | Search names |
//! | Escape | close the menu, else clear the selection |
//! | Right, Left (file menu) | into Open With's submenu on its first line; back to "Open With" (also Escape) |

use super::Intent;
use crate::State;
use crate::ui::file_list::ROW_H;
use crate::ui::keys::SEARCH_KEY;
use crate::ui::menu;
use rune::{Key, KeyEvent, Tx};

fn menu_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // Open With's submenu (DW-1562): Right-arrow into it, its own lines, Left-arrow and Escape back out.
    if let Some(handled) = super::open_with_menu::key(s, ev, tx) {
        return handled;
    }
    let Some(open) = s.actions.menu else { return false };
    let entries = s.menu_entries(open.kind);
    let hot = match ev.key {
        Key::Down => menu::step(&entries, open.hot, 1),
        Key::Up => menu::step(&entries, open.hot, -1),
        Key::Home => menu::step(&entries, None, 1),
        Key::End => menu::step(&entries, None, -1),
        Key::Enter => {
            if let Some(hot) = open.hot {
                s.pick_menu(hot, tx);
            }
            return true;
        }
        Key::Escape => {
            s.close_menu_tx(tx);
            return true;
        }
        // Type-to-select: the next item that starts with the letter.
        Key::Text(ref typed) if !ev.mods.cmd && !ev.mods.ctrl && !ev.mods.alt => {
            let typed = typed.to_lowercase();
            let from = open.hot.map_or(0, |h| h + 1);
            (0..entries.len()).map(|n| (from + n) % entries.len()).find(|&i| {
                matches!(entries[i], menu::Entry::Item { label, off: false, .. }
                    if !typed.trim().is_empty() && label.to_lowercase().starts_with(&typed))
            })
        }
        // A menu is modal: no other key reaches the list under it.
        _ => return true,
    };
    if let (Some(hot), Some(open)) = (hot, s.actions.menu.as_mut()) {
        open.hot = Some(hot);
        // Keyboard focus goes with the highlight, so a screen reader says the item it is on.
        if let Some(key) = menu::item_key("menu", &entries, hot) {
            tx.focus(key, false);
        }
    }
    true
}

/// Where the Menu key opens the file menu when no row has focus: on the selected row.
fn menu_point(s: &State) -> (f32, f32) {
    let row = s.selected.unwrap_or(0) as f32;
    (430.0, 110.0 + 4.0 + row * ROW_H + 22.0)
}

/// Rows in one page: what the window's height holds under the toolbar and headers.
fn page_rows(s: &State) -> usize {
    (((s.actions.window.1 - 200.0) / ROW_H) as usize).max(1)
}

fn reveal(row: Option<usize>, tx: &mut Tx) -> bool {
    if let Some(row) = row {
        // Also a row outside the realised window of a 5,000-row folder.
        tx.scroll_into_view(format!("row-{row}"));
    }
    row.is_some()
}

/// After the folder changed: the keyboard stays in the list (the table, or the empty folder's
/// area), so the next key is still the list's.
pub(super) fn focus_list(s: &State, tx: &mut Tx) {
    tx.focus(
        if s.list_error.is_some() {
            "file-list-error"
        } else if s.listing.items.is_empty() && s.can_add() {
            "empty-area"
        } else {
            "rows"
        },
        false,
    );
}

pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // A dialog takes every key; so does a name being typed in a row (its field has the keyboard,
    // and what the field does not use is nobody's).
    if let Some(handled) = super::protected::key(s, ev, tx) {
        return handled;
    }
    if s.actions.dialog.is_some() {
        return s.dialog_key(ev, tx);
    }
    if s.actions.rename.is_some() {
        if ev.key == Key::Escape {
            s.cancel_rename(tx);
        }
        return true;
    }
    // Enter on New or Sort opens (closes) its menu, as Space does: Rune leaves Return on a button to the app (RC2-8).
    if ev.key == Key::Enter && ev.mods == rune::Mods::default() {
        let kind = match tx.focused() {
            Some("new-btn") if s.can_add() => Some(super::MenuKind::New),
            Some("sort-btn") => Some(super::MenuKind::Sort),
            _ => None,
        };
        if let Some(kind) = kind {
            if !tx.key_repeat() {
                s.toggle_menu(kind);
            }
            return true;
        }
    }
    if s.actions.menu.is_some() {
        return menu_key(s, ev, tx);
    }
    let m = ev.mods;
    // The window's shortcuts, wherever focus is.
    if ev.is_command('f') {
        // Search opens with its recent searches (DW-0801), wherever focus was.
        crate::frames::search::open(s, tx);
        return true;
    }
    if let Key::Command(c) = ev.key {
        match c {
            // Nothing is added to Backups, a service folder, Trash or Shared with me (DW-0414).
            'n' | 'o' if !s.can_add() => return false,
            'n' if m.shift => {
                s.begin_new_folder();
            }
            'n' => s.intent(Intent::Frame("DW-1521")),
            'o' => s.intent(Intent::Frame("DW-0415")),
            ',' => s.intent(Intent::Frame("DW-0701")),
            _ => return list_key(s, ev, tx),
        }
        return true;
    }
    // Back and Forward are the window's, wherever focus is (but a field keeps its own Alt+arrows).
    let in_field = tx.focused() == Some(SEARCH_KEY);
    if m.alt && !in_field && matches!(ev.key, Key::Left | Key::Right) {
        // The same steps the toolbar's arrows and the Mac's View menu take (`super::nav`).
        return if ev.key == Key::Left {
            super::nav::back(s, tx)
        } else {
            super::nav::forward(s, tx)
        };
    }
    if m.alt && !in_field && ev.key == Key::Up {
        return super::nav::up(s, tx);
    }
    if m.alt && m.shift && matches!(&ev.key, Key::Text(p) if p.eq_ignore_ascii_case("p")) {
        s.show_detail_pane = !s.show_detail_pane;
        return true;
    }
    list_key(s, ev, tx)
}

/// Whether Backspace with these modifiers is Back. On a Mac ⌘⌫ is Move to Trash, which the shell hands in as Delete.
fn goes_back(m: rune::Mods, mac: bool) -> bool {
    !(mac && m.cmd)
}

fn list_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // The list's keys are the list's: with focus on a row or nowhere.
    if tx
        .focused()
        .is_some_and(|key| !matches!(key, "rows" | "empty-area" | "file-list-error"))
    {
        return false;
    }
    let m = ev.mods;
    let count = s.listing.items.len();
    match ev.key {
        Key::Down => reveal(s.arrow(1, m.shift), tx),
        Key::Up => reveal(s.arrow(-1, m.shift), tx),
        Key::PageDown | Key::PageUp if count > 0 && !m.alt => {
            let page = page_rows(s) as isize;
            reveal(s.arrow(if ev.key == Key::PageDown { page } else { -page }, m.shift), tx)
        }
        Key::Home if count > 0 => {
            if m.shift {
                s.extend_to(0);
            } else {
                s.select_only(0);
            }
            reveal(Some(0), tx)
        }
        Key::End if count > 0 => {
            if m.shift {
                s.extend_to(count - 1);
            } else {
                s.select_only(count - 1);
            }
            reveal(Some(count - 1), tx)
        }
        Key::Command('a') => {
            s.select_all();
            true
        }
        Key::Command('z') => s.undo(tx),
        Key::Command('d') => s.duplicate_selected(tx),
        // A held Enter opens once, never the same file again and again.
        Key::Enter if tx.key_repeat() => true,
        Key::Enter if m.alt && s.selected.is_some() => {
            s.intent(Intent::Frame("DW-0411"));
            true
        }
        Key::Enter if s.selected.is_some() => {
            if s.open_selection(tx) {
                focus_list(s, tx);
            }
            true
        }
        // Preview: of a file. On a folder Space does nothing (DW-0402: "Preview is dimmed").
        Key::Text(ref space) if space == " " && s.selected.is_some() => s.preview(),
        Key::Function(2) if s.selected.is_some() => s.begin_rename(tx),
        Key::Delete => s.trash_selection(tx),
        Key::ContextMenu if s.selected.is_some() => {
            s.open_file_menu(menu_point(s));
            true
        }
        Key::Function(10) if m.shift && s.selected.is_some() => {
            s.open_file_menu(menu_point(s));
            true
        }
        Key::Backspace if goes_back(m, cfg!(target_os = "macos")) => {
            let moved = s.back();
            if moved {
                focus_list(s, tx);
            }
            moved
        }
        Key::Escape if !s.selected_rows().is_empty() => {
            s.clear_selection();
            true
        }
        // Letters jump to the first name that starts with them (DW-0420b).
        Key::Text(ref typed) if !m.cmd && !m.ctrl && !m.alt => s.type_to(typed, tx),
        _ => false,
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn backspace_goes_back_but_never_with_cmd_on_a_mac() {
        let cmd = rune::Mods {
            cmd: true,
            ..Default::default()
        };
        assert!(goes_back(rune::Mods::default(), true) && goes_back(rune::Mods::default(), false));
        assert!(!goes_back(cmd, true));
        assert!(!goes_back(rune::Mods { shift: true, ..cmd }, true));
        assert!(goes_back(cmd, false), "elsewhere Ctrl changes nothing");
    }

    #[test]
    fn a_page_is_at_least_one_row() {
        let mut s = crate::init();
        s.actions.window = (800.0, 0.0);
        assert_eq!(page_rows(&s), 1);
        s.actions.window = (800.0, 200.0 + ROW_H * 10.0 + 1.0);
        assert_eq!(page_rows(&s), 10);
    }
}
