//! The two dialogs of the Files frames: New folder (DW-0417) and Move to (DW-0409).
//!
//! A dialog sits in the middle of the window under the caption, on a scrim; it is modal: Tab
//! stays inside it, Esc and Cancel close it, Return presses its amber button. What it does is a
//! call on `FilesSource` (`new_folder`, `move_to`); a name is checked by `names::check_on` first.
//!
//! The card and the scrim are `ui::dialog`'s, the ones `ui::settings_dialog::dialog` draws;
//! `shell` adds what the Files window needs around them: the scrim under the caption bar, a
//! footer that can stack its buttons (`.wn-dlg-foot.is-stack`, DW-0409: the caller's `col()`),
//! and the modal layer with the dialog's own key.

use super::names::{self, NameError};
use super::source::{Action, ActionError};
use crate::State;
use crate::source::{Crumb, DriveItem};
use crate::theme::scale;
use crate::theme::tokens::{Theme, radius};
use crate::theme::{icons, icons_settings};
use crate::ui::settings_dialog::{self, Weight};
use crate::ui::settings_list::VALUE_MONO;
use crate::ui::settings_shell::SUB;
use crate::ui::skin;
use crate::ui::view_state::{self, ViewState};
use crate::ui::{banner, button, dialog, field, kit};
use rune::{Color, El, KeyEvent, TextEdit, TextStyle, Tx, col, el, row};

/// The key of the New folder dialog's text input.
pub const NAME_INPUT: &str = "new-folder-name";

/// Which dialog is open.
#[derive(Clone, Debug)]
pub enum Dialog {
    NewFolder(NewFolder),
    Move(MoveTo),
    /// Share (DW-0407).
    Share(super::share::Share),
    /// Details of one item (DW-0411).
    Details(Box<DriveItem>),
    /// Version history of one file (DW-0413).
    Versions(Box<DriveItem>),
    /// Preview in the window (DW-0408, DW-0408b).
    Preview(Box<super::preview::Panel>),
    /// The question before a delete in somebody else's folder that Undo cannot bring back.
    SharedDelete(super::shared_delete::Asked),
}

/// New folder (DW-0417): where it goes. The name is `Actions::name_edit`.
#[derive(Clone, Debug)]
pub struct NewFolder {
    /// The folder it goes into (`None`: the root), and that folder's name.
    pub parent: Option<String>,
    pub parent_name: String,
    /// Asked from the Move dialog: Create goes back to it, with the new folder chosen.
    pub back_to: Option<Box<MoveTo>>,
}

/// Move to (DW-0409): what moves, the folder the dialog shows, and the one chosen in it.
#[derive(Clone, Debug)]
pub struct MoveTo {
    pub items: Vec<DriveItem>,
    /// The way to the folder shown, the root first.
    pub path: Vec<Crumb>,
    /// The folders offered: no Backups, no service folder, none of the folders being moved.
    pub choices: Vec<DriveItem>,
    /// The chosen one. `None`: the items go into the folder shown.
    pub picked: Option<usize>,
    /// Why the last Move did not happen (a name already used there).
    pub error: Option<String>,
    /// The folder could not be read: why. Try again reads it again (`State::move_retry`).
    pub failed: Option<crate::source::SourceError>,
    /// Who asked: Files' own Move, or Photos (a Move of photos; the folder to add in Photo sources).
    pub purpose: Purpose,
}

/// What the Move dialog is for. Photos borrows the dialog: its folders are the Files tree, so the picker is the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Move the items of the Files window (DW-0409).
    Files,
    /// Move photos (DW-0409 from Photos): `items` are the photos' files.
    PhotosMove,
    /// Choose a folder for Photo sources (DW-0604): nothing moves, `items` is empty.
    PhotosFolder,
}

impl MoveTo {
    /// What a read of the folder shown gave: its folders (`picked` chosen, the first when `None`), or why not.
    fn set_choices(&mut self, read: Result<Vec<DriveItem>, crate::source::SourceError>, picked: Option<usize>) {
        match read {
            Ok(choices) => {
                self.picked = picked.or(if choices.is_empty() { None } else { Some(0) });
                self.choices = choices;
                self.failed = None;
            }
            Err(why) => {
                self.choices = Vec::new();
                self.picked = None;
                self.failed = Some(why);
            }
        }
    }

    /// The folder shown.
    pub fn here(&self) -> &Crumb {
        // `path` always holds the root.
        &self.path[self.path.len() - 1]
    }

