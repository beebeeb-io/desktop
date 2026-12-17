//! Scenes of the Thumbnails and previews page (`--scene A-previews`, named after the design frame without size and theme).
//! The 960 frames are the same scenes at another size. Fixture data only: the board's 2,431 photos, 4K HEIC, 3.1 GB saved.

use super::super::drive::{BoardDrive, Control, DriveSettings, Insights, Kept, Storage, SyncPane};
use super::super::previews::{PhotoPreviews, PreviewFormat, PreviewSize, ThumbRepairView};
use super::super::{open_on, Pane};
use crate::ui::gate::Scene;
use crate::State;

/// The board's source with this page's answer and its thumbnail run set by the scene.
struct Fixture {
    inner: BoardDrive,
    answer: Option<PhotoPreviews>,
    repair: Option<ThumbRepairView>,
}

impl Fixture {
    fn new(answer: Option<PhotoPreviews>, repair: ThumbRepairView) -> Fixture {
        Fixture {
            inner: BoardDrive::new(),
            answer,
            repair: Some(repair),
        }
    }
}

impl DriveSettings for Fixture {
    fn shows(&self, control: Control) -> bool {
        self.inner.shows(control)
    }
    fn wired(&self, pane: Pane) -> bool {
        self.inner.wired(pane)
    }
    fn storage(&self) -> Storage {
        self.inner.storage()
    }
    fn set_limit(&mut self, which: Kept, gb: u32) {
        self.inner.set_limit(which, gb);
    }
    fn clear(&mut self, which: Kept) {
        self.inner.clear(which);
    }
    fn sync(&self) -> SyncPane {
        self.inner.sync()
    }
    fn set_open_at_login(&mut self, on: bool) {
        self.inner.set_open_at_login(on);
    }
    fn set_paused(&mut self, paused: bool) {
        self.inner.set_paused(paused);
    }
    fn sync_anyway(&mut self) {
        self.inner.sync_anyway();
    }
    fn repair(&mut self) {
        self.inner.repair();
    }
    fn turn_off_explorer(&mut self) {
        self.inner.turn_off_explorer();
    }
    fn insights(&self) -> &Insights {
        self.inner.insights()
    }
    fn reload_insights(&mut self) {
        self.inner.reload_insights();
    }
    fn photo_previews(&self) -> PhotoPreviews {
        self.answer.clone().unwrap_or_else(|| self.inner.photo_previews())
    }
    fn set_photo_previews(&mut self, on: bool) {
        self.inner.set_photo_previews(on);
    }
    fn previews_cost(&self, size: PreviewSize, format: PreviewFormat) -> Option<String> {
        self.inner.previews_cost(size, format)
    }
    fn apply_previews(&mut self, size: PreviewSize, format: PreviewFormat) {
        self.inner.apply_previews(size, format);
    }
    fn thumbnail_repair(&self) -> Option<ThumbRepairView> {
        self.repair
    }
    fn start_thumbnail_repair(&mut self) {
        self.repair = Some(ThumbRepairView {
            running: true,
            ..ThumbRepairView::default()
        });
    }
    fn stop_thumbnail_repair(&mut self) {
        self.repair = Some(ThumbRepairView::default());
    }
}

/// Opens the page on the board's content, with the thumbnail row drawn.
fn open(s: &mut State, answer: Option<PhotoPreviews>, repair: ThumbRepairView) {
    s.settings.drive = Box::new(Fixture::new(answer, repair));
    open_on(s, "DW-0744");
}

fn idle() -> ThumbRepairView {
    ThumbRepairView::default()
}

/// A-previews-change: 2K chosen, nothing stored yet (the choice is drafted, Apply is offered).
fn change(s: &mut State) {
    open(s, None, idle());
    s.settings.choose_previews(Some(PreviewSize::K2), None);
}

pub const SCENES: &[Scene<State>] = &[
    ("A-previews", |s| open(s, None, idle())),
    ("A-previews-960", |s| open(s, None, idle())),
    ("A-previews-full", |s| open(s, None, idle())),
    ("A-previews-off", |s| {
        open(s, None, idle());
        s.settings.drive.set_photo_previews(false);
    }),
    ("A-previews-change", change),
    ("A-previews-apply", |s| {
        change(s);
        s.settings.ask_apply();
    }),
    ("A-previews-compare", |s| {
        open(s, None, idle());
        s.settings.open_compare();
    }),
    ("A-previews-compare-960", |s| {
        open(s, None, idle());
        s.settings.open_compare();
    }),
    ("A-previews-limit", |s| {
        open(s, None, idle());
        s.settings.open_limit(Kept::Previews);
    }),
    ("A-previews-cleared", |s| {
        open(s, None, idle());
        s.settings.drive.clear(Kept::Previews);
        s.settings.toast = Some("Thumbnails and previews cleared");
    }),
    ("A-previews-making", |s| {
        open(
            s,
            None,
            ThumbRepairView {
                running: true,
                done: 12,
                total: 48,
                ..ThumbRepairView::default()
            },
        )
    }),
    ("A-previews-loading", |s| open(s, Some(PhotoPreviews::Loading), idle())),
    ("A-previews-error", |s| {
        open(s, Some(PhotoPreviews::Failed("Beebeeb didn't answer.")), idle())
    }),
];
