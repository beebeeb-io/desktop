//! Photos (the board's group "Photos", DW-0601 to DW-0611 and DW-0116): the timeline by date,
//! selecting, one photo open, and the menus and dialogs over them. `FRAMES.md` is the checklist.
//!
//! [`Ui`] is everything the group keeps; every press and key goes through one of its methods,
//! and a scene (`scene`) reaches a board frame through those same methods. What the group
//! cannot do itself (another lane's dialog, an engine call that is not wired yet) it records as
//! an [`Intent`]: the shell and the engine lane take them from [`Ui::take_intents`].

mod chrome;
mod grid;
mod icons;
mod overlay;
mod route;
mod route_chrome;
#[cfg(test)]
mod route_chrome_tests;
mod route_items;
mod route_original;
mod route_save_send;
mod route_share;
#[cfg(test)]
#[path = "route_share_tests.rs"]
mod route_share_tests;
mod session;
pub mod source;
#[cfg(test)]
mod original_tests;
#[cfg(test)]
mod tests;
mod viewer;

use std::collections::BTreeMap;

use rune::{Cx, El, Key, KeyEvent, Tx};

use crate::State;
use crate::frames::files::actions_data::LinkExpiry;
use crate::shell::app::{Event, Route, Section};
use crate::theme::tokens;
use source::{FixturePhotos, Kind, Photo, PhotoId, PhotosSource, SourceRef, Viewing};

/// The choices of "Photos across", largest tiles first.
pub const ACROSS: [usize; 4] = [3, 4, 5, 7];

/// Something this group asks of the shell or the engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    /// New: "adds to Files" (DW-0601), the Files lane's New menu.
    NewInFiles,
    /// Search names, submitted: the Search frames (DW-0801).
    Search(String),
    /// Add a folder… in Photo sources: the folder picker of Files.
    AddFolder,
    /// Share… on a selection: the share dialog of Files, for several items.
    ShareSeveral(Vec<PhotoId>),
    /// Make available offline, on a selection.
    KeepSeveral(Vec<PhotoId>),
    /// Move… (DW-0409).
    Move(Vec<PhotoId>),
    /// Save to PC…: a save panel, then a normal decrypted copy.
    SaveToPc(PhotoId),
    Rename(PhotoId),
    Duplicate(PhotoId),
    /// Copy link in Share (DW-0107 says so afterwards).
    /// The password, when `password`, is in `Ui::share_password`: an intent never carries a secret.
    CopyLink {
        id: PhotoId,
        expires: LinkExpiry,
        password: bool,
    },
    /// Link expires, pressed: the choices are the Files share dialog's.
    ChooseExpiry(PhotoId),
    /// Send a copy…: decrypts, then the Windows Share menu.
    SendCopy(PhotoId),
    /// Original asked for: download the full file. `StopOriginal` when Preview is chosen meanwhile.
    DownloadOriginal(PhotoId),
    StopOriginal(PhotoId),
    /// "On this PC", pressed: offer Remove from this PC (DW-0608).
    OfferRemoveFromPc(PhotoId),
    /// Version history, in Details.
    VersionHistory(PhotoId),
    /// The choice of photos across changed: "remembered on this PC" (DW-0603).
    RememberAcross(usize),
    /// Play or pause the video (DW-0611).
    PlayPause(PhotoId),
    /// The open photo, shown in its folder on this PC with it selected (`frames::show_in_folder`).
    ShowInFolder(PhotoId),
    /// w31: a photo this PC cannot show (HEIC, RAW), opened in the app the system has for it
    /// (`frames::open_file::open_outside_app`).
    OpenInOsApp(PhotoId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Menu {
    /// Photos across (DW-0603).
    Across,
    /// The ⋯ menu of an open photo (DW-0606).
    More,
}

/// An open menu and the row under the pointer or the arrow keys (rows count the heading).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenMenu {
    pub which: Menu,
    pub hot: Option<usize>,
}

/// What Photo sources will apply on Done.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcesDraft {
    pub devices: Vec<bool>,
    pub folders: Vec<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareDraft {
    pub expires: LinkExpiry,
    /// The expiry choices are open.
    pub menu: bool,
    pub password: bool,
    /// Copy link was pressed with Password on and nothing typed.
    pub password_missing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    Sources(SourcesDraft),
    Share(ShareDraft),
    Details,
    /// Rename: the name dialog of an open photo's menu (`route_items::rename`).
    Rename(Box<route_items::rename::Draft>),
}