    /// Where Move puts the items: the chosen folder, else the folder shown.
    pub fn target(&self) -> Crumb {
        match self.picked.and_then(|i| self.choices.get(i)) {
            Some(folder) => Crumb {
                id: Some(folder.id.clone()),
                name: folder.name.clone(),
            },
            None => self.here().clone(),
        }
    }

    /// Nothing to do: the items are there already. A Photos move names no parent folder (the library knows the names of
    /// the folders above a photo, not their ids), so it is never "there already"; choosing a folder for Photo sources
    /// has nothing to do at the root (the whole of Files is not a folder to add).
    pub fn is_where_they_are(&self) -> bool {
        let target = self.target().id;
        match self.purpose {
            Purpose::Files => self.items.iter().all(|item| item.parent_id == target),
            Purpose::PhotosMove => false,
            Purpose::PhotosFolder => target.is_none(),
        }
    }

    /// "Contract draft.pdf", or "3 items".
    pub fn subject(&self) -> String {
        if self.purpose == Purpose::PhotosFolder {
            return "Photos shows the pictures and videos in it, with its subfolders".to_string();
        }
        match &self.items[..] {
            [one] => one.name.clone(),
            many => format!("{} items", many.len()),
        }
    }
}

/// "48 items", "1 item".
fn item_count(folder: &DriveItem) -> String {
    match folder.child_count {
        Some(1) => "1 item".to_string(),
        Some(n) => format!("{n} items"),
        None => String::new(),
    }
}

/// Enter with no modifier: what a focused control in a dialog hears itself, so that Return
/// never goes on to the dialog's default button from another control.
pub(super) fn plain_enter(ev: &KeyEvent) -> bool {
    ev.key == rune::Key::Enter && !(ev.mods.shift || ev.mods.cmd || ev.mods.alt || ev.mods.ctrl)
}

impl State {
    /// The folders the Move dialog offers inside `folder`: the rows of the source that are
    /// folders, without Backups and service folders (DW-0409) and without what is being moved.
    fn move_choices(
        &self,
        folder: Option<&str>,
        moving: &[DriveItem],
    ) -> Result<Vec<DriveItem>, crate::source::SourceError> {
        let listing = self.source.list(folder)?;
        Ok(listing
            .items
            .into_iter()
            .filter(|i| i.is_folder && !i.is_protected && !moving.iter().any(|m| m.id == i.id))
            .collect())
    }

    /// Try again on the Move dialog's folders: the folder shown is read again.
    pub fn move_retry(&mut self) {
        if self.refused_in_a_dialog() {
            return;
        }
        let Some(m) = self.move_dialog() else { return };
        let (here, moving) = (m.here().id.clone(), m.items.clone());
        let read = self.move_choices(here.as_deref(), &moving);
        if let Some(m) = self.move_dialog() {
            m.set_choices(read, None);
        }
    }

    /// Move… (DW-0409): the dialog on the root's folders, the first one chosen. Nothing that is
    /// protected moves (DW-0425 says why, in its own frame).
    pub fn begin_move(&mut self, tx: &mut Tx) -> bool {
        if self.needs_session(tx) {
            return true;
        }
        let items = self.selected_items();
        if items.is_empty() {
            return false;
        }
        if self.keeps_unchanged(&items) {
            self.failed(Action::Move, ActionError::Protected, tx);
            return true;
        }
        // A move to Trash of one of them is on its way: it is not moved anywhere else (review of 2468, L320).
        if self.trash_on_its_way(&items) {
            self.failed(Action::Move, ActionError::InFlight, tx);
            return true;
        }
        self.open_move(items);
        true
    }

    /// The Move dialog for these items, on the root's folders, the first one chosen.
    pub fn open_move(&mut self, items: Vec<DriveItem>) {
        self.open_move_for(items, Purpose::Files);
    }

    /// The same dialog for Photos: its photos' files to move (`PhotosMove`), or a folder to choose (`PhotosFolder`, no items).
    pub fn open_move_for(&mut self, items: Vec<DriveItem>, purpose: Purpose) {
        let root = self
            .listing
            .path
            .first()
            .filter(|crumb| !crumb.is_shared())
            .cloned()
            .unwrap_or_else(Crumb::files);
        let read = self.move_choices(root.id.as_deref(), &items);
        self.actions.menu = None;
        self.actions.rename = None;
        let mut m = MoveTo {
            picked: None,
            items,
            path: vec![root],
            choices: Vec::new(),
            failed: None,
            error: None,
            purpose,
        };
        m.set_choices(read, None);
        self.actions.dialog = Some(Dialog::Move(m));
    }

