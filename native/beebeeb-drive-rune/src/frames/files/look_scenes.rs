//! dm-193: snap scenes for the RC32 states the look review could not render. Fixture data only: each scene builds a
//! state the product already has (a Backups folder whose places have not arrived, a photo with no stored preview, a
//! failed preview-settings read) so `--snap --scene` can draw it. Registered in `files::SCENES`.

use super::source::{Account, Counts, Details, FilesSource, NoEngine, StorageSplit};
use super::*;
use crate::frames::photos::source::{
    Detail, Device, Day, Folder, FixturePhotos, Left, OlderPreview, Photo, PhotoId, PhotosSource, Shape, SourceRef,
    Totals, Viewing,
};
use crate::frames::settings::drive::{BoardDrive, DriveSettings, Insights, Kept, Storage, SyncPane};
use crate::frames::settings::previews::PhotoPreviews;
use std::path::PathBuf;

type R = Result<(), ActionError>;

// ---- Backups, its places not arrived ----

/// A source of the Backups tree whose places never arrive (the rows wait as skeleton).
struct NoPlaces;

#[rustfmt::skip]
impl FilesSource for NoPlaces {
    fn counts(&self) -> Option<Counts> { None }
    fn account(&self) -> Option<Account> { None }
    fn storage_split(&self) -> Option<StorageSplit> { None }
    fn sync_state(&self) -> Option<String> { None }
    fn details(&self, item: &DriveItem, folder: &str) -> Details { NoEngine.details(item, folder) }
    fn changed_label(&self, _: &DriveItem) -> Option<String> { None }
    fn can_add(&self, _: Option<&str>) -> bool { true }
    fn sort_of(&self, _: Option<&str>) -> Option<super::Sort> { None }
    fn set_sort(&mut self, _: Option<&str>, _: super::Sort) {}
    fn trash(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn restore(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn duplicate(&mut self, _: &[DriveItem], _: &[&str]) -> R { Ok(()) }
    fn keep_offline(&mut self, _: &[DriveItem], _: bool) -> R { Ok(()) }
    fn copy_link(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn show_in_file_explorer(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn upload(&mut self, _: Option<&str>, _: &[PathBuf]) -> R { Ok(()) }
    fn new_folder(&mut self, _: Option<&str>, _: &str) -> R { Ok(()) }
    fn rename(&mut self, _: &DriveItem, _: &str) -> R { Ok(()) }
    fn move_to(&mut self, _: &[DriveItem], _: Option<&str>) -> R { Ok(()) }
    fn free_up_space(&mut self, _: &[DriveItem]) -> R { Ok(()) }
    fn open_in_file_explorer(&mut self, _: Option<&str>) -> R { Ok(()) }
    fn changes(&mut self) -> Vec<super::source::Change> { Vec::new() }
    fn backups_root(&self) -> Option<String> { Some(super::source::BACKUPS_ID.into()) }
    fn protection(&self, _: Option<&str>, _: Option<&DriveItem>) -> Option<super::protected::Protection> { None }
}

/// The Backups root with its five rows in hand and the places still out: skeleton rows (or tiles in a grid).
pub(super) fn backups_skeleton(s: &mut State, grid: bool) {
    super::protected::show_backups(s);
    s.actions.source = Box::new(NoPlaces);
    s.clear_selection();
    s.show_detail_pane = false;
    s.tell_folder_shown();
    if grid {
        crate::frames::global::grid::set(s, true);
        // A headless render lays out once: the columns a window this wide measured before.
        s.global.grid.columns = 7;
    }
}

// ---- the photo viewer: the stored preview, and none ----

/// The board's library with the open photo's chip and picture chosen: what the engine's source says when a preview is
/// stored (`format`), or when nothing is (`picture` false, "No preview").
struct Looking {
    inner: FixturePhotos,
    format: &'static str,
    picture: bool,
}

#[rustfmt::skip]
impl PhotosSource for Looking {
    fn devices(&self) -> Vec<Device> { self.inner.devices() }
    fn folders(&self) -> Vec<Folder> { self.inner.folders() }
    fn set_shown(&mut self, source: SourceRef, shown: bool) { self.inner.set_shown(source, shown) }
    fn totals(&self, device: Option<usize>) -> Totals { self.inner.totals(device) }
    fn backup_status(&self) -> Option<crate::frames::photos::source::BackupStatus> { self.inner.backup_status() }
    fn origin(&self) -> String { self.inner.origin() }
    fn days(&self, device: Option<usize>) -> Vec<Day> { self.inner.days(device) }
    fn photo(&self, device: Option<usize>, day: usize, index: usize) -> Option<Photo> { self.inner.photo(device, day, index) }
    fn thumbnail(&self, id: PhotoId, shape: Shape) -> Option<rune::Pixels> {
        if shape == Shape::Preview && !self.picture { None } else { self.inner.thumbnail(id, shape) }
    }
    fn viewing(&self, id: PhotoId) -> Option<Viewing> {
        self.inner.viewing(id).map(|v| Viewing { preview_format: self.format.into(), ..v })
    }
    fn details(&self, id: PhotoId) -> Vec<Detail> { self.inner.details(id) }
    fn kept_offline(&self, id: PhotoId) -> bool { self.inner.kept_offline(id) }
    fn keep_offline(&mut self, id: PhotoId, keep: bool) -> Result<(), Left> { self.inner.keep_offline(id, keep) }
    fn trash(&mut self, ids: &[PhotoId]) -> Result<(), Left> { self.inner.trash(ids) }
    fn restore(&mut self, ids: &[PhotoId]) -> Result<(), Left> { self.inner.restore(ids) }
}

/// Photos with Harbour.heic open over `source`.
fn open_harbour(s: &mut State, source: Box<dyn PhotosSource>) {
    use crate::frames::photos::source::board;
    crate::shell::host::dispatch(s, crate::shell::app::Event::Navigate(crate::shell::app::Route::section(crate::shell::app::Section::Photos)));
    let mut ui = crate::frames::photos::Ui::new(source);
    ui.open_tile(board::HARBOUR.0, board::HARBOUR.1);
    ui.take_intents();
    s.photos = ui;
}

/// dm-186: a stored 2K JPEG preview, current under the setting: the chip says its size and format, no notice.
pub(super) fn viewer_stored(s: &mut State) {
    open_harbour(s, Box::new(Looking { inner: FixturePhotos::new(), format: "2K JPEG", picture: true }));
}

/// dm-186: nothing stored and no thumbnail to show: the engine's "No preview", the stage empty.
pub(super) fn viewer_no_preview(s: &mut State) {
    open_harbour(s, Box::new(Looking { inner: FixturePhotos::new(), format: "No preview", picture: false }));
}

/// dm-159: the stored preview is 1080p JPEG under a 2K setting, the original online only: the notice and "Make 2K
/// preview", beside DW-0605c's 4K.
pub(super) fn viewer_older_2k(s: &mut State) {
    open_harbour(
        s,
        Box::new(FixturePhotos::new().with_older("1080p JPEG", OlderPreview::Make { size: "2K" })),
    );
}

// ---- Settings: Thumbnails and previews, its read failed ----

/// The board's settings source whose preview read failed: the pane says why and offers "Try again".
struct PreviewsFailed(BoardDrive);

#[rustfmt::skip]
impl DriveSettings for PreviewsFailed {
    fn shows(&self, control: crate::frames::settings::drive::Control) -> bool { self.0.shows(control) }
    fn wired(&self, pane: crate::frames::settings::Pane) -> bool { self.0.wired(pane) }
    fn storage(&self) -> Storage { self.0.storage() }
    fn set_limit(&mut self, which: Kept, gb: u32) { self.0.set_limit(which, gb) }
    fn clear(&mut self, which: Kept) { self.0.clear(which) }
    fn sync(&self) -> SyncPane { self.0.sync() }
    fn set_open_at_login(&mut self, on: bool) { self.0.set_open_at_login(on) }
    fn set_paused(&mut self, paused: bool) { self.0.set_paused(paused) }
    fn sync_anyway(&mut self) { self.0.sync_anyway() }
    fn repair(&mut self) { self.0.repair() }
    fn turn_off_explorer(&mut self) { self.0.turn_off_explorer() }
    fn insights(&self) -> &Insights { self.0.insights() }
    fn reload_insights(&mut self) { self.0.reload_insights() }
    fn photo_previews(&self) -> PhotoPreviews { PhotoPreviews::Failed("Couldn't reach Beebeeb.") }
}

pub(super) fn previews_failed(s: &mut State) {
    s.settings.drive = Box::new(PreviewsFailed(BoardDrive::new()));
    crate::frames::settings::open_on(s, "DW-0744");
}
