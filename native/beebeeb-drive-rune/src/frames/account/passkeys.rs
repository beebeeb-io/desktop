//! Passkeys in settings (DW-A73 to DW-A76): what each passkey can do, adding one, the menu on
//! one (Rename, Remove) and the confirm before one is removed.
//!
//! Adding a passkey is the system's own dialog (Windows Hello and the Windows WebAuthn API,
//! behind `AccountSource::add_passkey`): no web view, and nothing of it is drawn here.

use std::cell::Cell;

use crate::State;
use crate::theme::tokens::Theme;
use crate::ui::account_form::{self as fm, Field};
use crate::ui::account_set::Look;
use crate::ui::dialog::{self as dlg, Foot, Head, Sub};
use crate::ui::kit;
use crate::ui::menu;
use crate::ui::settings_grid::{
    self as grid, buttons_under, empty_card, group, notice, page, row, Back, End, Header, Notice, NoticeTone, Row,
};
use crate::ui::skin::{self, Skin};
use rune::{col, el, El, Tx};

use super::form::{self, Form, Problem};
use super::forms::button;
use super::source::{AccountSource, Passkey, Password, Refused};
use super::{icons, AccountUi, Dialog, RowKey};

const LINE: &str =
    "An extra way to confirm it's you, and to unlock your data on a new device. It doesn't replace your 12 words.";
const GROUP: &str = "passkeys-group";
const WRONG: &str = "Enter your password to confirm it's you.";

thread_local! {
    /// "Add a passkey" is open (Windows): this page's own state, drawn as a dialog over the list. Per thread, like the
    /// rest of the UI.
    static ADDING: Cell<bool> = const { Cell::new(false) };
    /// Renders only (the scenes): draw the password row as for a source that asks the password.
    static RENDER_PASSWORD: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn adding() -> bool {
    ADDING.with(Cell::get)
}

pub(super) fn set_adding(on: bool) {
    ADDING.with(|c| c.set(on));
}

/// A scene's switch: draw the password row of the add and remove dialogs although the fixture asks none.
pub(super) fn render_password(on: bool) {
    RENDER_PASSWORD.with(|c| c.set(on));
}

/// Open the "Add a passkey" dialog (Windows) with an empty password field in focus.
pub(super) fn open_add(s: &mut State) {
    s.account.form.current = form::secure();
    set_adding(true);
    form::focus(&mut s.account.form, Some(form::CURRENT_KEY));
}

fn needs_password(source: &dyn AccountSource) -> bool {
    source.passkeys_need_password() || RENDER_PASSWORD.with(Cell::get)
}

/// Passkeys can be added here: the source has the system's dialog, and this is a PC (a Mac has the note instead).
fn can_add_here(source: &dyn AccountSource) -> bool {
    source.can_add_passkey() && skin::current() == Skin::Windows
}

/// What a passkey does, in the row's words.
fn does(p: &Passkey) -> &'static str {
    if p.can_unlock {
        "can unlock your data"
    } else if p.unlock_known {
        "sign-in only"
    } else {
        "signs you in"
    }
}

/// Add a passkey, from the page's button: a source that asks the password opens the dialog for it, any other starts.
fn press_add(s: &mut State) {
    let asks = s.account.source.as_deref().is_some_and(needs_password);
    if asks {
        open_add(s);
        return;
    }
    submit_add(&mut s.account);
}

/// Continue in the dialog, or Add where no password is asked. A wrong or empty password keeps the dialog open.
fn submit_add(ui: &mut AccountUi) {
    let Some(source) = ui.source.as_deref_mut() else {
        return;
    };
    let f = &mut ui.form;
    let started = if source.passkeys_need_password() {
        if f.current.text.is_empty() {
            f.problem = Some(Problem::WrongPassword);
            form::focus(f, Some(form::CURRENT_KEY));
            return;
        }
        let started = source.add_passkey(Some(Password::from_field(&f.current.text)));
        // The password has left the field once it is handed over.
        f.current = form::secure();
        started
    } else {
        source.add_passkey(None)
    };
    match started {
        Ok(()) => {
            f.problem = None;
            set_adding(false);
        }
        Err(Refused::WrongPassword | Refused::NotConfirmed) => f.problem = Some(Problem::WrongPassword),
        Err(_) => {
            f.problem = Some(Problem::Offline);
            set_adding(false);
        }
    }
}

