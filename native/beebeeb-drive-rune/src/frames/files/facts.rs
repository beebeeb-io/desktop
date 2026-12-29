//! Details (DW-0411) and Version history (DW-0413): two dialogs about one file.
//!
//! Details lists what the source knows of the file, the same rows as the iPhone's Details; its
//! last row goes to Version history. Version history lists the file's versions, the current
//! one first, and Restore makes an earlier one current: one call (`FilesSource::restore_version`)
//! per press, and the list is read again from the source, so what is drawn afterwards is what
//! the source has. Restoring deletes nothing: the version that was current stays in the list.

use super::actions_data::{versions_words, Version};
use super::dialogs::{self, Dialog};
use super::share::{big_tile, file_head};
use super::source::{Action, ActionError, Read};
use crate::source::DriveItem;
use crate::theme::scale;
use crate::theme::tokens::{type_, Theme};
use crate::ui::settings_controls::{self as controls, Emphasis};
use crate::ui::settings_list::{self as lists, Item, Trailing};
use crate::ui::settings_shell::SUB;
use crate::ui::{banner, button, kit};
use crate::State;
use rune::{col, el, row, El, Tx};

#[cfg(test)]
#[path = "version_history_tests.rs"]
mod version_history_tests;

impl State {
    /// The one selected item, when exactly one is.
    fn one_selected(&self) -> Option<DriveItem> {
        self.only_selected().cloned()
    }

    /// Details (Alt+Enter, the file menu): the dialog for the one selected item.
    pub fn begin_details(&mut self) -> bool {
        let Some(item) = self.one_selected() else {
            return false;
        };
        self.close_menu();
        self.actions.dialog = Some(Dialog::Details(Box::new(item.clone())));
        if !item.is_folder {
            self.actions.source.ask_versions(&item);
        }
        true
    }

    /// Version history… (the file menu, the details panel, Details' last row): of one file.
    pub fn begin_versions(&mut self) -> bool {
        let item = match &self.actions.dialog {
            // From Details: the file it is about.
            Some(Dialog::Details(item)) => Some((**item).clone()),
            _ => self.one_selected(),
        };
        match item {
            Some(item) => self.begin_versions_for(item),
            None => false,
        }
    }

    /// Version history… of this file, whatever Files' list has selected (Search, Photos and the viewer ask it): the
    /// same dialog and source call as [`State::begin_versions`]. A folder has none.
    pub fn begin_versions_for(&mut self, item: DriveItem) -> bool {
        if item.is_folder {
            return false;
        }
        self.close_menu();
        self.actions.dialog = Some(Dialog::Versions(Box::new(item.clone())));
        self.actions.source.ask_versions(&item);
        true
    }

    /// Restore: the version with this id becomes the current one. The dialog stays and shows
    /// the list as the source has it now; a failure says so (DW-0109) and changes nothing. A file of a
    /// backup is changed by the backup alone: said, and the source is not asked.
    pub fn restore_version(&mut self, version: &str, tx: &mut Tx) {
        let Some(Dialog::Versions(item)) = self.actions.dialog.clone() else {
            return;
        };
        if self.needs_session(tx) {
            return;
        }
        if fixed(self, &item) {
            self.failed(Action::RestoreVersion, ActionError::Protected, tx);
            return;
        }
        self.forget_undo();
        if let Err(why) = self.actions.source.restore_version(&item, version) {
            self.failed(Action::RestoreVersion, why, tx);
        }
    }

    /// A double-click on a version: Preview (DW-0408) of the file.
    pub fn preview_version(&mut self) {
        let Some(Dialog::Versions(item)) = self.actions.dialog.clone() else {
            return;
        };
        self.open_preview(*item);
    }
}

/// "Yes", "No": is there a copy on this PC?
fn on_this_pc(item: &DriveItem) -> &'static str {
    match item.place() {
        Some("on_this_pc" | "available_offline") => "Yes",
        _ => "No",
    }
}

fn done(index: usize, t: &Theme) -> El {
    row().center_y().justify_end().child(
        banner::pressable(button::outline_button(&format!("btn-{index}"), "Done", None, t), State::close_dialog)
            .default_button()
            // The keyboard arrives here, never on Restore or Version history.
            .autofocus(),
    )
}

pub fn details(s: &State, item: &DriveItem, t: &Theme) -> El {
    let d = s.actions.source.details(item, &s.listing.folder.name);
    let versions = s.actions.source.versions(item);
    let mut rows: Vec<El> = Vec::new();
    let add = |title: &str, piece: Trailing, rows: &mut Vec<El>| {
        let index = rows.len();
        let mut it = Item::new(None, title).trailing(piece);
        if index > 0 {
            it = it.ruled();
        }
        rows.push(lists::item(0, index, &it, t));
    };
    if !d.size.is_empty() {
        add("Size", Trailing::Mono(d.size.clone()), &mut rows);
    }
    add("Changed", Trailing::Mono(d.changed.clone()), &mut rows);
    if let Some(added) = &d.added {
        add("Added", Trailing::Mono(added.clone()), &mut rows);
    }
    add("Where", Trailing::Value(d.where_.clone()), &mut rows);
    add(
        concat!("On ", beebeeb_engine::device_word!()),
        Trailing::Value(on_this_pc(item).to_string()),
        &mut rows,
    );
    // Every item is: there is no other kind of file in Beebeeb.
    // The words name what the line is about: the file itself, or the files in a folder.
    let encrypted = if item.is_folder {
        "The files in it, end to end"
    } else if crate::ui::detail_pane::is_picture(&item.name) {
        "The file, end to end"
    } else {
        "Yes, end to end"
    };
    add("Encrypted", Trailing::Value(encrypted.to_string()), &mut rows);
    // The versions, counted from the source's own list; else what its details say.
    let count = if versions.is_empty() {
        d.versions.clone()
    } else {
        Some(versions_words(versions.len()))
    };
    if let Some(count) = count.filter(|_| !item.is_folder) {
        let index = rows.len();
        let it = Item::new(None, "Version history")
            .trailing(Trailing::Value(count))
            // No hairline above it: the board wraps this row in its link, so the rule between
            // neighbouring rows does not apply.
            .opens();
        // Enter on it opens the versions; Done is Enter's from anywhere else.
        rows.push(banner::pressable(lists::item(0, index, &it, t), |s: &mut State, _: &mut Tx| {
            s.begin_versions();
        }));
    }
    let body = vec![
        file_head(item, &item.name, &d.kind, false, 40.0, t),
        lists::list(0, None, rows, None, t),
    ];
    dialogs::shell("Details", 420.0, "Details", None, body, done(0, t), t)
}