/// Which rendition of an open photo shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Original {
    /// The stored preview.
    Preview,
    /// The original is downloading; the preview stays on screen (DW-0605b).
    Downloading {
        done: u64,
    },
    Whole,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Viewer {
    pub id: PhotoId,
    pub original: Original,
    pub playing: bool,
    /// The photo just moved to Trash, as it was: while Undo is offered the top bar and the
    /// strip still show it and the next photo is already on the stage (DW-0610).
    pub gone: Option<Viewing>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toast {
    /// "Keeping the original on this PC" (DW-0608).
    Kept,
    /// "Moved to Trash", with Undo (DW-0610).
    Trashed(Vec<PhotoId>),
    /// Something asked for was not done, and why, for `count` items; Try again is for `again` alone.
    Left {
        what: session::What,
        why: source::Left,
        count: usize,
        again: Vec<PhotoId>,
    },
    /// A control whose work is not connected in this build yet was pressed: it says so, and nothing else happens.
    NotYet,
    /// Something asked for could not be done, in these words (Add a folder…, Move…).
    Words(&'static str),
    /// The end of a copy saved from Photos, in the words the save gave (they name no file).
    Said(String),
}

/// One row of the grid: a day's heading, if this is its first row, and up to `across` tiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    pub day: usize,
    pub start: usize,
    pub len: usize,
    pub head: bool,
}

pub struct Ui {
    pub(crate) source: Box<dyn PhotosSource>,
    pub across: usize,
    /// The device whose photos show (`devices()` index); `None`: All.
    pub filter: Option<usize>,
    pub selecting: bool,
    /// The checked photos and their sizes.
    pub selected: BTreeMap<PhotoId, u64>,
    /// The tile the arrow keys are on: (day, index).
    pub cursor: Option<(usize, usize)>,
    pub menu: Option<OpenMenu>,
    pub dialog: Option<Dialog>,
    /// The password of the Share dialog's link: a secure field, wiped when the dialog closes and once Copy link used it.
    pub share_password: rune::TextEdit,
    pub viewer: Option<Viewer>,
    /// The video this window started in the shell's player, and its handle (`PhotosSource::play_video`). The stage
    /// is live only for this item (`viewer::live_for`); it is stopped when the item is left.
    pub(crate) playing: Option<(PhotoId, crate::media::player::PlayerHandle)>,
    /// The file the player was opened on when this window started that video: the stage draws the player's state only
    /// while the player's item is this file (a song started from Files later is another file's state).
    pub(crate) playing_file: Option<String>,
    pub toast: Option<Toast>,
    intents: Vec<Intent>,
    /// What is kept for a source that answers later (`session.rs`).
    later: session::Later,
    pub(crate) days: Vec<source::Day>,
    pub(crate) lines: Vec<Line>,
    /// Every photo of the timeline with its size, day after day, and where each day begins in it.
    order: Vec<(PhotoId, u64)>,
    starts: Vec<usize>,
    /// The first photo of each row: what the row is known by, so it stays the same row when photos come in before it.
    firsts: Vec<Option<PhotoId>>,
    /// Goes up when the rows are cut again: the grid asks for their keys only then.
    pub(crate) cut: u64,
    /// The rows that show, as the grid last said.
    seen: std::ops::Range<usize>,
    /// The photo whose row the grid comes back to, and whether it goes to the middle (`come_back`).
    back_to: Option<(PhotoId, bool)>,
    /// The grid's width in points, as last laid out.
    width: f32,
}

impl Ui {
    pub fn new(source: Box<dyn PhotosSource>) -> Ui {
        let mut ui = Ui {
            source,
            across: 7,
            filter: None,
            selecting: false,
            selected: BTreeMap::new(),
            cursor: None,
            menu: None,
            dialog: None,
            share_password: rune::TextEdit::new("").secure(),
            viewer: None,
            playing: None,
            playing_file: None,
            toast: None,
            intents: Vec::new(),
            later: session::Later::default(),
            days: Vec::new(),
            lines: Vec::new(),
            order: Vec::new(),
            starts: Vec::new(),
            firsts: Vec::new(),
            cut: 0,
            seen: 0..0,
            back_to: None,
            // The content area of the 1280 x 800 window; the first layout corrects it.
            width: 1058.0,
        };
        ui.relayout();
        ui
    }

    /// Reads the days again and cuts them into rows. After anything that changes what shows.
    pub fn relayout(&mut self) {
        self.days = self.source.days(self.filter);
        self.order = self.source.every(self.filter);
        self.lines.clear();
        self.starts.clear();
        self.cut += 1;
        let mut before = 0;
        for (day, d) in self.days.iter().enumerate() {
            self.starts.push(before);
            before += d.len;
            let mut start = 0;
            while start < d.len {
                let len = (d.len - start).min(self.across);
                self.lines.push(Line {
                    day,
                    start,
                    len,
                    head: start == 0,
                });
                start += len;
            }
        }
        // A photo names one row at most: two rows with one key would not be drawn.
        let mut named = std::collections::HashSet::new();
        self.firsts = self
            .lines
            .iter()
            .map(|l| self.order.get(self.starts[l.day] + l.start).map(|(id, _)| *id).filter(|id| named.insert(*id)))
            .collect();
        if let Some((day, index)) = self.cursor
            && self.days.get(day).is_none_or(|d| index >= d.len)
        {
            self.cursor = None;
        }
    }

    /// Where a photo is in the timeline as it shows now: (day, index). `None`: not in it.
    fn place_of(&self, id: PhotoId) -> Option<(usize, usize)> {
        let at = self.order.iter().position(|(photo, _)| *photo == id)?;
        let day = self.starts.partition_point(|start| *start <= at).checked_sub(1)?;
        Some((day, at - self.starts[day]))
    }

    /// The row a tile is in.
    fn row_of(&self, (day, index): (usize, usize)) -> Option<usize> {
        self.lines.iter().position(|l| l.day == day && l.start <= index && index < l.start + l.len)
    }

    /// The key of a row of the grid.
    pub(crate) fn row_key(&self, row: usize) -> String {
        match self.firsts.get(row) {
            Some(Some(PhotoId(id))) => format!("ph-line-{id}"),
            _ => format!("ph-line-at-{row}"),
        }
    }

    /// The grid says which rows show, as it scrolls. Nothing is drawn for it.
    pub(crate) fn set_seen(&mut self, rows: std::ops::Range<usize>) {
        self.seen = rows;
    }

    /// The grid leaves the screen for an open photo: it comes back to the rows that showed, or to the photo that was
    /// open last when that one is not among them.
    fn hold_place(&mut self, open: PhotoId) {
        let row = self.place_of(open).and_then(|at| self.row_of(at));
        self.back_to = match row {
            Some(row) if !self.seen.contains(&row) => Some((open, true)),
            // At the top already: where a grid that comes on screen begins.
            _ if self.seen.start == 0 => None,
            _ => {
                let last = self.seen.end.checked_sub(1).and_then(|row| self.firsts.get(row).copied().flatten());
                last.map(|id| (id, false))
            }
        };
    }

    /// The open photo leaves, and nothing comes in after it: the grid is next, at the place it had.
    fn leave_the_stage(&mut self) -> Option<Viewer> {
        let viewer = self.viewer.take()?;
        self.hold_place(viewer.id);
        Some(viewer)
    }

    /// Photos leaves the screen for another section: it comes back to the rows that showed. With a photo open the place
    /// is held when that one closes; at the top already, a grid that comes on screen begins there.
    pub(super) fn leave_the_section(&mut self) {
        if self.viewer.is_some() || self.back_to.is_some() || self.seen.start == 0 {
            return;
        }
        let last = self.seen.end.checked_sub(1).and_then(|row| self.firsts.get(row).copied().flatten());
        self.back_to = last.map(|id| (id, false));
    }

    /// The grid is on screen again, or was cut anew: back to the photos it showed.
    pub(crate) fn come_back(&mut self, tx: &mut Tx) {
        if self.viewer.is_some() {
            return;
        }
        let Some((id, middle)) = self.back_to.take() else { return };
        let Some(row) = self.place_of(id).and_then(|at| self.row_of(at)) else { return };
        if middle {
            tx.scroll_center_in_instant(grid::SCROLL, self.row_key(row));
        } else {
            tx.scroll_into_view_in(grid::SCROLL, self.row_key(row));
        }
    }

    /// The tile the keys moved to is brought into view.
    fn reveal_cursor(&self, tx: &mut Tx) {
        if let Some(row) = self.cursor.and_then(|at| self.row_of(at)) {
            tx.scroll_into_view_in(grid::SCROLL, self.row_key(row));
        }
    }

    pub fn set_width(&mut self, width: f32) {
        if (width - self.width).abs() > 0.25 && width > 0.0 {
            self.width = width;
        }
    }

    /// A tile's side: the grid's width less its 16 pt margins and the 3 pt gaps, by the number across.
    pub fn tile_side(&self) -> f32 {
        let n = self.across as f32;
        ((self.width - 32.0 - (n - 1.0) * 3.0) / n).max(8.0)
    }

    /// The shape a tile asks its picture in, on a screen of `scale` pixels per point: a tile of more pixels than the small
    /// square holds takes the large one.
    pub(crate) fn tile_shape(&self, scale: f32) -> source::Shape {
        if self.tile_side() * scale > beebeeb_engine::app::photos_api::MAX_SQUARE as f32 {
            source::Shape::SquareLarge
        } else {
            source::Shape::Square
        }
    }

    /// A photo's place (1-based) among every photo of the timeline, not only the lines in view.
    pub fn position_of(&self, day: usize, index: usize) -> usize {
        self.starts.get(day).copied().unwrap_or(0) + index + 1
    }

    /// How many photos the timeline holds.
    pub fn total(&self) -> usize {
        self.order.len()
    }

    /// Home, End, PageUp and PageDown: the first or last tile, or a screen of lines up or down.
    fn jump_cursor(&mut self, key: &Key) {
        if self.lines.is_empty() {
            return;
        }
        let at = self.cursor.and_then(|(day, index)| {
            self.lines.iter().position(|l| l.day == day && l.start <= index && index < l.start + l.len)
        });
        let page = 5isize;
        let line = match key {
            Key::Home => 0,
            Key::End => self.lines.len() - 1,
            Key::PageUp => (at.unwrap_or(0) as isize - page).max(0) as usize,
            _ => (at.unwrap_or(0) as isize + page).min(self.lines.len() as isize - 1) as usize,
        };
        let l = self.lines[line];
        let column = match (key, self.cursor, at) {
            (Key::Home, ..) => 0,
            (Key::End, ..) => l.len - 1,
            (_, Some((_, index)), Some(from)) => (index - self.lines[from].start).min(l.len - 1),
            _ => 0,
        };
        self.cursor = Some((l.day, l.start + column));
    }

    pub fn photo_at(&self, day: usize, index: usize) -> Option<Photo> {
        self.source.photo(self.filter, day, index)
    }

    pub fn ask(&mut self, intent: Intent) {
        self.intents.push(intent);
    }

    /// What the group asked for since the last call, in order.
    pub fn take_intents(&mut self) -> Vec<Intent> {
        std::mem::take(&mut self.intents)
    }

    // ---- the grid ----

    pub fn set_filter(&mut self, device: Option<usize>) {
        self.filter = device;
        self.selected.clear();
        self.relayout();
    }

    pub fn set_across(&mut self, across: usize) {
        if ACROSS.contains(&across) && across != self.across {
            // The photos in the middle of what shows stay there; at the top the grid stays at the top.
            let middle = self.seen.start + self.seen.len() / 2;
            let held = self.firsts.get(middle).copied().flatten().filter(|_| self.seen.start > 0);
            self.across = across;
            self.ask(Intent::RememberAcross(across));
            self.relayout();
            self.back_to = held.map(|id| (id, true));
        }
        self.menu = None;
    }

    /// Ctrl+Plus (`larger`) and Ctrl+−: the next choice of photos across, or the same at an end.
    pub fn across_after(&self, larger: bool) -> usize {
        let at = ACROSS
            .iter()
            .position(|&n| n == self.across)
            .unwrap_or(ACROSS.len() - 1);
        ACROSS[if larger {
            at.saturating_sub(1)
        } else {
            (at + 1).min(ACROSS.len() - 1)
        }]
    }

    pub fn start_selecting(&mut self) {
        self.selecting = true;
        self.menu = None;
    }

    pub fn end_selecting(&mut self) {
        self.selecting = false;
        self.selected.clear();
    }

    pub fn toggle(&mut self, photo: Photo) {
        self.selecting = true;
        if self.selected.remove(&photo.id).is_none() {
            self.selected.insert(photo.id, photo.bytes);
        }
    }

    pub fn select_all(&mut self) {
        self.selecting = true;
        self.selected.extend(self.order.iter().copied());
    }

    fn selected_ids(&self) -> Vec<PhotoId> {
        self.selected.keys().copied().collect()
    }

    /// A press on a tile: checks it while selecting, otherwise puts the keyboard there.
    pub fn press_tile(&mut self, day: usize, index: usize) {
        self.cursor = Some((day, index));
        if self.selecting
            && let Some(photo) = self.photo_at(day, index)
        {
            self.toggle(photo);
        }
    }

    /// Ctrl+click on a tile: checks or unchecks it; the first one starts selecting.
    pub fn check_tile(&mut self, day: usize, index: usize) {
        self.cursor = Some((day, index));
        if let Some(photo) = self.photo_at(day, index) {
            self.toggle(photo);
        }
    }

    /// A double press, Enter or Space on a tile: opens it. Not while selecting: there a press
    /// checks, and the second press of a double press has already unchecked.
    pub fn open_tile(&mut self, day: usize, index: usize) {
        if self.selecting {
            return;
        }
        if let Some(photo) = self.photo_at(day, index) {
            self.cursor = Some((day, index));
            self.open(photo.id);
        }
    }

    fn move_cursor(&mut self, dx: isize, dy: isize) {
        let Some((day, index)) = self.cursor else {
            if !self.days.is_empty() {
                self.cursor = Some((0, 0));
            }
            return;
        };
        // The cursor's row among the lines, and its column.
        let Some(mut line) = self
            .lines
            .iter()
            .position(|l| l.day == day && l.start <= index && index < l.start + l.len)
        else {
            return;
        };
        let mut column = index - self.lines[line].start;
        if dy != 0 {
            let next = line as isize + dy;
            if next < 0 || next as usize >= self.lines.len() {
                return;
            }
            line = next as usize;
            column = column.min(self.lines[line].len - 1);
        } else if dx < 0 {
            if column > 0 {
                column -= 1;
            } else if line > 0 {
                line -= 1;
                column = self.lines[line].len - 1;
            }
        } else if column + 1 < self.lines[line].len {
            column += 1;
        } else if line + 1 < self.lines.len() {
            line += 1;
            column = 0;
        }
        self.cursor = Some((self.lines[line].day, self.lines[line].start + column));
    }

    // ---- menus ----

    pub fn toggle_menu(&mut self, which: Menu) {
        self.menu = match self.menu {
            Some(open) if open.which == which => None,
            _ => Some(OpenMenu { which, hot: None }),
        };
    }

    /// The rows of a menu that can be chosen (the heading of Photos across cannot).
    fn menu_rows(which: Menu) -> std::ops::Range<usize> {
        match which {
            Menu::Across => 1..ACROSS.len() + 1,
            Menu::More => 0..5,
        }
    }

    pub fn pick(&mut self, which: Menu, row: usize) {
        self.menu = None;
        match which {
            Menu::Across => {
                if let Some(&across) = row.checked_sub(1).and_then(|i| ACROSS.get(i)) {
                    self.set_across(across);
                }
            }
            Menu::More => {
                let Some(id) = self.viewer.as_ref().map(|v| v.id) else {
                    return;
                };
                match row {
                    0 => self.ask(Intent::SaveToPc(id)),
                    1 => self.ask(Intent::Move(vec![id])),
                    2 => self.ask(Intent::Rename(id)),
                    3 => self.ask(Intent::Duplicate(id)),
                    4 => self.ask(Intent::ShowInFolder(id)),
                    _ => {}
                }
            }
        }
    }

    // ---- dialogs ----

    pub fn open_sources(&mut self) {
        self.menu = None;
        self.dialog = Some(Dialog::Sources(SourcesDraft {
            devices: self.source.devices().iter().map(|d| d.shown).collect(),
            folders: self.source.folders().iter().map(|f| f.shown).collect(),
        }));
    }

    pub fn toggle_source(&mut self, source: SourceRef) {
        if let Some(Dialog::Sources(draft)) = &mut self.dialog {
            let slot = match source {
                SourceRef::Device(i) => draft.devices.get_mut(i),
                SourceRef::Folder(i) => draft.folders.get_mut(i),
            };
            if let Some(shown) = slot {
                *shown = !*shown;
            }
        }
    }

    pub fn open_share(&mut self) {
        if self.viewer.is_some() {
            self.menu = None;
            self.wipe_share_password();
            self.dialog = Some(Dialog::Share(ShareDraft {
                expires: LinkExpiry::default(),
                menu: false,
                password: false,
                password_missing: false,
            }));
        }
    }

    pub fn open_details(&mut self) {
        if self.viewer.is_some() {
            self.menu = None;
            self.dialog = Some(Dialog::Details);
        }
    }

    /// Cancel, Esc, or Done where Done changes nothing (Details).
    pub fn close_dialog(&mut self) {
        self.dialog = None;
        self.wipe_share_password();
    }

    /// Forget what was typed as a link's password.
    pub fn wipe_share_password(&mut self) {
        self.share_password = rune::TextEdit::new("").secure();
    }

    /// The Password switch: on shows the field; off wipes what was typed.
    pub fn toggle_share_password(&mut self) {
        if let Some(Dialog::Share(draft)) = &mut self.dialog {
            draft.password = !draft.password;
            draft.password_missing = false;
        }
        self.wipe_share_password();
    }

    /// The dialog's first button: Done in Photo sources and Details, Copy link in Share.
    pub fn confirm_dialog(&mut self) {
        match self.dialog.take() {
            Some(Dialog::Sources(draft)) => {
                for (i, shown) in draft.devices.into_iter().enumerate() {
                    self.source.set_shown(SourceRef::Device(i), shown);
                }
                for (i, shown) in draft.folders.into_iter().enumerate() {
                    self.source.set_shown(SourceRef::Folder(i), shown);
                }
                // A pill that went away cannot stay chosen.
                if let Some(device) = self.filter
                    && !self.source.devices().get(device).is_some_and(|d| d.shown)
                {
                    self.filter = None;
                }
                self.relayout();
            }
            Some(Dialog::Share(mut draft)) => {
                // A link that should ask for a password never goes out without one (as in Files).
                if draft.password && self.share_password.text.trim().is_empty() {
                    draft.password_missing = true;
                    self.dialog = Some(Dialog::Share(draft));
                    return;
                }
                if let Some(viewer) = &self.viewer {
                    let id = viewer.id;
                    self.ask(Intent::CopyLink {
                        id,
                        expires: draft.expires,
                        password: draft.password,
                    });
                }
            }
            // Its own button and Enter in its field ask for the rename (`route_items::rename::commit`).
            Some(Dialog::Rename(_)) | Some(Dialog::Details) | None => {}
        }
    }

    // ---- one photo open ----

    pub fn open(&mut self, id: PhotoId) {
        if self.source.viewing(id).is_some() {
            self.viewer = Some(Viewer {
                id,
                original: Original::Preview,
                playing: true,
                gone: None,
            });
            self.menu = None;
            self.toast = None;
        }
    }

    pub fn close_viewer(&mut self) {
        self.stop_playing();
        if let Some(viewer) = self.leave_the_stage()
            && viewer.original != Original::Preview
        {
            self.ask(Intent::StopOriginal(viewer.id));
        }
        self.menu = None;
        self.dialog = None;
        self.toast = None;
        self.relayout();
    }

    /// The message's time is over (`shell::message_clock`): it goes, and with it the bar of the photo just moved to
    /// Trash, which shows only while Undo is offered. Ctrl+Z keeps what it can bring back.
    pub(crate) fn message_over(&mut self) {
        self.toast = None;
        if let Some(viewer) = self.viewer.as_mut() {
            viewer.gone = None;
        }
    }

    /// What the top bar and the strip show: the open photo, or the one just trashed while
    /// Undo is offered.
    pub fn viewing(&self) -> Option<Viewing> {
        let viewer = self.viewer.as_ref()?;
        viewer.gone.clone().or_else(|| self.source.viewing(viewer.id))
    }

    /// ← and →, and a press on a thumbnail of the strip.
    pub fn step(&mut self, by: isize) {
        let Some(viewing) = self.viewer.as_ref().and_then(|v| self.source.viewing(v.id)) else {
            return;
        };
        let Some(at) = viewing.strip.iter().position(|item| item.current) else {
            return;
        };
        let next = at as isize + by;
        if next >= 0
            && let Some(item) = viewing.strip.get(next as usize)
        {
            self.jump(item.id);
        }
    }

    pub fn jump(&mut self, id: PhotoId) {
        let Some(viewer) = &mut self.viewer else { return };
        if viewer.id == id && viewer.gone.is_none() {
            return;
        }
        // The original is memory only and belongs to the open photo: another photo stops and wipes it.
        if viewer.original != Original::Preview {
            self.source.stop_original(viewer.id);
        }
        // A video this window started stops when another item is shown.
        if let Some((_, handle)) = self.playing.take() {
            handle.stop(crate::media::StopReason::Closed);
        }
        self.playing_file = None;
        viewer.id = id;
        viewer.original = Original::Preview;
        viewer.playing = true;
        viewer.gone = None;
        self.toast = None;
        self.menu = None;
    }

    pub fn show_preview(&mut self) {
        let Some(viewer) = &mut self.viewer else { return };
        let was = std::mem::replace(&mut viewer.original, Original::Preview);
        // A whole original already here is wiped when the viewer closes or another photo shows (memory only).
        if matches!(was, Original::Downloading { .. }) {
            let id = viewer.id;
            self.ask(Intent::StopOriginal(id));
        }
    }

    pub fn show_original(&mut self) {
        let Some(viewer) = &mut self.viewer else { return };
        if viewer.original == Original::Preview {
            viewer.original = Original::Downloading { done: 0 };
            let id = viewer.id;
            self.ask(Intent::DownloadOriginal(id));
        }
    }

    /// The engine reports how much of the original has arrived.
    pub fn original_progress(&mut self, id: PhotoId, done: u64, total: u64) {
        if let Some(viewer) = &mut self.viewer
            && viewer.id == id
            && matches!(viewer.original, Original::Downloading { .. })
        {
            viewer.original = if done >= total {
                Original::Whole
            } else {
                Original::Downloading { done }
            };
        }
    }

    /// Stops the video this window started, if one is held (Esc, close, another item).
    pub fn stop_playing(&mut self) {
        self.playing_file = None;
        if let Some((_, handle)) = self.playing.take() {
            handle.stop(crate::media::StopReason::Closed);
        }
    }

    /// The window's poll for the video it started: the player names its file when it has opened it, which can be after
    /// `play_pause` returned. Until then the stage has no file to read the state of and shows its own picture; this
    /// takes the file the moment the player's state names it. `(changed, waiting)`: `waiting` is true only while the
    /// player has said nothing yet, so the poll ends on the player's own state and never runs on after it.
    pub fn settle_playing(&mut self) -> (bool, bool) {
        let Some((_, handle)) = &self.playing else {
            return (false, false);
        };
        if self.playing_file.is_some() {
            return (false, false);
        }
        match handle.state() {
            Some(state) => {
                self.playing_file = Some(state.file_id);
                (true, false)
            }
            None => (false, true),
        }
    }

    /// Space and the bar's button on a video. The held video toggles; a video not yet held is asked of the source
    /// (`play_video`) and held; a source with no player (`None`: the board's fixture, no session, no playback on
    /// this PC) leaves the fixture's own toggle, unchanged.
    pub fn play_pause(&mut self) {
        let Some(id) = self.viewer.as_ref().map(|v| v.id) else {
            return;
        };
        if let Some((held, handle)) = &self.playing
            && *held == id
        {
            crate::frames::viewers::video::toggle(handle);
            return;
        }
        if let Some(handle) = self.source.play_video(id) {
            // The player's state names its file as soon as it is opened.
            self.playing_file = handle.state().map(|state| state.file_id);
            self.playing = Some((id, handle));
            return;
        }
        if let Some(viewer) = &mut self.viewer {
            viewer.playing = !viewer.playing;
            let id = viewer.id;
            self.ask(Intent::PlayPause(id));
        }
    }
}

pub use session::{after_a_check, poll};

/// The group's state in a new window: the board's library until the engine's source is wired.
pub fn start() -> Ui {
    Ui::new(Box::new(FixturePhotos::new()))
}

// ---------------------------------------------------------------------------
// The frame and its keys
// ---------------------------------------------------------------------------

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    // Nothing answers for Photos yet (a build that ships before the engine lane wires it):
    // the shell's "not built yet" frame, never a library of sample photos.
    if !s.photos.source.wired() {
        return crate::shell::placeholder::window(s, cx, crate::shell::registry::group_for(&s.shell.app));
    }
    cx.web_focus();
    let t = tokens::theme(crate::theme::dark(cx));
    let ui = &s.photos;
    let scale = cx.env().scale;
    let mut front = Vec::new();
    if let Some(open) = ui.menu {
        front.push(overlay::menu(ui, open, &t));
    }
    if let Some(dialog) = &ui.dialog {
        front.push(overlay::scrim(&t));
        front.push(overlay::dialog(ui, dialog, scale, &t));
    }
    if let Some(menu) = overlay::expiry_menu(ui, &t) {
        front.push(menu);
    }
    // The folder dialog of Files, opened by Add a folder… / Move…: its own layer, in front of all of it.
    front.extend(crate::frames::files::dialogs::layer(s, &t));
    // "Link copied" from the engine's source is said by Files' poll, in Files' toast: over Photos it is drawn here.
    if let Some(toast) = session::link_toast(s) {
        let viewing = ui.viewing().is_some();
        front.push(overlay::toast_layer(&toast, if viewing { 118.0 } else { 24.0 }, !viewing, &t));
    }
    match ui.viewing() {
        Some(viewing) => chrome::window(
            s,
            cx,
            &t,
            viewer::bar(ui, &viewing, &t),
            None,
            viewer::stage(ui, &viewing, &t),
            &session::status(ui, &viewing),
            front,
        ),
        None => chrome::window(
            s,
            cx,
            &t,
            grid::bar(ui, &t),
            ui.selecting.then(|| grid::bulk(ui, &t)),
            // While there is no library: why, in words; never an empty library that is not one.
            // w31: nor "No photos yet" while the account's file list has not arrived on this PC.
            session::not_here_body(ui, &t).unwrap_or_else(|| grid::body(ui, grid::list_state(s), scale, &t)),
            &ui.source.origin(),
            front,
        ),
    }
}