    fn move_dialog(&mut self) -> Option<&mut MoveTo> {
        match self.actions.dialog.as_mut() {
            Some(Dialog::Move(m)) => Some(m),
            _ => None,
        }
    }

    /// A click on a folder of the Move dialog: choose it.
    pub fn move_pick(&mut self, index: usize) {
        if let Some(m) = self.move_dialog()
            && index < m.choices.len()
        {
            m.picked = Some(index);
            m.error = None;
        }
    }

    /// Up and Down in the Move dialog.
    pub fn move_step(&mut self, delta: isize) {
        if let Some(m) = self.move_dialog()
            && !m.choices.is_empty()
        {
            let last = m.choices.len() - 1;
            m.picked = Some(match m.picked {
                Some(i) => i.saturating_add_signed(delta).min(last),
                None if delta < 0 => last,
                None => 0,
            });
            m.error = None;
        }
    }

    /// A dialog that was open when the shell's session gate closed (New folder, Move to): it
    /// closes through the wiping path and its source is not asked. `true`: refused.
    pub(super) fn refused_in_a_dialog(&mut self) -> bool {
        if !self.refused_without_session() {
            return false;
        }
        super::reset::close_dialogs(self);
        true
    }

    /// A double-click on a folder of the Move dialog (or Right): go into it.
    pub fn move_into(&mut self, index: usize) {
        if self.refused_in_a_dialog() {
            return;
        }
        let Some(m) = self.move_dialog() else { return };
        let Some(folder) = m.choices.get(index).cloned() else {
            return;
        };
        let moving = m.items.clone();
        let read = self.move_choices(Some(&folder.id), &moving);
        if let Some(m) = self.move_dialog() {
            m.path.push(Crumb {
                id: Some(folder.id),
                name: folder.name,
            });
            m.set_choices(read, None);
            // Going into a folder chooses nothing in it.
            m.picked = None;
            m.error = None;
        }
    }

    /// A click on a folder of the Move dialog's path (or Left, Backspace: one up).
    pub fn move_up_to(&mut self, depth: usize) {
        if self.refused_in_a_dialog() {
            return;
        }
        let Some(m) = self.move_dialog() else { return };
        if depth + 1 >= m.path.len() {
            return;
        }
        let left = m.path[depth + 1].id.clone();
        let here = m.path[depth].id.clone();
        let moving = m.items.clone();
        let read = self.move_choices(here.as_deref(), &moving);
        if let Some(m) = self.move_dialog() {
            m.path.truncate(depth + 1);
            m.set_choices(read, None);
            // The folder just left is the chosen one, as in a file picker.
            m.picked = m.choices.iter().position(|c| Some(&c.id) == left.as_ref());
            m.error = None;
        }
    }

    /// "Move to Documents": move the items and close the dialog. A name already used in the
    /// target keeps the dialog open and says so (DW-0410b's rule).
    pub fn commit_move(&mut self, tx: &mut Tx) {
        if !matches!(self.actions.dialog, Some(Dialog::Move(_))) {
            return;
        }
        if self.refused_in_a_dialog() {
            return;
        }
        // The dialog is taken out while the source is asked (no copy of its folders and items),
        // and put back wherever it stays open.
        let Some(Dialog::Move(mut m)) = self.actions.dialog.take() else {
            return;
        };
        if m.purpose == Purpose::PhotosFolder {
            // Choosing only: the folder goes to Photo sources, nothing here moves.
            match m.target().id {
                Some(folder) => self.photos.folder_chosen(&folder),
                None => self.actions.dialog = Some(Dialog::Move(m)),
            }
            return;
        }
        // A move to Trash of one of them began while the dialog was open: the dialog closes, nothing is moved
        // (review of 2468, L320).
        if self.trash_on_its_way(&m.items) {
            self.failed(Action::Move, ActionError::InFlight, tx);
            return;
        }
        if m.is_where_they_are() {
            self.actions.dialog = Some(Dialog::Move(m));
            return;
        }
        let target = m.target();
        // What the target already holds, where it can be read.
        if let Ok(there) = self.source.list(target.id.as_deref()) {
            let others = there.items.iter().map(|o| (o.name.as_str(), o.is_folder));
            if let Some(taken) = names::first_taken(m.items.iter().map(|item| item.name.as_str()), others) {
                m.error = Some(taken.message());
                self.actions.dialog = Some(Dialog::Move(m));
                return;
            }
        }
        let for_photos = m.purpose == Purpose::PhotosMove;
        match self.actions.source.move_to(&m.items, target.id.as_deref()) {
            Ok(()) if for_photos => self.photos.moved(),
            Err(why) if for_photos && why != ActionError::NameTaken => self.photos.move_left(why),
            Ok(()) => {
                self.forget_undo();
                if self.listing.folder.id != target.id {
                    let moved: std::collections::HashSet<&str> = m.items.iter().map(|i| i.id.as_str()).collect();
                    self.listing.items.retain(|row| !moved.contains(row.id.as_str()));
                    self.clear_selection();
                }
                self.focus_list(tx);
            }
            Err(ActionError::NameTaken) => {
                let taken = NameError::Taken {
                    name: m.items[0].name.clone(),
                    folder: m.items[0].is_folder,
                };
                m.error = Some(taken.message());
                self.actions.dialog = Some(Dialog::Move(m));
            }
            Err(why) => self.failed(Action::Move, why, tx),
        }
    }