/// The dialog's row "Account password / To confirm it's you" with the field at its end, and what the last answer was
/// under it.
fn password_rows(f: &Form, t: &Theme) -> Vec<El> {
    let wrong = f.problem == Some(Problem::WrongPassword);
    let field = fm::bare_field(
        0,
        &Field {
            label: "Account password",
            error: wrong,
            input_key: form::CURRENT_KEY,
            ..Field::default()
        },
        &f.current,
        |s: &mut State| &mut s.account.form.current,
        t,
    );
    let mut out = vec![group(
        "group-dlg-password",
        None,
        vec![row(
            "row-dlg-password",
            Row::new(&crate::theme::icons_settings::PADLOCK, "Account password", End::FieldNarrow(field))
                .description("To confirm it's you"),
            t,
        )],
        None,
        t,
    )];
    if wrong {
        out.push(
            kit::label("field-0-msg", WRONG, grid::grid::ROW_DESC, crate::theme::tokens::red_text(t.dark))
                .role("alert")
                .wrap()
                .w_full()
                .px(grid::grid::GROUP_INSET),
        );
    }
    out
}

/// A dialog on this skin's sheet or card, like Skin::dialog, with no button marked as Enter's (the caller marks one).
fn sheet(name: &str, sub: Option<&str>, body: Vec<El>, cancel: El, action: El, t: &Theme) -> El {
    let skin = skin::current();
    let d = dlg::Dialog {
        enter: None,
        attached: skin == Skin::Mac,
        side: Some(dlg::SETTINGS_SIDE),
        head: Head::Title {
            title: name,
            sub: sub.map(Sub::Wrap),
        },
        body,
        foot: Foot::Row(skin.dialog_buttons(cancel, action)),
        ..dlg::Dialog::new("dlg", name, 440.0)
    };
    let card = dlg::dialog(d, t);
    match skin {
        Skin::Windows => dlg::scrim(0.0, card, t),
        Skin::Mac => rune::row()
            .key("scrim")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .justify_center()
            .items_start()
            .fill(crate::ui::settings_dialog::scrim_color(t))
            .child(card),
    }
}

fn add_dialog(f: &Form, t: &Theme) -> El {
    let empty = f.current.text.is_empty();
    let (mut go_on, _) = button(0, "Continue", Look::Primary, empty, t);
    let (cancel, _) = button(1, "Cancel", Look::Plain, false, t);
    if !empty {
        go_on = go_on.default_button().on_press(super::act(|ui: &mut AccountUi| {
            submit_add(ui);
            None
        }));
    }
    sheet(
        "Add a passkey",
        Some("Windows then asks where to save it: Windows Hello, your phone or a security key."),
        password_rows(f, t),
        cancel.on_press(close_add),
        go_on,
        t,
    )
    .modal(false, close_add)
    .focus_return("passkeys-add")
}

fn close_add(s: &mut State) {
    set_adding(false);
    form::arrive(&mut s.account);
}

pub fn pane(source: &dyn AccountSource, f: &Form, dialog: Option<&Dialog>, t: &Theme) -> (El, Option<El>) {
    let passkeys = source.passkeys();
    let (asks, can_add) = (needs_password(source), can_add_here(source));
    let mut body = Vec::new();
    if f.problem == Some(Problem::Offline) {
        body.push(notice(
            "passkeys-failed",
            Notice {
                tone: NoticeTone::Error,
                text: "The passkey was not added. Nothing was changed.".into(),
                action: None,
            },
            t,
        ));
    }
    let header = Header::new("Passkeys").description(LINE).back(Back {
        label: "Security",
        go: |s: &mut State| {
            crate::ui::settings_shell::esc_up(s);
        },
    });
    let note = (!can_add).then(cannot_add);
    let mut overlay = None;
    if passkeys.is_empty() {
        // None yet.
        body.push(empty_card(
            "passkeys-empty",
            &icons::PASSKEY,
            "No passkeys yet",
            "Use your fingerprint, face or a security key to confirm it's you.",
            t,
        ));
        if let Some(note) = note {
            body.push(note_under(note, t));
        }
    } else {
        let about = match dialog {
            Some(Dialog::PasskeyMenu(id) | Dialog::RemovePasskey(id)) => Some(id.as_str()),
            _ => None,
        };
        let rows = passkeys
            .iter()
            .enumerate()
            .map(|(i, p)| passkey_row(i, p, about == Some(p.id.as_str()), t))
            .collect();
        let mut list = col()
            .key("passkeys")
            .w_full()
            .child(group(GROUP, Some("Your passkeys"), rows, note, t));
        match dialog {
            Some(Dialog::PasskeyMenu(id)) => {
                if let Some(at) = passkeys.iter().position(|p| &p.id == id) {
                    list = list.child(menu(at, source.can_rename_passkey(), t));
                }
            }
            Some(Dialog::RemovePasskey(id)) => {
                overlay = passkeys
                    .iter()
                    .enumerate()
                    .find(|(_, p)| &p.id == id)
                    .map(|(i, p)| remove_confirm(p, i, &passkeys, asks.then(|| password_rows(f, t)), t));
            }
            _ => {}
        }
        body.push(list);
    }
    if let Some(id) = &f.renaming {
        overlay = Some(rename(id, f, t));
    } else if can_add && adding() && overlay.is_none() {
        overlay = Some(add_dialog(f, t));
    }
    if can_add {
        let (add, _) = button(0, "Add a passkey", Look::Primary, false, t);
        body.push(buttons_under("passkeys-add-row", add.key("passkeys-add").on_press(press_add), vec![], t));
    }
    (page(header, body, t), overlay)
}