/// One version (`.kit-item` with a 28 pt tile): when, how large, and Restore, or "Current". `fixed`: the file
/// is in a backup, so no version has Restore.
fn version_row(index: usize, button: usize, item: &DriveItem, v: &Version, fixed: bool, t: &Theme) -> El {
    let key = format!("item-0-{index}");
    let sub = if v.current {
        format!("{} \u{00B7} Current version", v.size)
    } else {
        v.size.clone()
    };
    let mut name = format!("{}, {sub}", v.when);
    if let Some(device) = &v.changed_on {
        name = format!("{name}. Changed on {device}");
    }
    let mut r = row()
        .key(key.clone())
        .role("listitem")
        .label(name)
        .w_full()
        .min_h(40.0)
        .px(scale::space::S10)
        .gap(scale::space::S8)
        .center_y()
        .on_double_press(|s: &mut State| s.preview_version());
    if let Some(device) = &v.changed_on {
        // "Each row says which device made the change on hover."
        r = r.help(format!("Changed on {device}"));
    }
    if index > 0 {
        r = r.child(
            el().key(format!("{key}-rule"))
                .pin(Some(10.0), Some(0.0), Some(0.0), None)
                .h(kit::HAIR)
                .fill(t.separator),
        );
    }
    r = r.child(big_tile(&key, item, 28.0, t)).child(
        col()
            .key(format!("{key}-text"))
            .grow(1.0)
            .min_w(0.0)
            .gap(1.0)
            .child(kit::label(format!("{key}-title"), v.when.clone(), type_::ITEM_TITLE, t.text).truncate())
            .child(kit::label(format!("{key}-sub"), sub, SUB, t.text_tertiary).truncate()),
    );
    if v.current {
        r.child(crate::ui::pill::pill(
            &format!("{key}-pill"),
            "Current",
            crate::ui::pill::Tone::Neutral,
            false,
            t,
        ))
    } else if fixed {
        r
    } else {
        let id = v.id.clone();
        r.child(banner::pressable(
            controls::button(button, "Restore", None, Emphasis::Plain, t).description(format!(
                "Makes the version of {} the current one. No version is deleted.",
                v.when
            )),
            move |s: &mut State, tx: &mut Tx| s.restore_version(&id, tx),
        ))
    }
}

/// Is this file in a backup, so that no version of it can be restored? The folder shown says it for its own files,
/// the list of versions for a file opened from anywhere else.
fn fixed(s: &State, item: &DriveItem) -> bool {
    s.protects(std::slice::from_ref(item)) || s.actions.source.versions_fixed(item)
}

pub fn versions(s: &State, item: &DriveItem, t: &Theme) -> El {
    let all = s.actions.source.versions(item);
    let fixed = fixed(s, item);
    let sub = if all.is_empty() {
        item.name.clone()
    } else {
        format!("{} \u{00B7} {}", item.name, versions_words(all.len()))
    };
    let mut body = Vec::new();
    let mut buttons = 0;
    if all.is_empty() {
        // A source that knows no versions (nothing is connected): say so, list nothing. A source that reads
        // them later says it is reading, or why it could not.
        let line = match s.actions.source.versions_state(item) {
            Read::Loading => "Loading the versions\u{2026}",
            Read::Failed(ActionError::Offline) => "Version history needs a connection.",
            _ => "The versions of this file can't be shown right now.",
        };
        body.push(kit::label("dlg-text-0", line, SUB, t.text_tertiary));
    } else {
        let rows = all
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let row = version_row(i, buttons, item, v, fixed, t);
                if !v.current && !fixed {
                    buttons += 1;
                }
                row
            })
            .collect();
        body.push(lists::list(0, None, rows, None, t));
        body.push(
            kit::label(
                "dlg-text-0",
                "Earlier versions are kept for 30 days and count toward your storage.",
                type_::CAPTION,
                t.text_tertiary,
            )
            .wrap(),
        );
        if fixed {
            body.push(
                kit::label(
                    "dlg-text-1",
                    "This file is in a backup, so an earlier version can't be restored here.",
                    type_::CAPTION,
                    t.text_tertiary,
                )
                .wrap(),
            );
        }
    }
    dialogs::shell_scrolling(
        "Version history",
        440.0,
        "Version history",
        Some(&sub),
        body,
        done(buttons, t),
        t,
    )
}