    /// New folder (DW-0417), in the folder shown: the dialog, "Untitled folder" selected.
    pub fn begin_new_folder(&mut self) -> bool {
        if self.refused_without_session() {
            return true;
        }
        if !self.can_add() {
            return false;
        }
        let parent = self.listing.folder.clone();
        let taken: Vec<&str> = self.listing.items.iter().map(|i| i.name.as_str()).collect();
        let name = names::untitled_folder(taken.iter().copied());
        self.open_new_folder(parent, name, None);
        true
    }

    /// New folder, asked from the Move dialog: in the folder that dialog shows.
    pub fn begin_new_folder_in_move(&mut self, tx: &mut Tx) {
        if self.refused_in_a_dialog() {
            return;
        }
        tx.focus(NAME_INPUT, false);
        let Some(Dialog::Move(m)) = self.actions.dialog.clone() else {
            return;
        };
        let parent = m.here().clone();
        let name = match self.source.list(parent.id.as_deref()) {
            Ok(there) => names::untitled_folder(there.items.iter().map(|i| i.name.as_str())),
            Err(_) => "Untitled folder".to_string(),
        };
        self.open_new_folder(parent, name, Some(Box::new(m)));
    }

    fn open_new_folder(&mut self, parent: Crumb, name: String, back_to: Option<Box<MoveTo>>) {
        let mut edit = TextEdit::new(name);
        edit.set_selection(0, edit.text.len());
        self.actions.name_edit = edit;
        self.actions.name_error = None;
        self.actions.menu = None;
        self.actions.rename = None;
        self.actions.dialog = Some(Dialog::NewFolder(NewFolder {
            parent: parent.id,
            parent_name: parent.name,
            back_to,
        }));
    }

    /// Cancel, Esc: close the dialog. New folder asked from Move goes back to Move.
    pub fn close_dialog(&mut self, tx: &mut Tx) {
        if matches!(self.actions.dialog, Some(Dialog::Preview(_))) {
            self.actions.source.cancel_preview();
        }
        match self.actions.dialog.take() {
            Some(Dialog::NewFolder(NewFolder {
                back_to: Some(back), ..
            })) => self.actions.dialog = Some(Dialog::Move(*back)),
            Some(_) => self.focus_list(tx),
            None => {}
        }
        self.actions.name_error = None;
        // A link's password does not outlive its dialog: cleared, and the old edit dropped
        // (it zeroizes on drop too).
        super::share::wipe(self);
        self.actions.share_password = rune::TextEdit::new("").secure();
    }