/// One passkey: its name, when it was added and what it does, and the ⋯ at its end.
fn passkey_row(i: usize, p: &Passkey, selected: bool, t: &Theme) -> El {
    let id = p.id.clone();
    let description = format!("Added {} · {}", p.added, does(p));
    let r = row(
        &row_key(i),
        Row::new(&icons::PASSKEY, p.name.clone(), End::More).description(description),
        t,
    );
    let r = if selected { r.fill(t.selection) } else { r };
    let open = id.clone();
    let r = r.on_press(move |s: &mut State| super::ask(s, Dialog::PasskeyMenu(open.clone())));
    // The row's own keys: Delete is Remove (its confirm), F2 Rename where this source can rename, the Menu key or
    // Shift+F10 the menu.
    super::row_keys(r, move |s: &mut State, k| match k {
        RowKey::Remove => {
            super::ask(s, Dialog::RemovePasskey(id.clone()));
            true
        }
        RowKey::Rename => start_rename(s, id.clone()),
        RowKey::Menu => {
            super::ask(s, Dialog::PasskeyMenu(id.clone()));
            true
        }
    })
}

fn row_key(i: usize) -> String {
    format!("row-passkeys-{i}")
}

/// Where "Add a passkey" would be, when this computer cannot add one: said once, under the list.
fn cannot_add() -> &'static str {
    match skin::current() {
        Skin::Mac => "Passkeys can't be added on this Mac yet. Add one in the web app or on a Windows PC.",
        Skin::Windows => concat!("Passkeys are not available on ", beebeeb_engine::device_word!(), "."),
    }
}

/// The note under a card that is not a group (the empty card), at the group's note's place.
fn note_under(text: &'static str, t: &Theme) -> El {
    el().key("passkeys-note-box")
        .w_full()
        .px(grid::grid::GROUP_INSET)
        .mt(grid::grid::CARD_TO_NOTE - grid::grid::GROUP_GAP)
        .child(
            kit::label("passkeys-note", text, grid::grid::ROW_DESC, t.text_tertiary)
                .wrap()
                .w_full(),
        )
}

/// The menu on one passkey (DW-A75): Rename, Remove. Under the row's ⋯, 16 in from the card's end. A source that
/// cannot rename (no route, or not bound) gets no "Rename" (never a button that cannot work).
fn menu(at: usize, can_rename: bool, t: &Theme) -> El {
    let mut entries = Vec::new();
    if can_rename {
        entries.push(menu::Entry::item("rename", "Rename"));
    }
    entries.push(menu::Entry::Item {
        id: "remove",
        label: "Remove",
        shortcut: None,
        checked: false,
        danger: true,
        off: false,
    });
    // The group's title (17 + 8), the rows above (52 each), then the more button's foot (14 + 28) and a 4 gap.
    let top = 25.0 + 52.0 * at as f32 + 46.0;
    menu::menu_compact(
        "pop-0",
        "Passkey",
        140.0,
        &entries,
        None,
        t,
        |s: &mut State, i: usize, _: &mut Tx| {
            let Some(Dialog::PasskeyMenu(id)) = s.account.dialog.clone() else {
                return;
            };
            let can_rename = s.account.source.as_deref().is_some_and(|x| x.can_rename_passkey());
            if can_rename && i == 0 {
                start_rename(s, id);
            } else {
                super::ask(s, Dialog::RemovePasskey(id));
            }
        },
        |_: &mut State, _: usize| {},
        |s: &mut State, _: &mut Tx| s.account.dialog = None,
    )
    .pin(None, Some(top), Some(16.0), None)
}