/// The group's keys. The shell's own shortcuts ran first (`host::on_key`).
pub fn on_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let cursor = s.photos.cursor;
    let taken = take_key(s, ev, tx);
    // The tile the key moved to may be out of view, and a photo it closed gives the grid back.
    if s.photos.cursor != cursor && s.photos.viewer.is_none() {
        s.photos.reveal_cursor(tx);
    }
    s.photos.come_back(tx);
    taken
}

fn take_key(s: &mut State, ev: &KeyEvent, tx: &mut Tx) -> bool {
    // The folder dialog of Files, when Photos opened it, takes every key (it has the same keys as in Files).
    if s.actions.dialog.is_some() {
        return crate::frames::files::keys::on_key(s, ev, tx);
    }
    let ui = &mut s.photos;
    let plain = !ev.mods.cmd && !ev.mods.alt;
    let space = matches!(&ev.key, Key::Text(t) if t == " ");

    if ui.dialog.is_some() {
        return match ev.key {
            Key::Escape => {
                ui.close_dialog();
                true
            }
            // With a modifier Rune hands Enter on even while Cancel has the keyboard: it answers nothing.
            Key::Enter if ev.mods == rune::Mods::default() => {
                ui.confirm_dialog();
                true
            }
            _ => false,
        };
    }
    if let Some(open) = ui.menu {
        let rows = Ui::menu_rows(open.which);
        return match ev.key {
            Key::Escape => {
                ui.menu = None;
                true
            }
            Key::Down | Key::Up => {
                let down = ev.key == Key::Down;
                let hot = match open.hot {
                    None => {
                        if down {
                            rows.start
                        } else {
                            rows.end - 1
                        }
                    }
                    Some(hot) if down => (hot + 1).min(rows.end - 1),
                    Some(hot) => hot.saturating_sub(1).max(rows.start),
                };
                ui.menu = Some(OpenMenu { hot: Some(hot), ..open });
                true
            }
            Key::Enter => {
                match open.hot {
                    Some(hot) => ui.pick(open.which, hot),
                    None => ui.menu = None,
                }
                true
            }
            _ => false,
        };
    }
    if ev.key == Key::Command('z') && ui.undo() {
        return true;
    }
    if ui.viewer.is_some() {
        let video = ui.viewing().is_some_and(|v| matches!(v.kind, Kind::Video(_)));
        return match ev.key {
            Key::Escape => {
                ui.close_viewer();
                true
            }
            Key::Left if plain => {
                ui.step(-1);
                true
            }
            Key::Right if plain => {
                ui.step(1);
                true
            }
            Key::Delete => {
                ui.trash_open();
                true
            }
            Key::Function(2) => {
                if let Some(id) = ui.viewer.as_ref().map(|v| v.id) {
                    ui.ask(Intent::Rename(id));
                }
                true
            }
            // The menu key and Shift+F10 open More, the photo's menu.
            Key::ContextMenu => {
                ui.toggle_menu(Menu::More);
                true
            }
            Key::Function(10) if ev.mods.shift => {
                ui.toggle_menu(Menu::More);
                true
            }
            // Space closes a photo and plays or pauses a video (DW-0605, DW-0611).
            _ if space && video => {
                ui.play_pause();
                true
            }
            _ if space => {
                ui.close_viewer();
                true
            }
            _ => false,
        };
    }
    match ev.key {
        Key::Home | Key::End | Key::PageUp | Key::PageDown if plain => {
            ui.jump_cursor(&ev.key);
            true
        }
        // Shift+arrow extends: the tile moved onto is checked. Ctrl+Space toggles the tile under the cursor.
        Key::Left | Key::Right | Key::Up | Key::Down if ev.mods.shift && !ev.mods.cmd && !ev.mods.alt => {
            let (dx, dy) = match ev.key {
                Key::Left => (-1, 0),
                Key::Right => (1, 0),
                Key::Up => (0, -1),
                _ => (0, 1),
            };
            if ui.cursor.is_none() {
                ui.move_cursor(0, 0);
            }
            if let Some((day, index)) = ui.cursor
                && !ui.selected.contains_key(&ui.photo_at(day, index).map_or(PhotoId(u64::MAX), |p| p.id))
            {
                ui.check_tile(day, index);
            }
            ui.move_cursor(dx, dy);
            if let Some((day, index)) = ui.cursor
                && !ui.selected.contains_key(&ui.photo_at(day, index).map_or(PhotoId(u64::MAX), |p| p.id))
            {
                ui.check_tile(day, index);
            }
            true
        }
        _ if space && ev.mods.ctrl => match ui.cursor {
            Some((day, index)) => {
                ui.check_tile(day, index);
                true
            }
            None => false,
        },
        Key::Escape if ui.selecting => {
            ui.end_selecting();
            true
        }
        Key::Command('+') | Key::Command('=') => {
            ui.set_across(ui.across_after(true));
            true
        }
        Key::Command('-') => {
            ui.set_across(ui.across_after(false));
            true
        }
        Key::Command('a') if ui.selecting => {
            ui.select_all();
            true
        }
        Key::Left if plain => {
            ui.move_cursor(-1, 0);
            true
        }
        Key::Right if plain => {
            ui.move_cursor(1, 0);
            true
        }
        Key::Up if plain => {
            ui.move_cursor(0, -1);
            true
        }
        Key::Down if plain => {
            ui.move_cursor(0, 1);
            true
        }
        Key::Delete if ui.selecting => {
            ui.trash_selected();
            true
        }
        Key::Enter if plain => match ui.cursor {
            Some((day, index)) if ui.selecting => {
                ui.press_tile(day, index);
                true
            }
            Some((day, index)) => {
                ui.open_tile(day, index);
                true
            }
            None => false,
        },
        _ if space => match ui.cursor {
            Some((day, index)) if ui.selecting => {
                ui.press_tile(day, index);
                true
            }
            Some((day, index)) => {
                ui.open_tile(day, index);
                true
            }
            None => false,
        },
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Scenes: each board frame, reached through the same calls a person's presses make
// ---------------------------------------------------------------------------

/// The state of one board frame, by its id. `None`: not a frame of this group (or not built).
pub fn scene(frame: &str) -> Option<Ui> {
    use source::board;
    let id = |(day, index): (usize, usize)| PhotoId((day * 1000 + index) as u64);
    let mut ui = start();
    let open_harbour = |ui: &mut Ui| ui.open_tile(board::HARBOUR.0, board::HARBOUR.1);
    match frame {
        "DW-0601" => {}
        "DW-0116" => ui = Ui::new(Box::new(FixturePhotos::empty())),
        "DW-0602" => {
            ui.start_selecting();
            for (day, index) in board::CHECKED {
                ui.press_tile(day, index);
            }
            ui.cursor = None;
        }
        "DW-0603" => {
            ui.toggle_menu(Menu::Across);
            // The board draws the pointer on "5".
            ui.menu = Some(OpenMenu {
                which: Menu::Across,
                hot: Some(3),
            });
        }
        "DW-0604" => ui.open_sources(),
        "DW-0605" => open_harbour(&mut ui),
        "DW-0605b" => {
            open_harbour(&mut ui);
            ui.show_original();
            // 40 % of 30.9 MB, as the board's bar is; it reads "12.4 of 30.9 MB".
            ui.original_progress(id(board::HARBOUR), 12_360_000, 30_900_000);
        }
        // dm-159, undrawn: the stored preview is 2K JPEG under a 4K setting, the original online only: the notice and
        // its Make button, the chip saying the stored size.
        "DW-0605c" => {
            ui = Ui::new(Box::new(FixturePhotos::new().with_older("2K JPEG", source::OlderPreview::Make { size: "4K" })));
            open_harbour(&mut ui);
        }
        "DW-0606" => {
            open_harbour(&mut ui);
            ui.toggle_menu(Menu::More);
            ui.menu = Some(OpenMenu {
                which: Menu::More,
                hot: Some(0),
            });
        }
        "DW-0607" => {
            open_harbour(&mut ui);
            ui.open_share();
        }
        "DW-0608" => {
            open_harbour(&mut ui);
            ui.press_offline();
        }
        "DW-0609" => {
            open_harbour(&mut ui);
            ui.open_details();
        }
        "DW-0610" => {
            open_harbour(&mut ui);
            ui.trash_open();
        }
        "DW-0611" => ui.open_tile(board::VIDEO.0, board::VIDEO.1),
        _ => return None,
    }
    ui.take_intents();
    Some(ui)
}

/// Put the window in a board frame's state (`shell/mod.rs` `SCENES`).
pub fn set_scene(s: &mut State, frame: &str) {
    crate::shell::host::dispatch(s, Event::Navigate(Route::section(Section::Photos)));
    if let Some(ui) = scene(frame) {
        s.photos = ui;
    }
}