    /// Create (DW-0417): make the folder, then show it (DW-1106), or go back to the Move dialog
    /// with it chosen. A name that cannot be given keeps the dialog open and says why.
    pub fn create_folder(&mut self, tx: &mut Tx) {
        let Some(Dialog::NewFolder(new)) = self.actions.dialog.clone() else {
            return;
        };
        if self.refused_in_a_dialog() {
            return;
        }
        let typed = self.actions.name_edit.text.clone();
        // The rows of the folder shown are here; another folder (asked from Move) is read. A name neither knows of is
        // refused by the source.
        let read = (self.listing.folder.id != new.parent).then(|| self.source.list(new.parent.as_deref()).ok());
        let there = match &read {
            None => &self.listing.items[..],
            Some(there) => there.as_ref().map_or(&[][..], |there| &there.items[..]),
        };
        let others = there.iter().map(|i| (i.name.as_str(), i.is_folder));
        let name = match names::check_on(self.actions.host, &typed, others) {
            Ok(name) => name,
            Err(why) => {
                self.actions.name_error = Some((typed, why));
                return;
            }
        };
        match self.actions.source.new_folder(new.parent.as_deref(), &name) {
            Ok(()) => {}
            Err(ActionError::NameTaken) => {
                let taken = NameError::Taken {
                    name: name.clone(),
                    folder: true,
                };
                self.actions.name_error = Some((typed, taken));
                return;
            }
            Err(why) => {
                self.actions.dialog = None;
                self.failed(Action::NewFolder, why, tx);
                return;
            }
        }
        self.actions.dialog = None;
        self.actions.name_error = None;
        self.forget_undo();
        let (_, failures) = self.take_changes();
        let made = self.actions.made.pop();
        self.actions.made.clear();
        if let Some(&(action, why)) = failures.last() {
            self.failed(action, why, tx);
        }
        match (new.back_to, made) {
            (Some(mut back), made) => {
                let read = self.move_choices(back.here().id.as_deref(), &back.items);
                back.set_choices(read, None);
                // The folder just made is chosen, by its name where the source does not hand it over; no other folder
                // is chosen in its place.
                back.picked = back
                    .choices
                    .iter()
                    .position(|c| made.as_ref().map_or(c.name == name, |made| c.id == made.id));
                back.error = None;
                self.actions.dialog = Some(Dialog::Move(*back));
            }
            (None, Some(made)) => {
                self.open_folder(Some(made.id));
                self.focus_list(tx);
            }
            (None, None) => {
                // Its row shows now, not at the engine's next word (as for a new file, `create_file.rs`).
                self.shell.reread_files();
                self.focus_list(tx);
            }
        }
    }

    /// The keys of an open dialog: Esc closes it; in Move to, with focus on the list, the arrows
    /// choose, Right goes in, Left and Backspace go up, Enter moves. Any other key is left to the
    /// focused control (Tab, a button's Space and Enter, the field's typing); none reaches the
    /// list under the dialog (`keys::on_key` asks nobody else while a dialog is open).
    pub fn dialog_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        use rune::Key;
        if ev.key == Key::Escape {
            self.close_dialog(tx);
            return true;
        }
        let Some(Dialog::Move(m)) = &self.actions.dialog else {
            return false;
        };
        let (picked, depth, empty) = (m.picked, m.path.len(), m.choices.is_empty());
        if empty {
            // A folder without folders has no list to hold the keyboard (it is on the path or a
            // button): Left and Backspace still go back up, or the arrows would be a dead end.
            return match ev.key {
                Key::Left | Key::Backspace if depth > 1 => {
                    self.move_up_to(depth - 2);
                    self.focus_move_list(tx);
                    true
                }
                _ => false,
            };
        }
        if tx.focused() != Some(MOVE_LIST) {
            return false;
        }
        match ev.key {
            Key::Down => self.move_step(1),
            Key::Up => self.move_step(-1),
            Key::Home => self.move_pick(0),
            Key::End => {
                let last = m.choices.len().saturating_sub(1);
                self.move_pick(last);
            }
            Key::Right => {
                if let Some(i) = picked {
                    self.move_into(i);
                }
            }
            Key::Left | Key::Backspace if depth > 1 => self.move_up_to(depth - 2),
            Key::Enter => self.commit_move(tx),
            _ => return false,
        }
        true
    }

    /// The list of folders takes the keyboard when the folder shown has one: after a way up was
    /// pressed (the link may be gone from the path) and after Left out of a folder without folders.
    pub fn focus_move_list(&mut self, tx: &mut Tx) {
        if let Some(Dialog::Move(m)) = &self.actions.dialog
            && !m.choices.is_empty()
        {
            tx.focus(MOVE_LIST, false);
        }
    }
}

/// The key of the Move dialog's list of folders: its one Tab stop.
pub const MOVE_LIST: &str = "list-0-body";

/// `.kit-item-title`: 13px/500, tracked -0.005em.
const ITEM_TITLE: TextStyle = TextStyle::new(13.0, 500.0).lh(17.0).tracking(-0.065);
/// The path line of the Move dialog (`.t-sub`, the folder shown in ink at 500).
const PATH_HERE: TextStyle = crate::theme::scale::text::SUB_STRONG;