/// Start renaming the passkey `id` (the menu's Rename, F2 on its row): the dialog, filled with its name. `false`: this
/// source cannot rename, nothing happens.
pub(super) fn start_rename(s: &mut State, id: String) -> bool {
    let Some(source) = s.account.source.as_deref().filter(|x| x.can_rename_passkey()) else {
        return false;
    };
    let name = source.passkeys().into_iter().find(|p| p.id == id).map(|p| p.name).unwrap_or_default();
    s.account.dialog = None;
    let f = &mut s.account.form;
    form::type_in(&mut f.rename, &name);
    f.renaming = Some(id);
    form::focus(f, Some(form::RENAME_KEY));
    true
}

/// Rename a passkey, here: Beebeeb's name for it only. Enter saves, Esc cancels.
fn rename(id: &str, f: &Form, t: &Theme) -> El {
    let id = id.to_string();
    let field = fm::bare_field(
        0,
        &Field {
            label: "Passkey name",
            input_key: form::RENAME_KEY,
            ..Field::default()
        },
        &f.rename,
        |s: &mut State| &mut s.account.form.rename,
        t,
    );
    let body = vec![group(
        "group-dlg-rename",
        None,
        vec![row(
            "row-dlg-rename",
            Row::new(&icons::PASSKEY, "Passkey name", End::FieldNarrow(field)),
            t,
        )],
        None,
        t,
    )];
    let (cancel, _) = button(0, "Cancel", Look::Plain, false, t);
    let (save, _) = button(1, "Save", Look::Primary, false, t);
    let save = save.default_button().on_press(move |s: &mut State| {
        let ui = &mut s.account;
        let name = ui.form.rename.text.trim().to_string();
        if let Some(source) = ui.source.as_deref_mut()
            && source.rename_passkey(&id, &name)
        {
            ui.form.renaming = None;
        }
    });
    sheet(
        "Rename passkey",
        None,
        body,
        cancel.on_press(|s: &mut State| s.account.form.renaming = None),
        save,
        t,
    )
    .modal(false, |s: &mut State| s.account.form.renaming = None)
}

/// Remove a passkey (DW-A76): the last one that can unlock the data gets the warning in bold.
///
/// The opener is the row (`row-passkeys-<at>`, the menu's Remove or Delete on the row). Once the passkey is removed the
/// next row has that key: focus goes there, else into the list.
fn remove_confirm(passkey: &Passkey, at: usize, all: &[Passkey], password: Option<Vec<El>>, t: &Theme) -> El {
    let title = format!("Remove {}?", passkey.name);
    let last_unlocker = passkey.can_unlock && !all.iter().any(|p| p.id != passkey.id && p.can_unlock);
    let paragraph = if last_unlocker {
        fm::lead_paragraph(
            "It's your only passkey that can unlock your data.",
            "On a new device you'd then need another signed-in device or your 12 words.",
            t,
        )
    } else {
        kit::label(
            "dlg-text-0",
            "You can still sign in with your other passkeys.",
            grid::grid::PAGE_DESC,
            t.text_secondary,
        )
        .wrap()
        .w_full()
    };
    let mut body = vec![paragraph];
    body.extend(password.unwrap_or_default());
    let id = passkey.id.clone();
    let (remove, _) = button(0, "Remove", Look::Danger, false, t);
    let (cancel, _) = button(1, "Cancel", Look::Plain, false, t);
    let remove = remove
        .label(format!("Remove {}, destructive", passkey.name))
        .on_press(move |s: &mut State| {
            let ui = &mut s.account;
            let Some(source) = ui.source.as_deref_mut() else {
                ui.dialog = None;
                return;
            };
            if source.passkeys_need_password() {
                // A password is needed: an empty field keeps the confirm open and asks for it.
                if ui.form.current.text.is_empty() {
                    ui.form.problem = Some(Problem::WrongPassword);
                    form::focus(&mut ui.form, Some(form::CURRENT_KEY));
                    return;
                }
                source.remove_passkey(&id, Some(Password::from_field(&ui.form.current.text)));
                ui.form.current = form::secure();
                ui.form.problem = None;
            } else {
                source.remove_passkey(&id, None);
            }
            ui.dialog = None;
        });
    // Enter is Cancel: the safe choice. Cancel and Esc wipe the password typed into the confirm.
    let card = sheet(&title, None, body, cancel.default_button().on_press(close_wiping), remove, t);
    super::modal_back(card, &row_key(at), &format!("{GROUP}-card"), close_wiping)
}

/// The remove confirm closes with nothing done: what was typed into its password field goes with it.
fn close_wiping(s: &mut State) {
    s.account.dialog = None;
    form::arrive(&mut s.account);
}

/// This page's own state (set-01's slot: a page task keeps what it holds open here).
#[derive(Default)]
pub struct Local;