/// A dialog on the Files window's scrim. `foot`: the buttons, the amber one first; `stack`:
/// one under the other, each as wide as the dialog (`.wn-dlg-foot.is-stack`).
/// Keys: `scrim`, `dlg`, `dlg-title`, `dlg-sub`, `dlg-body`, `dlg-foot`.
pub(super) fn shell(name: &str, width: f32, title: &str, sub: Option<&str>, body: Vec<El>, foot: El, t: &Theme) -> El {
    // The card is `ui::dialog`'s, the one `settings_dialog::dialog` draws; a file's name under
    // the title stays on one line. Under the caption: the window can still be moved and closed
    // (`.mk-scrim`).
    let card = dialog::card(name, width, title, sub.map(dialog::Sub::Truncate), body, foot, t);
    layered(name, dialog::scrim(32.0, card, t))
}

/// [`shell`] for a body that may be taller than the window: the body scrolls, the head and the foot stay, and the card
/// keeps 24 pt clear of the scrim's top and bottom.
pub(super) fn shell_scrolling(name: &str, width: f32, title: &str, sub: Option<&str>, body: Vec<El>, foot: El, t: &Theme) -> El {
    if skin::current() == skin::Skin::Mac {
        return sheet_scrolling(name, width, title, sub, body, foot, t);
    }
    let card = dialog::dialog(
        dialog::Dialog {
            scroll: true,
            head: dialog::Head::Title {
                title,
                sub: sub.map(dialog::Sub::Truncate),
            },
            body,
            foot: dialog::Foot::Custom(foot),
            ..dialog::Dialog::new("dlg", name, width)
        },
        t,
    );
    layered(name, dialog::scrim(32.0, card, t).py(scale::space::S24))
}

/// [`shell_scrolling`] on a Mac: the board's `.mk-sheet` (DM-0413), hanging from the title bar.
fn sheet_scrolling(name: &str, width: f32, title: &str, sub: Option<&str>, body: Vec<El>, foot: El, t: &Theme) -> El {
    let mut head = col().key("dlg-head").gap(scale::space::S2).pt(scale::space::S16).px(scale::space::S20).pb(scale::space::S6).child(
        kit::label("dlg-title", title, settings_dialog::DIALOG_TITLE, t.text)
            .role("heading")
            .level(2)
            .w_full(),
    );
    if let Some(sub) = sub {
        head = head.child(kit::label("dlg-sub", sub, dialog::ATTACHED_SUB, t.text_secondary).truncate());
    }
    let mut inner = col().w_full().pt(scale::space::S8).px(scale::space::S20).pb(scale::space::S14).gap(scale::space::S12);
    for child in body {
        inner = inner.child(child);
    }
    let foot = foot
        .py(scale::space::S12)
        .px(scale::space::S20)
        .border_sides([kit::HAIR, 0.0, 0.0, 0.0], t.separator)
        .border_layout();
    let card = dialog::dialog(
        dialog::Dialog {
            surface: dialog::Surface::Sheet,
            scroll: true,
            head: dialog::Head::Raw(head),
            body: vec![inner],
            foot: dialog::Foot::Custom(foot),
            ..dialog::Dialog::new("dlg", name, width)
        },
        t,
    );
    let scrim = col()
        .key("scrim")
        .pin(Some(0.0), Some(32.0), Some(0.0), Some(0.0))
        .items_center()
        .pb(scale::space::S24)
        .fill(settings_dialog::scrim_color(t))
        .child(card);
    layered(name, scrim)
}

/// The scrim and its card as the window's modal layer.
pub(super) fn layered(name: &str, scrim: El) -> El {
    // The modal layer has the dialog's own key: one dialog opened from another (New folder from
    // Move to) is a new modal, so the keyboard goes to ITS first field. A modal's keys are heard
    // on the modal itself, not on the window under it.
    el().key(format!("dialog-{}", name.to_lowercase().replace(' ', "-")))
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .child(scrim)
        .on_key(super::keys::on_key)
        .modal_tx(false, |s: &mut State, tx: &mut Tx| s.close_dialog(tx))
}

fn new_folder(s: &State, new: &NewFolder, t: &Theme) -> El {
    let edit = &s.actions.name_edit;
    // The error is of the name as it was when Create was pressed: typing takes it away.
    let error = s
        .actions
        .name_error
        .as_ref()
        .filter(|(typed, _)| typed == &edit.text)
        .map(|(_, why)| why.message());
    let note = format!("Goes into {}. The name is encrypted too.", new.parent_name);
    let body = vec![field::bare_field(
        field::Bare {
            key: "field-0",
            name: "Folder name",
            message: Some(error.as_deref().unwrap_or(&note)),
            error: error.is_some(),
        },
        edit,
        NAME_INPUT,
        |s: &mut State| &mut s.actions.name_edit,
        |input| input.on_submit(|s: &mut State, tx: &mut Tx| s.create_folder(tx)),
        t,
    )];
    let foot = row()
        .center_y()
        .justify_end()
        .child(
            banner::pressable(settings_dialog::button(0, "Create", Weight::Primary, t), State::create_folder)
                .default_button(),
        )
        // Enter on the focused Cancel is Cancel's, never Create's (the Files window has no web focus).
        .child(banner::pressable(
            settings_dialog::button(1, "Cancel", Weight::Quiet, t),
            State::close_dialog,
        ));
    shell("New folder", 380.0, "New folder", None, body, foot, t)
}

/// One folder of the Move dialog (`.kit-item`): its icon, name, how much it holds, and the
/// chevron that says a double-click goes into it.
fn folder_row(index: usize, of: usize, folder: &DriveItem, picked: bool, t: &Theme) -> El {
    let key = format!("item-0-{index}");
    let count = item_count(folder);
    // `.kit-item + .kit-item::before`: a hairline above every row but the first, from 10 pt in.
    let rule = (index > 0).then(|| {
        el().key(format!("{key}-rule"))
            .pin(Some(10.0), Some(0.0), Some(0.0), None)
            .h(kit::HAIR)
            .fill(t.separator)
    });
    let mut r = row()
        .key(key.clone())
        .role("treeitem")
        .level(1)
        .expanded(false)
        .position_in_set(index + 1, of)
        .label(format!("{}, {count}", folder.name))
        .checked(picked)
        .w_full()
        .h(28.0)
        .px(scale::space::S10)
        .gap(scale::space::S8)
        .center_y()
        // `.kit-item.is-selected`: ink at 6 % (9 % in the dark).
        .fill(if picked {
            t.text.alpha(if t.dark { 0.09 } else { 0.06 })
        } else {
            Color::TRANSPARENT
        })
        .hover(t.hover)
        .press(t.press)
        .on_press_tx(move |s: &mut State, tx: &mut Tx| {
            tx.focus(MOVE_LIST, false);
            s.move_pick(index);
        })
        .on_double_press(move |s: &mut State| s.move_into(index));
    if let Some(rule) = rule {
        r = r.child(rule);
    }
    r.child(el().key(format!("{key}-icon-box")).w(30.0).center().child(kit::glyph(
        format!("{key}-icon"),
        &icons_settings::FOLDER,
        17.0,
        t.text_secondary,
    )))
    .child(
        el().key(format!("{key}-text")).grow(1.0).min_w(0.0).child(
            kit::label(format!("{key}-title"), folder.name.clone(), ITEM_TITLE, t.text)
                .truncate()
                .w_full(),
        ),
    )
    .child(kit::label(
        format!("{key}-value"),
        count,
        VALUE_MONO,
        if picked { t.text_secondary } else { t.text_tertiary },
    ))
    .child(kit::glyph(
        format!("{key}-chev"),
        &icons_settings::CHEV_RIGHT,
        13.0,
        t.text_quaternary,
    ))
}

fn move_to(m: &MoveTo, t: &Theme) -> El {
    // The path: a folder mark, every folder above as a way up, the folder shown in ink.
    let mut path = row()
        .key("dlg-path")
        .role("navigation")
        .label("Folder")
        .center_y()
        .gap(scale::space::S4)
        .child(kit::glyph(
            "dlg-path-icon",
            &icons_settings::FOLDER,
            14.0,
            t.text_tertiary,
        ));
    let last = m.path.len() - 1;
    for (i, crumb) in m.path.iter().enumerate() {
        if i < last {
            path = path
                .child(banner::pressable(
                    kit::label(format!("dlg-path-{i}"), crumb.name.clone(), SUB, t.text_tertiary)
                        .role("link")
                        .focusable(true),
                    move |s: &mut State, tx: &mut Tx| {
                        s.move_up_to(i);
                        s.focus_move_list(tx);
                    },
                ))
                .child(kit::glyph(
                    format!("dlg-path-sep-{i}"),
                    &icons::CHEVRON_RIGHT,
                    12.0,
                    t.text_tertiary,
                ));
        } else {
            path = path.child(kit::label(
                format!("dlg-path-{i}"),
                crumb.name.clone(),
                PATH_HERE,
                t.text,
            ));
        }
    }
    let mut body = vec![path];
    if let Some(why) = m.failed {
        let retry = banner::pressable(view_state::try_again("move-failed", t), |s: &mut State, _: &mut Tx| s.move_retry());
        body.push(view_state::view_state(
            ViewState::Failed {
                key: "move-failed",
                title: "Couldn\u{2019}t read this folder",
                why: why.message(),
                retry: Some(retry),
            },
            t,
        ));
    } else if m.choices.is_empty() {
        body.push(view_state::view_state(
            ViewState::Empty {
                key: "move-empty",
                icon: &icons_settings::FOLDER,
                title: "No folders in here",
                body: "Move into this folder, or make a new one with New folder.",
                action: None,
            },
            t,
        ));
    } else {
        let mut rows = col().key("list-0-rows").w_full().clip_rounded(radius::LG);
        for (i, folder) in m.choices.iter().enumerate() {
            rows = rows.child(folder_row(i, m.choices.len(), folder, m.picked == Some(i), t));
        }
        let mut list = col()
            .key(MOVE_LIST)
            .role("tree")
            .label("Folders")
            .focusable(true)
            // The keyboard arrives here, not on the path's links: Enter is Move.
            .autofocus()
            // Its keys are the dialog's (`dialog_key`). On a Mac, Tab stops only at what has a key handler of its own.
            .on_key(|_: &mut State, _: &KeyEvent, _: &mut Tx| false)
            .no_focus_ring()
            .w_full()
            .radius(radius::LG)
            .fill(t.card)
            .box_shadow(kit::ring(kit::HAIR, t.separator));
        if let Some(i) = m.picked {
            list = list.active_descendant(format!("item-0-{i}"));
        }
        // More folders than fit: the list scrolls inside the dialog.
        body.push(el().key("list-0").w_full().max_h(280.0).child(list.child(rows)));
    }
    if let Some(error) = &m.error {
        body.push(
            kit::label("dlg-error", error.clone(), field::MSG, crate::ui::au::red_text(t))
                .role("alert")
                .wrap(),
        );
    }

    let target = m.target();
    let stay = m.is_where_they_are();
    let adding = m.purpose == Purpose::PhotosFolder;
    let label = if adding {
        format!("Add {}", target.name)
    } else {
        format!("Move to {}", target.name)
    };
    let mut primary = settings_dialog::button(0, &label, Weight::Primary, t).w_full();
    primary = if stay {
        // The items are in that folder already.
        primary.opacity(0.4).disabled(true)
    } else {
        let primary = banner::pressable(primary, State::commit_move).default_button();
        // A folder without folders has no list to arrive on.
        if m.choices.is_empty() { primary.autofocus() } else { primary }
    };
    let foot = col()
        .child(primary)
        .child(banner::pressable(
            button::outline_button("btn-1", "New folder", Some(&icons::PLUS), t).w_full(),
            State::begin_new_folder_in_move,
        ))
        // `.flex-1` between the actions and the way out: one more gap.
        .child(el().key("dlg-foot-gap").h(0.0))
        .child(banner::pressable(
            settings_dialog::button(2, "Cancel", Weight::Quiet, t).w_full(),
            State::close_dialog,
        ));
    let title = if adding { "Add a folder" } else { "Move to" };
    shell(title, 460.0, title, Some(&m.subject()), body, foot, t)
}

/// The open dialog, as the window's top layer.
pub fn layer(s: &State, t: &Theme) -> Option<El> {
    Some(match s.actions.dialog.as_ref()? {
        Dialog::NewFolder(new) => new_folder(s, new, t),
        Dialog::Move(m) => move_to(m, t),
        Dialog::Share(share) => super::share::view(s, share, t),
        Dialog::Details(item) => super::facts::details(s, item, t),
        Dialog::Versions(item) => super::facts::versions(s, item, t),
        Dialog::Preview(panel) => super::preview::view(s, panel, t),
        Dialog::SharedDelete(asked) => super::shared_delete::view(asked, t),
    })
}
