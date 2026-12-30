//! An open Office file in the viewer: one [`OfficeView`] per file, over the file's confined renderer
//! (`engine_host::office_host`), and the source's Office arm ([`Office`]). Child of `viewer.rs`.
//!
//! - **The route** is `kinds::office_route` (behind `OFFICE_VIEWER_ON` and `OFFICE_SHIPS`), asked in `begin` BEFORE the
//!   viewer's own kinds. A type that does not ship, and `.ppt`, show DW-1556 and nothing is fetched. A file over the
//!   contract's limit (`check::MAX_INPUT_BYTES`) is refused before anything is read, and so is a PC without the helper.
//! - **The bytes:** the engine's decrypted bytes (`Zeroizing`), read on a worker as any viewer's are, are MOVED into the
//!   renderer's host ([`OfficeView::open`]) and never copied elsewhere.
//! - **The asks:** the view asks for a page, a tile, a thumbnail or an anchor while it is drawn
//!   ([`OfficeView::picture`], as a PDF's pages are asked: `viewer_pages.rs`) and for a block of cells
//!   ([`OfficeView::wants_cells`]). A picture is asked once; meanwhile the nearest held picture of the same page at
//!   another scale stays up. An ask that scrolled past (two builds of the view that did not want it) is cancelled; at
//!   most [`TEXTURE_CAP_BYTES`] of pixels are held.
//! - **Plaintext:** a close, a lock and a sign-out drop every picture and wipe the body this view holds (sheet names,
//!   cells, formulas, outline). Pixels handed to the toolkit cannot be overwritten there, only dropped.
//!
//! Thread rule: the window's thread only. Every host call returns at once (`office_host`'s rule); the asks live in
//! `RefCell`s because the view asks while it is drawn (`&self`).
//!
//! Must not: build the editor's body (`Body::Word` is the fixture source's only; lock 1), save anything (lock 3: the
//! source does not override `save_document`, `resolve_document` or `commands`), log a name, a cell or a byte.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use beebeeb_engine::account::SessionGeneration;
use beebeeb_engine::app::office_scratch::ScratchStore;
use beebeeb_engine::app::viewer_api::{OpenFileError, OpenFileFacts, StagedSave};
use beebeeb_office_protocol::check;
use beebeeb_office_protocol::office::{Align, Dirty};
use zeroize::{Zeroize, Zeroizing};

use super::{EngineViewerSource, OpenError, OpenFile, Opening, Recorded, ViewerEngine, body_of, file_of, log, read_for};
use crate::engine_host::office_host::{
    self, CannotOpen, CellData, CellRange, CloseWhy, DocKind, EditEvent, EditKind, EditOp, Edited, Event, HitMode,
    NoPreview as HostNoPreview, OfficeHost, OfficeState as HostState, OutlineEntry, PageSize, Purpose, Rect, RequestId,
    Template, Wake,
};
use crate::frames::office::docs::{DocBody, DocView};
use crate::frames::office::edit::sheet as cell_editor;
use crate::frames::office::edit::slide as slide_edit;
use crate::frames::office::sheets::{self, BLOCK_COLS, BLOCK_ROWS, SheetAnchor, SheetView};
use crate::frames::office::slides::{DeckBody, DeckView, SlideThumb};
use crate::frames::office::states::{self, OfficeState as ViewState, Reason, StateBody};
use crate::frames::viewers::kinds::{
    self, OFFICE_SHIPS, OFFICE_VIEWER_ON, OfficeKind, OfficePicture, OfficeRoute, OfficeShips, THUMB_W_PT, TILE_PX,
};
use crate::frames::viewers::source::{Body, EditAnswer, Stopped};

#[path = "viewer_office/cells.rs"]
mod cells;
#[path = "viewer_office/edit.rs"]
mod edit;
pub(crate) use edit::wait_for_dropped_saves;
pub(in crate::engine_host::viewer) use edit::{SAVE_LAND_WAIT, wait_until_landed};
#[path = "viewer_office/glue.rs"]
mod glue;
#[path = "viewer_office/recovery.rs"]
mod recovery;
#[path = "viewer_office/text_draft.rs"]
pub(crate) mod text_draft;
#[cfg(test)]
#[path = "viewer_office/typing_latency_tests.rs"]
mod typing_latency_tests;
use cells::{Inflight, covers};
#[cfg_attr(not(test), allow(unused_imports))] // the tests set it
pub(crate) use glue::{EditShips, Office};

/// The pixels one open file holds at most (`w × h × 4` of every held picture). Past it the least recently wanted
/// pictures go first, never one wanted since the last poll.
pub(crate) const TEXTURE_CAP_BYTES: u64 = 256 * 1024 * 1024;
/// An ask that is not wanted again by this many builds of the view is cancelled. Counted per poll that follows a build
/// (one that wanted a picture); a poll with no build before it counts nothing ([`OfficeView::end_turn`]).
const UNWANTED_POLLS: u8 = 2;
/// A sheet's first block, asked as soon as its sheets are known.
const FIRST_ROWS: u32 = 64;
const FIRST_COLS: u32 = 26;
/// A column or row the file has not sized yet (Excel's defaults, in points).
const DEFAULT_COL_PT: f32 = 48.0;
const DEFAULT_ROW_PT: f32 = 15.0;
/// How many asked blocks of cells are remembered (the oldest are forgotten first).
const ASKED_BLOCKS_KEPT: usize = 4_096;

// ---------------------------------------------------------------------------------------------------------------
// The host, as this view uses it
// ---------------------------------------------------------------------------------------------------------------

/// The calls the view makes of its renderer: [`OfficeHost`] in the app ([`Live`]), a fake in the tests. Every call
/// returns at once. A request is named by this view's own number (the host's ids are its own).
#[cfg_attr(not(test), allow(dead_code))] // the editor calls reach it through the window once it is wired
pub(crate) trait Host: Send {
    fn state(&self) -> HostState;
    fn poll(&mut self) -> Vec<HostEvent>;
    fn request_page(&mut self, page: u32, scale: f32, region: Option<Rect>) -> Option<u64>;
    fn request_anchor(&mut self, sheet: u32, anchor: u32, scale: f32) -> Option<u64>;
    fn cancel(&mut self, id: u64);
    fn request_outline(&mut self) -> bool;
    fn request_stats(&mut self) -> bool;
    fn request_cells(&mut self, sheet: u32, range: CellRange) -> bool;
    fn retry(&mut self) -> bool;
    fn close(&mut self, why: CloseWhy);
    // An editing session's calls. The defaults are a viewer's: nothing is taken. `Some(n)`: sent, answered by a
    // [`HostEdit`] carrying `n` (this view's own number, as for a picture).
    fn edit(&mut self, _op: EditOp) -> Option<u64> {
        None
    }
    fn hit(&mut self, _page: u32, _x_pt: f32, _y_pt: f32, _mode: HitMode) -> Option<u64> {
        None
    }
    fn copy(&mut self) -> Option<u64> {
        None
    }
    fn layouts(&mut self) -> Option<u64> {
        None
    }
    fn insert_image(&mut self, _bytes: Zeroizing<Vec<u8>>, _png: bool) -> Option<u64> {
        None
    }
    fn save_bytes(&mut self, _purpose: Purpose) -> Option<u64> {
        None
    }
    /// The editor's answers since the last call. Never blocks, and never loses what `poll` hands over.
    fn poll_edit(&mut self) -> Vec<HostEdit> {
        Vec::new()
    }
    /// Where this editing session's unsaved work is sealed when a lock comes (the host's worker calls it).
    /// What the editor's guard said editing would drop (the file opened read-only in the viewer). Default: nothing.
    fn guarded(&self) -> Vec<beebeeb_office_protocol::office::DroppedPart> {
        Vec::new()
    }
    fn set_flush_sink(&mut self, _sink: crate::engine_host::office_host::FlushSink) {}
    /// The save the helper handed bytes for did not land (Conflict, Failed, refused): its edits are unsaved again,
    /// so a lock seals them and a sign-out counts them. Default: nothing.
    fn save_not_landed(&mut self) {}
    /// A sign-out counts this document as unsaved ([`OfficeHost::counts_unsaved`]). Default: it does not.
    fn counts_unsaved(&mut self, _as_saved: bool) -> bool {
        false
    }
    /// Nothing is unsaved, or a lock sealed all of it. Default: not known.
    fn draft_sealed(&self) -> bool {
        false
    }
}

/// What an editing session answered. Every payload passed the protocol's check in the host.
pub(crate) enum HostEdit {
    Edited(Box<Edited>),
    Clip {
        text: String,
        html: Option<String>,
    },
    Layouts(Vec<String>),
    /// The document serialised for request `id`, and the revision it is.
    Saved {
        id: u64,
        #[cfg_attr(not(test), allow(dead_code))] // a snapshot's (w04) is told apart by it
        purpose: Purpose,
        revision: u64,
        content: u64,
        bytes: Zeroizing<Vec<u8>>,
    },
    /// The helper refused request `id` and the session goes on. `too_large`: it said the answer is too large (a copy
    /// of that much: "Too much to copy at once").
    Failed {
        id: u64,
        too_large: bool,
    },
    /// The helper restarted from a snapshot; `at` is its time of day (UTC, "09:41").
    Restored {
        at: String,
    },
    /// A second crash within a minute: the document is read-only now (the editor is no longer live).
    ReadOnly,
}

/// What the host handed over since the last poll. Every payload passed the protocol's check in the host.
pub(crate) enum HostEvent {
    /// The state changed: read [`Host::state`].
    State,
    /// A page, a tile, a thumbnail or an anchor that was asked under `id`: `w` × `h` RGBA8.
    Picture {
        id: u64,
        w: u32,
        h: u32,
        rgba: Vec<u8>,
        missing_content: bool,
    },
    Outline(Vec<OutlineEntry>),
    Stats {
        words: u32,
    },
    Cells {
        sheet: u32,
        range: CellRange,
        data: CellData,
    },
}

/// The app's host, with this view's numbers for its requests.
struct Live {
    host: OfficeHost,
    ids: HashMap<u64, RequestId>,
    back: HashMap<RequestId, u64>,
    next: u64,
    /// What `poll_edit` moved out of the host's poll on its way to the next [`Host::poll`] (never lost).
    parked: Vec<HostEvent>,
}

impl Live {
    fn new(host: OfficeHost) -> Live {
        Live {
            host,
            ids: HashMap::new(),
            back: HashMap::new(),
            next: 0,
            parked: Vec::new(),
        }
    }

    fn number(&mut self, id: Option<RequestId>) -> Option<u64> {
        let id = id?;
        let ours = self.next;
        self.next = self.next.wrapping_add(1);
        self.ids.insert(ours, id);
        self.back.insert(id, ours);
        Some(ours)
    }

    /// The view's number of an answered request, which is not asked about again.
    fn answered(&mut self, id: RequestId) -> u64 {
        let ours = self.back.remove(&id).unwrap_or(u64::MAX);
        self.ids.remove(&ours);
        ours
    }

    /// What the host's poll handed over, as this view's events, after `out`.
    fn convert(&mut self, out: &mut Vec<HostEvent>) {
        let events = self.host.poll();
        for event in events {
            match event {
                Event::State => out.push(HostEvent::State),
                Event::Page {
                    id,
                    w,
                    h,
                    rgba,
                    missing_content,
                    ..
                }
                | Event::Anchor {
                    id,
                    w,
                    h,
                    rgba,
                    missing_content,
                    ..
                } => match self.back.remove(&id) {
                    Some(ours) => {
                        self.ids.remove(&ours);
                        out.push(HostEvent::Picture {
                            id: ours,
                            w,
                            h,
                            rgba,
                            missing_content,
                        });
                    }
                    // Cancelled here meanwhile: nobody waits for it.
                    None => wipe_rgba(rgba),
                },
                Event::Outline(entries) => out.push(HostEvent::Outline(entries)),
                Event::Stats { words } => out.push(HostEvent::Stats { words }),
                Event::Cells { sheet, range, data } => out.push(HostEvent::Cells { sheet, range, data }),
            }
        }
    }
}

impl Host for Live {
    fn state(&self) -> HostState {
        self.host.state()
    }

    fn poll(&mut self) -> Vec<HostEvent> {
        let mut out = std::mem::take(&mut self.parked);
        self.convert(&mut out);
        out
    }

    fn request_page(&mut self, page: u32, scale: f32, region: Option<Rect>) -> Option<u64> {
        let id = self.host.request_page(page, scale, region);
        self.number(id)
    }

    fn request_anchor(&mut self, sheet: u32, anchor: u32, scale: f32) -> Option<u64> {
        let id = self.host.request_anchor(sheet, anchor, scale);
        self.number(id)
    }

    fn cancel(&mut self, id: u64) {
        if let Some(theirs) = self.ids.remove(&id) {
            self.back.remove(&theirs);
            self.host.cancel(theirs);
        }
    }

    fn request_outline(&mut self) -> bool {
        self.host.request_outline()
    }

    fn request_stats(&mut self) -> bool {
        self.host.request_stats()
    }

    fn request_cells(&mut self, sheet: u32, range: CellRange) -> bool {
        self.host.request_cells(sheet, range)
    }

    fn retry(&mut self) -> bool {
        // Only a retry the host took starts afresh: a refused one leaves the asks on their way as they are.
        let taken = self.host.retry();
        if taken {
            self.ids.clear();
            self.back.clear();
        }
        taken
    }

    fn close(&mut self, why: CloseWhy) {
        self.ids.clear();
        self.back.clear();
        self.parked.clear();
        self.host.close(why);
    }

    fn edit(&mut self, op: EditOp) -> Option<u64> {
        let id = self.host.edit(op).ok();
        self.number(id)
    }

    fn hit(&mut self, page: u32, x_pt: f32, y_pt: f32, mode: HitMode) -> Option<u64> {
        let id = self.host.hit(page, x_pt, y_pt, mode).ok();
        self.number(id)
    }

    fn copy(&mut self) -> Option<u64> {
        let id = self.host.copy().ok();
        self.number(id)
    }

    fn layouts(&mut self) -> Option<u64> {
        let id = self.host.layouts().ok();
        self.number(id)
    }

    fn insert_image(&mut self, bytes: Zeroizing<Vec<u8>>, png: bool) -> Option<u64> {
        let id = self.host.insert_image(bytes, png).ok();
        self.number(id)
    }

    fn save_bytes(&mut self, purpose: Purpose) -> Option<u64> {
        let id = self.host.save_bytes(purpose).ok();
        self.number(id)
    }

    fn set_flush_sink(&mut self, sink: crate::engine_host::office_host::FlushSink) {
        self.host.set_flush_sink(sink);
    }

    fn save_not_landed(&mut self) {
        self.host.save_not_landed();
    }

    fn counts_unsaved(&mut self, as_saved: bool) -> bool {
        self.host.counts_unsaved(as_saved)
    }

    fn draft_sealed(&self) -> bool {
        self.host.draft_sealed()
    }

    fn guarded(&self) -> Vec<beebeeb_office_protocol::office::DroppedPart> {
        self.host.guarded()
    }

    fn poll_edit(&mut self) -> Vec<HostEdit> {
        // The host moves the editor's answers out of its queue in `poll`: what else came with them is kept for the
        // next `poll`, never dropped.
        let mut parked = std::mem::take(&mut self.parked);
        self.convert(&mut parked);
        self.parked = parked;
        let mut out = Vec::new();
        for event in self.host.poll_edit() {
            out.push(match event {
                EditEvent::Edited { id, edited } => {
                    self.answered(id);
                    HostEdit::Edited(edited)
                }
                EditEvent::Clip { id, text, html } => {
                    self.answered(id);
                    HostEdit::Clip { text, html }
                }
                EditEvent::Layouts { id, names } => {
                    self.answered(id);
                    HostEdit::Layouts(names)
                }
                EditEvent::Saved {
                    id,
                    purpose,
                    revision,
                    content,
                    bytes,
                } => HostEdit::Saved {
                    id: self.answered(id),
                    purpose,
                    revision,
                    content,
                    bytes,
                },
                EditEvent::Failed { id, why } => HostEdit::Failed {
                    id: self.answered(id),
                    too_large: why == crate::engine_host::office_host::EditFailure::TooLarge,
                },
                EditEvent::Restored { at, .. } => HostEdit::Restored { at: clock_words(at) },
                EditEvent::ReadOnly { .. } => HostEdit::ReadOnly,
            });
        }
        out
    }
}

/// A time of day as "09:41" (UTC; the words only say roughly when).
fn clock_words(at: std::time::SystemTime) -> String {
    clock_in(at, &chrono::Local)
}

/// "14:32" in `zone`.
fn clock_in<Z: chrono::TimeZone>(at: std::time::SystemTime, zone: &Z) -> String
where
    Z::Offset: std::fmt::Display,
{
    chrono::DateTime::<chrono::Utc>::from(at)
        .with_timezone(zone)
        .format("%H:%M")
        .to_string()
}

fn wipe_rgba(mut rgba: Vec<u8>) {
    rgba.zeroize();
}

/// The protocol's kind of an Office type. `None`: `.ppt`, which has no renderer (2482 Q5).
fn doc_kind(kind: OfficeKind) -> Option<DocKind> {
    Some(match kind {
        OfficeKind::Docx => DocKind::Docx,
        OfficeKind::Doc => DocKind::Doc,
        OfficeKind::Xlsx => DocKind::Xlsx,
        OfficeKind::Xls => DocKind::Xls,
        OfficeKind::Pptx => DocKind::Pptx,
        OfficeKind::Ppt => return None,
    })
}

/// The scale a page is asked at: [`check::render_scale`] once, the same `f32` to the host (the helper refuses a raster
/// one pixel off).
pub(crate) fn scale_of(zoom_pct: u16, dpi: u16) -> f32 {
    check::render_scale(f32::from(zoom_pct) / 100.0, f32::from(dpi))
}

/// The scale a filmstrip slide `w_pt` wide is asked at: [`THUMB_W_PT`] wide at `dpi`.
pub(crate) fn thumb_scale(dpi: u16, w_pt: f32) -> f32 {
    THUMB_W_PT * f32::from(dpi) / 96.0 / w_pt
}

/// The pixels at `scale` an edit's `rect` (page points) covers, and a margin round it ([`PATCH_MARGIN_PT`]):
/// `[left, top, right, bottom)` as whole numbers.
fn dirty_box(rect: &beebeeb_office_protocol::office::RectPt, scale: f32) -> [f32; 4] {
    let m = PATCH_MARGIN_PT;
    [
        ((rect.x - m) * scale).floor().max(0.0),
        ((rect.y - m) * scale).floor().max(0.0),
        ((rect.x + rect.w + m) * scale).ceil(),
        ((rect.y + rect.h + m) * scale).ceil(),
    ]
}

/// Tile (`col`, `row`) of a page of `size` at `scale`: a [`TILE_PX`] square, the last column and row clipped to the
/// page's raster. `None`: past the page.
pub(crate) fn tile_region(size: &PageSize, scale: f32, col: u32, row: u32) -> Option<Rect> {
    let (w, h) = check::page_pixels(size, scale)?;
    let (x, y) = (col.checked_mul(TILE_PX)?, row.checked_mul(TILE_PX)?);
    if x >= w || y >= h {
        return None;
    }
    Some(Rect {
        x,
        y,
        w: TILE_PX.min(w - x),
        h: TILE_PX.min(h - y),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// The view
// ---------------------------------------------------------------------------------------------------------------

/// Where the host is, as far as the body goes: a change rebuilds the body; the same again does not.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Pages(u32),
    Sheets(u32),
    State(ViewState),
    Closed,
}

/// The body under construction and what the asks need of the document.
struct Model {
    phase: Phase,
    body: Body,
    /// A new body to hand at the next poll.
    dirty: bool,
    /// Handed once instead of the body (a lock or a sign-out closed the renderer).
    closing: Option<Body>,
    /// The pages' sizes, while the host is in `Pages`.
    sizes: Vec<PageSize>,
    /// Rows and columns of each named sheet, and how many sheets follow without a name.
    sheets: Vec<(u32, u32)>,
    more: u32,
    /// The workbook is open for editing: the grid goes on past the last filled cell.
    room: bool,
    /// The blocks of the active sheet the host took (each asked once).
    asked: Vec<CellRange>,
    /// The blocks the host took and has not answered yet: an edit sent meanwhile makes the answer stale.
    inflight: Vec<Inflight>,
    /// What the sheets are called.
    names: cells::Names,
}

/// One held picture.
struct Held {
    pixels: rune::Pixels,
    /// What it costs against the cap: its pixels, and the copy of them a tile of an editor keeps.
    bytes: u64,
    /// The picture's size, in pixels.
    size: (u32, u32),
    /// A tile of an editing session: the pixels as handed to `pixels` (which cannot be read back), so that a key's
    /// redraw asks only the rows it changed and paints them over this copy, instead of asking every tile it crosses
    /// whole. Overwritten when dropped.
    copy: Option<Zeroizing<Vec<u8>>>,
    /// The poll turn it was last wanted in.
    wanted: u64,
    /// The poll turn the window last asked for exactly this picture (a stand-in shown for another scale does not count).
    sought: u64,
    /// The newest revision the editor had reported when it was held: nothing held is older than the revision the
    /// view claims (an `Edited` drops what it names).
    #[cfg(test)]
    revision: u64,
    /// An edit redrew what this shows: it stays on screen (its pixels are the nearest to the truth) until the picture
    /// asked again replaces it.
    stale: bool,
}

/// One ask on its way.
struct Out {
    key: OfficePicture,
    /// Polls ended without it being wanted.
    misses: u8,
    wanted: u64,
    /// A key was typed since it was asked (a backdrop's ask is left to land, not ended): what comes is held stale.
    stale: bool,
    /// The rows of held tiles this ask paints over, not a picture of its own: its answer is those rows.
    patch: Option<Patch>,
}

/// The rows a key changed, asked as one picture (one request, whatever number of tiles they cross) and painted over
/// the copy of every held tile they cross.
struct Patch {
    /// What was asked, in the page's pixels.
    region: Rect,
    tiles: Vec<PatchTile>,
}

struct PatchTile {
    key: OfficePicture,
    /// The tile's corner in the page's pixels.
    at: (u32, u32),
    /// The rows of the tile that are painted, `(x, y, w, h)` in the tile's own pixels.
    rows: Rect,
}

impl Out {
    fn new(key: OfficePicture, wanted: u64) -> Out {
        Out {
            key,
            misses: 0,
            wanted,
            stale: false,
            patch: None,
        }
    }

    /// The pictures this ask is for: its key, or the tiles its rows are painted over.
    fn keys(&self) -> Vec<OfficePicture> {
        match &self.patch {
            Some(patch) => patch.tiles.iter().map(|tile| tile.key).collect(),
            None => vec![self.key],
        }
    }
}

/// The pictures of one open file and the asks for them.
#[derive(Default)]
struct Pictures {
    held: HashMap<OfficePicture, Held>,
    out: HashMap<u64, Out>,
    asking: HashMap<OfficePicture, u64>,
    /// Asked and refused by the host: never asked again (until the document opens again).
    refused: HashSet<OfficePicture>,
    /// Wanted since the last poll.
    wanted: HashSet<OfficePicture>,
    /// The poll turn: one per poll that followed a build of the view (a poll with none says nothing about what the window
    /// wants, so the turn it asked in is still the last: a key's answer is taken in with no frame drawn before it).
    turn: u64,
    /// The newest revision an `Edited` reported (0: none yet, a viewer's).
    revision: u64,
    /// Test: redraw as a key did before fa2-typing (whole tiles, the page held under them with every key), so a
    /// measurement can set the two side by side in one run.
    #[cfg(test)]
    legacy: bool,
}

/// A key's typing latency being measured: the pictures its edit redrew that the window wants, and when it was typed.
struct Measure {
    start: Instant,
    /// Key to the helper's `Edited` having been applied (ms).
    edited_ms: u64,
    /// Keys typed over this one before it was drawn: they are on screen with it (their start, their edited_ms).
    carried: Vec<(Instant, u64)>,
    waiting: HashSet<OfficePicture>,
}

/// Stats are asked once typing pauses this long.
const STATS_PAUSE: Duration = Duration::from_millis(300);

/// How many cells' words are kept until they are known to be taken: a Delete over a selection sends the most at once.
const TYPED_KEPT: usize = cell_editor::CLEAR_MAX;

/// How long the editor's answer to a key is kept from the window while the pictures it redrew are on their way: the
/// window then draws the caret and the new pixels in one frame, instead of the caret in one and the pixels in the next
/// (each frame waits for the display, and the window's thread with it). A frame's time: 16 ms.
pub(crate) const HOLD_FOR_PIXELS: Duration = Duration::from_millis(16);

/// The page held under the tiles is drawn at this zoom (the lowest scale a tile scene has): 100 %.
const BACKDROP_ZOOM_PCT: u16 = 100;

/// A tile is redrawn by its changed rows alone when they are at most this share of its height (in eighths); more
/// than that, the whole tile is asked as before (the rows would cost almost what the tile does).
const PATCH_AT_MOST_EIGHTHS: u32 = 4;

/// What is added round the rows an edit changed, in points: a glyph's ink (an accent, a descender) reaches past its
/// line's box, so the rows painted over are a little more than the ones the engine names.
const PATCH_MARGIN_PT: f32 = 6.0;

/// A key whose pictures are not on screen this long after its edit is lost (counted, never dropped silently).
const LOST_AFTER: Duration = Duration::from_secs(1);

/// When the words are next asked, and whether a timer thread waits for it.
#[derive(Default)]
struct StatsDue {
    at: Option<Instant>,
    armed: bool,
}

/// What an edit did to the pictures ([`Pictures::stale_where`]).
#[derive(Default)]
struct Stale {
    /// The asks that ended, to cancel at the host.
    ended: Vec<u64>,
    /// The keys to ask again whole.
    waiting: HashSet<OfficePicture>,
    /// The held tiles to redraw by their changed rows alone, and those rows in the tile's pixels.
    patches: Vec<(OfficePicture, Rect)>,
}

impl Pictures {
    /// Test: redraw as before fa2-typing ([`Pictures::legacy`]); never outside the tests.
    fn legacy(&self) -> bool {
        #[cfg(test)]
        return self.legacy;
        #[cfg(not(test))]
        false
    }

    /// Whether an edit leaves `key` to the pause in typing (the page held under the tiles) instead of asking it at once.
    fn defers(&self, key: &OfficePicture) -> bool {
        !self.legacy() && is_backdrop(key)
    }

    /// Drop every held picture (and the refusals) `gone` names. An ask on its way is not touched: those an edit hits end
    /// in [`Pictures::stale_where`].
    fn drop_where(&mut self, gone: impl Fn(&OfficePicture) -> bool) {
        self.held.retain(|key, _| !gone(key));
        self.refused.retain(|key| !gone(key));
    }

    /// An edit redrew the pictures `hit` names: what is held of them stays, marked stale, and what is on its way
    /// for them (asked before the edit's answer) ends; returns those cancelled asks' ids, the keys that will be
    /// asked again because the window wants them, and the held tiles whose redraw is only the rows `patch_of` gives
    /// (a tile with nothing else wrong with it, whose copy is kept).
    ///
    /// A backdrop is neither ended nor asked again here: it is the page held under the tiles, drawn only while a tile
    /// is on its way, and its redraw waits for typing to pause (`OfficeView::refresh_backdrops`).
    fn stale_where(
        &mut self,
        hit: impl Fn(&OfficePicture) -> bool,
        patch_of: impl Fn(&OfficePicture) -> Option<Rect>,
    ) -> Stale {
        let turn = self.turn;
        let legacy = self.legacy();
        let deferred = |key: &OfficePicture| !legacy && is_backdrop(key);
        let mut stale = Stale::default();
        for (key, held) in self.held.iter_mut() {
            if !hit(key) {
                continue;
            }
            let clean = !held.stale;
            held.stale = true;
            if deferred(key) || held.sought.saturating_add(1) < turn {
                continue;
            }
            match patch_of(key).filter(|_| !legacy && clean && held.copy.is_some()) {
                Some(rows) => stale.patches.push((*key, rows)),
                None => {
                    stale.waiting.insert(*key);
                }
            }
        }
        self.refused.retain(|key| !hit(key));
        for out in self.out.values_mut() {
            if deferred(&out.key) && hit(&out.key) {
                out.stale = true;
            }
        }
        // An ask for rows ends when the edit hits any of its tiles: they are all asked whole then (what the rows were to
        // paint over is not the document any more).
        stale.ended = self
            .out
            .iter()
            .filter(|(_, out)| !deferred(&out.key) && out.keys().iter().any(&hit))
            .map(|(id, _)| *id)
            .collect();
        for id in &stale.ended {
            if let Some(out) = self.out.remove(id) {
                for key in out.keys() {
                    self.asking.remove(&key);
                    stale.waiting.insert(key);
                }
            }
        }
        stale
    }

    fn forget(&mut self) {
        self.held.clear();
        self.out.clear();
        self.asking.clear();
        self.refused.clear();
        self.wanted.clear();
    }

    fn held_bytes(&self) -> u64 {
        self.held.values().map(|held| held.bytes).sum()
    }

    /// The nearest held picture of the same page (slide, anchor) at another scale. Tiles have none: a tile of another
    /// scale covers another part of the page.
    fn nearest(&mut self, which: OfficePicture) -> Option<rune::Pixels> {
        let key = *self
            .held
            .keys()
            .filter(|held| same_picture(held, &which))
            .min_by_key(|held| density(held).abs_diff(density(&which)))?;
        let turn = self.turn;
        let held = self.held.get_mut(&key)?;
        held.wanted = turn;
        Some(held.pixels.clone())
    }

    /// Drop the least recently wanted pictures until at most `cap` bytes are held; never one wanted this turn.
    fn hold_to(&mut self, cap: u64) {
        let mut total = self.held_bytes();
        while total > cap {
            let turn = self.turn;
            let Some(oldest) = self
                .held
                .iter()
                .filter(|(_, held)| held.wanted < turn)
                .min_by_key(|(_, held)| held.wanted)
                .map(|(key, _)| *key)
            else {
                break;
            };
            if let Some(gone) = self.held.remove(&oldest) {
                total -= gone.bytes;
            }
        }
    }
}

/// How soon a redrawn picture is asked again: the pages before the thumbnails, the caret's page before the others, and on
/// a page the tiles nearest to the caret first.
fn from_caret(key: &OfficePicture, caret: Option<(u32, f32)>) -> (bool, u32, u32, u32) {
    let (at, y) = caret.unwrap_or((0, 0.0));
    match *key {
        OfficePicture::Tile {
            page,
            zoom_pct,
            dpi,
            col,
            row,
        } => {
            let line = if page == at {
                (y * scale_of(zoom_pct, dpi)).max(0.0) as u32 / TILE_PX
            } else {
                0
            };
            (false, page.abs_diff(at), row.abs_diff(line), col)
        }
        OfficePicture::Page { page, .. } | OfficePicture::Backdrop { page, .. } => (false, page.abs_diff(at), 0, 0),
        OfficePicture::Thumb { slide, .. } => (true, slide.abs_diff(at), 0, 0),
        OfficePicture::Anchor { .. } => (true, 0, 0, 0),
    }
}

/// The page held under the tiles: redrawn when typing pauses, not by every key.
fn is_backdrop(key: &OfficePicture) -> bool {
    matches!(key, OfficePicture::Backdrop { .. })
}

fn same_picture(a: &OfficePicture, b: &OfficePicture) -> bool {
    match (a, b) {
        (
            OfficePicture::Page { page: x, .. } | OfficePicture::Backdrop { page: x, .. },
            OfficePicture::Page { page: y, .. } | OfficePicture::Backdrop { page: y, .. },
        ) => x == y,
        (OfficePicture::Thumb { slide: x, .. }, OfficePicture::Thumb { slide: y, .. }) => x == y,
        (
            OfficePicture::Anchor {
                sheet: s1, anchor: a1, ..
            },
            OfficePicture::Anchor {
                sheet: s2, anchor: a2, ..
            },
        ) => s1 == s2 && a1 == a2,
        _ => false,
    }
}

/// How dense a picture is (zoom × dpi), to find the nearest scale.
fn density(which: &OfficePicture) -> u32 {
    match *which {
        OfficePicture::Page { zoom_pct, dpi, .. }
        | OfficePicture::Tile { zoom_pct, dpi, .. }
        | OfficePicture::Anchor { zoom_pct, dpi, .. } => u32::from(zoom_pct) * u32::from(dpi),
        OfficePicture::Thumb { dpi, .. } | OfficePicture::Backdrop { dpi, .. } => u32::from(dpi) * 100,
    }
}

/// What an ask came to.
enum Asked {
    Id(u64),
    /// The host refused it, or it is outside the document: never asked again.
    Refused,
    /// Not open yet (or no more): asked again when it is.
    NotNow,
}

/// One open Office file: its renderer, the pictures it rendered, the body the window draws.
pub(crate) struct OfficeView {
    host: RefCell<Option<Box<dyn Host>>>,
    kind: OfficeKind,
    kept: bool,
    model: RefCell<Model>,
    pictures: RefCell<Pictures>,
    cap: u64,
    /// An editing session (`open_edit`, `new_doc`): what it edits.
    editing: Option<EditKind>,
    /// The editor's answers not taken yet (`poll_edit`), in order.
    edit_out: VecDeque<EditAnswer>,
    /// Serialised documents the editor handed over, not taken yet.
    saved: Vec<SavedBytes>,
    /// Requests the helper refused, not taken yet.
    failed: Vec<u64>,
    /// The copies asked and not answered yet, oldest first: a refusal of one is said ("Too much to copy at once").
    copies: Vec<u64>,
    /// How many edits and images went to the editor: what is typed after a look at the document is told by it.
    edits: u64,
    /// The words last sent for a cell, by request: refused, they go back to the person ([`cell_editor::give_back`]).
    typed: VecDeque<(u64, cell_editor::Refused)>,
    /// The tools pressed and not answered yet, oldest first: a refusal of one is said, and a slide change's
    /// last count and slide are put back ([`slide_edit::settle`]).
    tools: VecDeque<(u64, Option<slide_edit::Sent>)>,
    /// Where the snapshots the helper hands over are kept (an editing session of a file; not a new document).
    tap: Option<recovery::Tap>,
    /// The app's session: a snapshot is written by a thread of its own ([`recovery::Tap::keep_soon`]). A test's view writes
    /// it at once.
    drafts_soon: bool,
    /// An earlier editing of the file, kept on this PC, is offered over the document and not answered yet: the document
    /// takes no change, because the draft of one would take that one's place. `None`: not looked at yet.
    offer: Cell<Option<bool>>,
    /// The content id of what a helper restart reopens: the last bytes the helper handed over (a snapshot or a save,
    /// the worker holds the newest), else the opened document (0). `None`: not known.
    held: Option<u64>,
    /// How the window is woken (the editor's own, unthrottled): the stats timer rings it when typing pauses.
    wake: Option<Wake>,
    /// When the words are next asked ([`STATS_PAUSE`] after the last edit).
    stats: Arc<Mutex<StatsDue>>,
    /// When each edit not yet answered was sent, oldest first.
    keys: VecDeque<Instant>,
    /// The keys whose redrawn pictures are not all on screen yet.
    measures: Vec<Measure>,
    /// Key-to-pixels times of this document, in ms (logged as p50/p95 when it closes).
    samples: Vec<u64>,
    /// Key-to-pixels times since the last stderr line, and the keys lost since then.
    since: Vec<u64>,
    lost: u64,
    /// The same keys' two parts: key to the helper's `Edited` taken, and that to the last of the pixels it redrew.
    since_edit: Vec<u64>,
    since_pix: Vec<u64>,
    /// The work the window's pictures asked of the helper since the last stderr line: asks, and the pixels of them.
    asked_n: Cell<u64>,
    asked_px: Cell<u64>,
    /// A key's redraw is being asked now ([`OfficeView::count_ask`]).
    counting: Cell<bool>,
    /// Test: the asks a key's redraw made, and their pixels, since the view opened (the line's are taken at each pause).
    #[cfg(test)]
    asked_total: Cell<(u64, u64)>,
    /// When the last key was sent: a stale backdrop waits for typing to pause ([`OfficeView::picture`]).
    last_key: Cell<Option<Instant>>,
    /// How long an `Edited` is kept from the window while the pictures it redrew come ([`OfficeView::held_for`]); `None`:
    /// not at all (a view with no window to wake).
    hold: Cell<Option<Duration>>,
    /// How long after the last key typing counts as paused (a test makes it long, so that a slow machine does not pause
    /// the typing of a test).
    #[cfg(test)]
    pause: Cell<Duration>,
    /// The open's clock until its first page is drawn (then None).
    open_times: Option<OpenTimes>,
}

/// The document as the helper serialised it, for request `id`.
pub(crate) struct SavedBytes {
    pub(crate) id: u64,
    pub(crate) revision: u64,
    pub(crate) content: u64,
    pub(crate) bytes: Zeroizing<Vec<u8>>,
}

/// What the server answered a save whose bytes the view handed over ([`OfficeView::save_answered`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SaveAnswer {
    /// The server confirmed it (`Settled::Saved`).
    Landed,
    /// Stored on this PC, not sent yet (`Settled::Queued`): the draft goes once the upload lands.
    Queued,
    /// Conflict, failed or refused: nothing holds the edits but this PC's draft.
    NotLanded,
}

/// Where a save the view asked for stands.
pub(crate) enum SaveWait {
    Waiting,
    /// The document's bytes, the revision they are and the content state.
    Done(Zeroizing<Vec<u8>>, u64, u64),
    /// The helper refused it, or stopped: nothing will come.
    Failed,
}

/// The protocol's kind of an editing session, as the viewer's.
fn view_kind(kind: EditKind) -> OfficeKind {
    match kind {
        EditKind::Docx => OfficeKind::Docx,
        EditKind::Xlsx => OfficeKind::Xlsx,
        EditKind::Pptx => OfficeKind::Pptx,
    }
}

/// What the read of the bytes took, noted by the reading worker for the view opened on them next (one open at a time).
static LAST_READ: Mutex<Option<ReadNote>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct ReadNote {
    here: bool,
    pressed: Instant,
    read_ms: u64,
}

/// The reading worker: the bytes are in hand `read_ms` after the press at `pressed`; `here`: the copy on this Mac.
pub(crate) fn note_open_read(here: bool, pressed: Instant, read_ms: u64) {
    if let Ok(mut last) = LAST_READ.lock() {
        *last = Some(ReadNote { here, pressed, read_ms });
    }
}

/// One open's clock, from the press to the first page drawn. Logs once, as numbers: no name, no path.
struct OpenTimes {
    note: ReadNote,
    opened: Instant,
    loaded: Option<Instant>,
}

impl OpenTimes {
    /// The note the reader left (none: a new document, or a test's view, is not timed).
    fn take() -> Option<OpenTimes> {
        let note = LAST_READ.lock().ok()?.take()?;
        Some(OpenTimes {
            note,
            opened: Instant::now(),
            loaded: None,
        })
    }

    fn mark_loaded(&mut self) {
        self.loaded.get_or_insert_with(Instant::now);
    }

    /// The first page is drawn: the one line of this open.
    fn finish(self) {
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let loaded = self.loaded.unwrap_or(self.opened);
        let (total_ms, load_ms, first_page_ms) = (
            ms(self.note.pressed.elapsed()),
            ms(loaded.saturating_duration_since(self.opened)),
            ms(loaded.elapsed()),
        );
        // The product build has no tracing subscriber on stderr; the phases line (macos_xpc) uses eprintln, so this does too.
        eprintln!(
            "office open: total total_ms={total_ms} read_ms={} here={} load_ms={load_ms} first_page_ms={first_page_ms}",
            self.note.read_ms, self.note.here
        );
        tracing::info!(
            total_ms,
            read_ms = self.note.read_ms,
            here = self.note.here,
            load_ms,
            first_page_ms,
            "office open: total"
        );
    }
}

impl OfficeView {
    /// Start the renderer for `bytes` (moved in, never copied elsewhere). Returns at once. A `.ppt` starts nothing: its
    /// bytes are dropped (wiped) unread, and the view says there is no preview for this type.
    pub(crate) fn open(helper: &Path, kind: OfficeKind, bytes: Zeroizing<Vec<u8>>, wake: Wake) -> OfficeView {
        let host =
            doc_kind(kind).map(|doc| Box::new(Live::new(OfficeHost::open(helper, doc, bytes, wake))) as Box<dyn Host>);
        OfficeView::on(host, kind)
    }

    /// Start an editing session on `bytes` (moved in, never copied elsewhere). Returns at once.
    /// `scratch`: the session's sealed scratch, where the host keeps large working copies.
    pub(crate) fn open_edit(
        helper: &Path,
        kind: EditKind,
        bytes: Zeroizing<Vec<u8>>,
        wake: Wake,
        scratch: Option<ScratchStore>,
    ) -> OfficeView {
        let host = Box::new(Live::new(OfficeHost::open_edit_scratch(
            helper, kind, bytes, wake, scratch,
        ))) as Box<dyn Host>;
        let mut view = OfficeView::editing_on(host, kind);
        // The app's editing session has a window to draw the answer to a key once its pixels are in.
        view.set_hold(Some(HOLD_FOR_PIXELS));
        view.drafts_soon = true;
        view
    }

    /// Start a new document of `kind` from `template`. Returns at once.
    pub(crate) fn new_doc(
        helper: &Path,
        kind: EditKind,
        template: Template,
        wake: Wake,
        scratch: Option<ScratchStore>,
    ) -> OfficeView {
        let host = Box::new(Live::new(OfficeHost::new_doc_scratch(
            helper, kind, template, wake, scratch,
        ))) as Box<dyn Host>;
        let view = OfficeView::editing_on(host, kind);
        view.set_hold(Some(HOLD_FOR_PIXELS));
        view
    }

    /// An editing view over `host` (the app's through [`OfficeView::open_edit`]; the tests' fake).
    pub(crate) fn editing_on(host: Box<dyn Host>, kind: EditKind) -> OfficeView {
        let mut view = OfficeView::on(Some(host), view_kind(kind));
        view.editing = Some(kind);
        view
    }

    /// A view over `host` (the tests' fake; the app's through [`OfficeView::open`]). Its first body is the host's
    /// state now.
    pub(crate) fn on(host: Option<Box<dyn Host>>, kind: OfficeKind) -> OfficeView {
        let host = if doc_kind(kind).is_some() { host } else { None };
        let host_live = host.is_some();
        let mut view = OfficeView {
            host: RefCell::new(host),
            kind,
            kept: false,
            model: RefCell::new(Model {
                phase: Phase::State(ViewState::Opening),
                body: Body::OfficeState(StateBody::new(ViewState::Opening, false)),
                dirty: true,
                closing: None,
                sizes: Vec::new(),
                sheets: Vec::new(),
                more: 0,
                room: false,
                asked: Vec::new(),
                inflight: Vec::new(),
                names: cells::Names::default(),
            }),
            pictures: RefCell::new(Pictures::default()),
            cap: TEXTURE_CAP_BYTES,
            editing: None,
            edit_out: VecDeque::new(),
            saved: Vec::new(),
            failed: Vec::new(),
            copies: Vec::new(),
            edits: 0,
            typed: VecDeque::new(),
            tools: VecDeque::new(),
            tap: None,
            drafts_soon: false,
            offer: Cell::new(None),
            held: Some(0),
            wake: None,
            stats: Arc::default(),
            keys: VecDeque::new(),
            measures: Vec::new(),
            samples: Vec::new(),
            since: Vec::new(),
            lost: 0,
            since_edit: Vec::new(),
            since_pix: Vec::new(),
            asked_n: Cell::new(0),
            asked_px: Cell::new(0),
            counting: Cell::new(false),
            #[cfg(test)]
            asked_total: Cell::new((0, 0)),
            last_key: Cell::new(None),
            hold: Cell::new(None),
            #[cfg(test)]
            pause: Cell::new(STATS_PAUSE),
            open_times: if host_live { OpenTimes::take() } else { None },
        };
        let state = match view.host.get_mut() {
            Some(host) => host.state(),
            None => HostState::NoPreview(HostNoPreview::ThisType),
        };
        view.take_state(state);
        view
    }

    /// As `set_recovery`, for a session opened on the restored draft (no saved content id holds it).
    /// `after`: the save the draft was typed after, while its upload is not known to have landed.
    pub(crate) fn set_recovery_restored(
        &mut self,
        recovery: recovery::Recovery,
        file_id: &str,
        base: i64,
        after: Option<String>,
    ) {
        self.set_recovery(recovery, file_id, base);
        // The offer is answered with this session.
        self.offer.set(Some(false));
        if let Some(tap) = &mut self.tap {
            tap.based_on(base, after);
            // The flush stamps nothing either: the draft's ids mean nothing against a saved version.
            tap.not_clean();
        }
    }

    /// Item 7b: this document was held across a lock of the screen and the same lock opened. Its recovery blobs, and the
    /// door a lock seals through (shared with the editor's worker), are for the session now; nothing of the document
    /// is touched.
    pub(crate) fn rebind_session(&mut self, session: SessionGeneration) {
        if let Some(tap) = &self.tap {
            tap.rebind(session);
        }
    }

    /// Keep the snapshots this editing session hands over as `file_id`'s recovery blob (edited from version `base`).
    pub(crate) fn set_recovery(&mut self, recovery: recovery::Recovery, file_id: &str, base: i64) {
        // A lock seals the unsaved work through the same door, on the host's thread, before the session ends.
        let tap = recovery::Tap::new(recovery, file_id, base);
        if let Some(host) = self.host.get_mut() {
            host.set_flush_sink(tap.sink());
        }
        self.tap = Some(tap);
    }

    /// This PC was asked for an earlier draft of the file; `offered`: there is one, and the window offers it. Until it is
    /// answered (Restore opens another session, Discard is [`OfficeView::recovery_discarded`]) the document takes no
    /// change. Only the first look counts, as the editor starts: a later one finds this session's own draft.
    pub(crate) fn draft_looked_at(&self, offered: bool) {
        if self.offer.get().is_none() {
            self.offer.set(Some(offered));
        }
    }

    fn offer_waits(&self) -> bool {
        self.offer.get() == Some(true)
    }

    /// Discard was chosen: this session writes no draft until an edit is sent after it.
    pub(crate) fn recovery_discarded(&mut self) {
        self.offer.set(Some(false));
        if let Some(tap) = &mut self.tap {
            tap.discarded();
        }
    }

    /// What is unsaved here is sealed on this PC ([`Host::draft_sealed`]).
    pub(crate) fn draft_sealed(&self) -> bool {
        self.host.borrow().as_ref().is_some_and(|host| host.draft_sealed())
    }

    /// A sign-out counts this document as unsaved ([`Host::counts_unsaved`]). `as_saved`: the window's editor holds
    /// the saved content; an answer it did not take yet says otherwise.
    pub(crate) fn counts_unsaved(&mut self, as_saved: bool) -> bool {
        self.pump_edit();
        let as_saved = as_saved && self.edit_out.is_empty();
        self.host.get_mut().as_mut().is_some_and(|host| host.counts_unsaved(as_saved))
    }

    /// The window's wake for this session: rung when typing pauses and the words are due.
    pub(crate) fn set_wake(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }

    /// Keep the editor's answers from the window, for at most `hold`, while the pictures a key redrew come (the window asks
    /// [`OfficeView::held_for`] when to look again). The app's editing session sets it ([`HOLD_FOR_PIXELS`]).
    pub(crate) fn set_hold(&self, hold: Option<Duration>) {
        self.hold.set(hold);
    }

    /// How much longer the editor's answers are kept from the window: while a key's pictures are on their way and the
    /// oldest such key is younger than the hold. The window is woken then (`next_check`), so no answer waits longer.
    pub(crate) fn held_for(&self) -> Option<Duration> {
        let hold = self.hold.get()?;
        let oldest = self.measures.iter().map(|measure| measure.start).min()?;
        hold.checked_sub(oldest.elapsed()).filter(|left| !left.is_zero())
    }

    /// Queue an answer for the editor (the source's restore).
    pub(crate) fn push_answer(&mut self, answer: EditAnswer) {
        self.edit_out.push_back(answer);
    }

    /// The file is kept on this PC: the states offer "Open in another app…" (decision 2482 Q8).
    pub(crate) fn set_kept(&mut self, kept: bool) {
        self.kept = kept;
        if let Body::OfficeState(state) = &mut self.model.get_mut().body {
            state.kept = kept;
        }
    }

    /// The pixel cap ([`TEXTURE_CAP_BYTES`] unless a test sets a smaller one).
    #[cfg(test)]
    pub(crate) fn set_cap(&mut self, cap: u64) {
        self.cap = cap;
    }

    /// A new body when something changed (the state, the outline, the counts, cells, a picture that came).
    pub(crate) fn poll(&mut self) -> Option<Body> {
        let events = match self.host.get_mut() {
            Some(host) => host.poll(),
            None => Vec::new(),
        };
        let mut redraw = false;
        for event in events {
            match event {
                HostEvent::State => {
                    if let Some(state) = self.host.get_mut().as_ref().map(|host| host.state()) {
                        self.take_state(state);
                    }
                }
                HostEvent::Picture {
                    id,
                    w,
                    h,
                    rgba,
                    missing_content,
                } => redraw |= self.take_picture(id, w, h, rgba, missing_content),
                HostEvent::Outline(entries) => self.take_outline(entries),
                HostEvent::Stats { words } => {
                    let model = self.model.get_mut();
                    if let Body::Doc(doc) = &mut model.body {
                        doc.view.words = words;
                        model.dirty = true;
                    }
                }
                HostEvent::Cells { sheet, range, data } => self.take_cells(sheet, range, data),
            }
        }
        self.pump_edit();
        self.stats_if_due();
        self.end_turn();
        let held = self.held_for().is_some();
        let model = self.model.get_mut();
        if let Some(closing) = model.closing.take() {
            return Some(closing);
        }
        if held {
            // The answer to a key waits for its pixels: nothing is drawn yet, and what is to be drawn is kept for then.
            model.dirty |= redraw;
            return None;
        }
        (std::mem::take(&mut model.dirty) || redraw).then(|| model.body.clone())
    }

    /// The picture held for `which`, else asked once (and, meanwhile, the nearest held one of the same page).
    pub(crate) fn picture(&self, which: OfficePicture) -> Option<rune::Pixels> {
        let mut pictures = self.pictures.borrow_mut();
        let turn = pictures.turn;
        pictures.wanted.insert(which);
        // A stale picture stays up while its replacement is asked: never a blank between an edit and its pixels.
        let kept = pictures.held.get_mut(&which).map(|held| {
            held.wanted = turn;
            held.sought = turn;
            (held.pixels.clone(), held.stale)
        });
        if let Some((pixels, false)) = &kept {
            return Some(pixels.clone());
        }
        // The page held under the tiles, stale, while keys are being typed: it stays up, and is asked again when typing
        // pauses ([`OfficeView::refresh_backdrops`]), not for every key.
        if let Some((pixels, _)) = &kept
            && pictures.defers(&which)
            && self.typing()
        {
            return Some(pixels.clone());
        }
        if let Some(id) = pictures.asking.get(&which).copied() {
            if let Some(out) = pictures.out.get_mut(&id) {
                out.wanted = turn;
            }
        } else if !pictures.refused.contains(&which) {
            match self.ask(which) {
                Asked::Id(id) => {
                    pictures.out.insert(id, Out::new(which, turn));
                    pictures.asking.insert(which, id);
                }
                Asked::Refused => {
                    pictures.refused.insert(which);
                }
                Asked::NotNow => {}
            }
        }
        match kept {
            Some((pixels, _)) => Some(pixels),
            None => pictures.nearest(which),
        }
    }

    /// Ask the host for `which`.
    fn ask(&self, which: OfficePicture) -> Asked {
        let model = self.model.borrow();
        let mut host = self.host.borrow_mut();
        let Some(host) = host.as_mut() else {
            return Asked::NotNow;
        };
        let pages = matches!(model.phase, Phase::Pages(_));
        // The pixels a whole page of the document asks for at `scale`.
        let page_px = |page: u32, scale: f32| {
            model
                .sizes
                .get(page as usize)
                .and_then(|size| check::page_pixels(size, scale))
                .map_or(0, |(w, h)| u64::from(w) * u64::from(h))
        };
        let (id, px) = match which {
            _ if !pages && !matches!(which, OfficePicture::Anchor { .. }) => return Asked::NotNow,
            OfficePicture::Page { page, zoom_pct, dpi } => {
                let scale = scale_of(zoom_pct, dpi);
                (host.request_page(page, scale, None), page_px(page, scale))
            }
            OfficePicture::Backdrop { page, dpi } => {
                let scale = scale_of(BACKDROP_ZOOM_PCT, dpi);
                (host.request_page(page, scale, None), page_px(page, scale))
            }
            OfficePicture::Tile {
                page,
                zoom_pct,
                dpi,
                col,
                row,
            } => {
                let scale = scale_of(zoom_pct, dpi);
                match model
                    .sizes
                    .get(page as usize)
                    .and_then(|size| tile_region(size, scale, col, row))
                {
                    Some(region) => (
                        host.request_page(page, scale, Some(region)),
                        u64::from(region.w) * u64::from(region.h),
                    ),
                    None => (None, 0),
                }
            }
            OfficePicture::Thumb { slide, dpi } => match model.sizes.get(slide as usize) {
                Some(size) if size.w_pt > 0.0 => {
                    let scale = thumb_scale(dpi, size.w_pt);
                    (host.request_page(slide, scale, None), page_px(slide, scale))
                }
                _ => (None, 0),
            },
            OfficePicture::Anchor { .. } if !matches!(model.phase, Phase::Sheets(_)) => return Asked::NotNow,
            OfficePicture::Anchor {
                sheet,
                anchor,
                zoom_pct,
                dpi,
            } => (host.request_anchor(sheet, anchor, scale_of(zoom_pct, dpi)), 0),
        };
        if id.is_some() {
            self.count_ask(px);
        }
        id.map_or(Asked::Refused, Asked::Id)
    }

    /// An ask went to the host for a key's redraw: the work the typing line reports per key. Asks the window makes
    /// for its own reasons (an opening, a scroll) are not a key's.
    fn count_ask(&self, px: u64) {
        if self.counting.get() {
            self.asked_n.set(self.asked_n.get().saturating_add(1));
            self.asked_px.set(self.asked_px.get().saturating_add(px));
            #[cfg(test)]
            self.asked_total.set({
                let (n, total) = self.asked_total.get();
                (n + 1, total + px)
            });
        }
    }

    /// The view shows these cells of `sheet`: asked (on the block grid, cut to `office_host::MAX_ASKED_CELLS`) unless
    /// already asked. Another sheet than the one held: its cells replace the held ones.
    pub(crate) fn wants_cells(&self, sheet: u32, first_row: u32, first_col: u32, rows: u32, cols: u32) {
        let mut model = self.model.borrow_mut();
        if !matches!(model.phase, Phase::Sheets(_)) {
            return;
        }
        let held = match &model.body {
            Body::Sheet(view) => view.sheet,
            _ => return,
        };
        if held != sheet && !model.switch_sheet(sheet) {
            return;
        }
        let Some(range) = model.block(first_row, first_col, rows, cols) else {
            return;
        };
        if model.asked.iter().any(|asked| covers(asked, &range)) {
            return;
        }
        if let Some(host) = self.host.borrow_mut().as_mut()
            && host.request_cells(sheet, range)
        {
            model.expect(sheet, range);
            model.remember(range);
        }
    }

    /// Try again after the renderer stopped (once per open: the host's rule). `false`: not possible now.
    pub(crate) fn retry(&mut self) -> bool {
        let Some(host) = self.host.get_mut() else {
            return false;
        };
        if !host.retry() {
            return false;
        }
        self.forget();
        let model = self.model.get_mut();
        model.phase = Phase::State(ViewState::Opening);
        let mut body = StateBody::new(ViewState::Opening, self.kept);
        body.tries = 1;
        model.body = Body::OfficeState(body);
        model.dirty = true;
        true
    }

    /// End the renderer and drop every picture and the text the body holds.
    pub(crate) fn close(&mut self, why: CloseWhy) {
        crate::office_log::typing_closed(&mut self.samples);
        self.typing_line();
        if let Some(tap) = &mut self.tap {
            tap.closing();
        }
        self.samples.clear();
        self.since_edit.clear();
        self.since_pix.clear();
        self.keys.clear();
        self.measures.clear();
        self.stats.lock().unwrap_or_else(std::sync::PoisonError::into_inner).at = None;
        if let Some(host) = self.host.get_mut() {
            host.close(why);
        }
        self.forget();
        let model = self.model.get_mut();
        model.phase = Phase::Closed;
        model.dirty = false;
    }

    // -----------------------------------------------------------------------------------------------------------
    // The editor (an editing session only)
    // -----------------------------------------------------------------------------------------------------------
    // The window reaches these through `ViewerSource` (`edit.rs`) once the editor's UI is wired.

    /// An editing session whose document is open (the renderer answered with its pages or sheets).
    pub(crate) fn can_edit(&self) -> bool {
        self.editing.is_some()
            && matches!(self.model.borrow().phase, Phase::Pages(_) | Phase::Sheets(_))
            && self.guarded().is_empty()
    }

    /// What the editor's guard said editing would drop: the document is open read-only in the viewer. Empty: not
    /// guarded (or no renderer).
    pub(crate) fn guarded(&self) -> Vec<beebeeb_office_protocol::office::DroppedPart> {
        self.host
            .borrow()
            .as_ref()
            .map(|host| host.guarded())
            .unwrap_or_default()
    }

    /// The renderer ended or failed (not opening, not open): nothing more comes of it.
    pub(crate) fn ended(&self) -> bool {
        !matches!(
            self.model.borrow().phase,
            Phase::Pages(_) | Phase::Sheets(_) | Phase::State(ViewState::Opening)
        )
    }

    /// The body as it is now (a save's answer carries it: the document stays as it is on screen).
    pub(crate) fn body_now(&self) -> Body {
        self.model.borrow().body.clone()
    }

    pub(crate) fn edit(&mut self, op: EditOp) -> bool {
        // An edit ends no ask and drops no picture: the `Edited` that answers it names what it redrew, and only those
        // are cancelled and asked again ([`OfficeView::apply_edited`]). Cells in flight are older still.
        let change = office_host::can_change(&op);
        if !self.can_edit() || (change && self.offer_waits()) {
            return false;
        }
        let Some(host) = self.host.get_mut().as_mut() else {
            return false;
        };
        // The answer never says a sheet's new name: the model keeps it.
        let renamed = match &op {
            EditOp::RenameSheet { sheet, name } => Some((*sheet, name.clone())),
            _ => None,
        };
        let typed = match &op {
            EditOp::SetCell { sheet, row, col, text } => Some(cell_editor::Refused {
                sheet: *sheet,
                cell: sheets::Cell { row: *row, col: *col },
                words: Zeroizing::new(text.clone()),
            }),
            _ => None,
        };
        let tool = is_a_tool(&op);
        let sent = slide_edit::sending().filter(|_| slide_edit::is_slide_change(&op));
        let Some(request) = host.edit(op) else {
            return false;
        };
        if tool {
            if self.tools.len() >= TYPED_KEPT {
                self.tools.pop_front();
            }
            self.tools.push_back((request, sent));
        }
        if let Some((sheet, name)) = renamed {
            self.model.get_mut().rename(request, sheet, name);
        }
        if let Some(typed) = typed {
            if self.typed.len() >= TYPED_KEPT {
                self.typed.pop_front();
            }
            self.typed.push_back((request, typed));
        }
        self.model.get_mut().stale_inflight();
        let now = Instant::now();
        self.last_key.set(Some(now));
        // A sheet's key redraws cells, no pictures to time.
        if !matches!(self.kind, OfficeKind::Xlsx | OfficeKind::Xls) && self.keys.len() < 256 {
            self.keys.push_back(now);
        }
        if change {
            self.edit_sent();
        }
        true
    }

    /// An edit or an image went to the editor: what it changes is the person's own to keep, so a session whose draft
    /// was discarded writes drafts again ([`recovery::Tap::edit_sent`]).
    fn edit_sent(&mut self) {
        self.edits += 1;
        if let Some(tap) = &mut self.tap {
            tap.edit_sent();
        }
    }

    /// How many edits and images went to the editor.
    pub(crate) fn edits(&self) -> u64 {
        self.edits
    }

    /// A key was typed within [`STATS_PAUSE`]: the page held under the tiles waits for the pause to be redrawn.
    fn typing(&self) -> bool {
        #[cfg(test)]
        let pause = self.pause.get();
        #[cfg(not(test))]
        let pause = STATS_PAUSE;
        self.last_key.get().is_some_and(|at| at.elapsed() < pause)
    }

    /// Test: typing counts as going on for `pause` after each key (long, so that a loaded machine's stall between two keys
    /// of a test is not a pause).
    #[cfg(test)]
    pub(crate) fn set_pause(&self, pause: Duration) {
        self.pause.set(pause);
    }

    /// Test: redraw as a key did before fa2-typing, or as it does now ([`Pictures::legacy`]).
    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_legacy_redraw(&mut self, on: bool) {
        self.pictures.get_mut().legacy = on;
    }

    /// A click, or a drag that extends the selection: it changes no pixel, so what is on its way for the window stays on
    /// its way.
    pub(crate) fn hit(&mut self, page: u32, x_pt: f32, y_pt: f32, mode: HitMode) -> bool {
        if !self.can_edit() {
            return false;
        }
        let host = self.host.get_mut().as_mut();
        host.and_then(|host| host.hit(page, x_pt, y_pt, mode)).is_some()
    }

    pub(crate) fn insert_image(&mut self, bytes: Zeroizing<Vec<u8>>, png: bool) -> bool {
        if !self.can_edit() || self.offer_waits() {
            return false;
        }
        let host = self.host.get_mut().as_mut();
        if host.and_then(|host| host.insert_image(bytes, png)).is_none() {
            return false;
        }
        self.model.get_mut().stale_inflight();
        self.edit_sent();
        true
    }

    pub(crate) fn copy(&mut self) -> bool {
        if !self.can_edit() {
            return false;
        }
        let Some(id) = self.host.get_mut().as_mut().and_then(|host| host.copy()) else {
            return false;
        };
        self.copies.push(id);
        true
    }

    pub(crate) fn layouts(&mut self) -> bool {
        self.can_edit() && self.host.get_mut().as_mut().and_then(|host| host.layouts()).is_some()
    }

    /// Ask for the document's bytes. The request's number: [`OfficeView::save_wait`] says how it stands.
    pub(crate) fn save(&mut self, purpose: Purpose) -> Option<u64> {
        if !self.can_edit() {
            return None;
        }
        self.host.get_mut().as_mut()?.save_bytes(purpose)
    }

    /// How the save asked as `request` stands. Bytes handed over for another request are dropped (wiped).
    pub(crate) fn save_wait(&mut self, request: u64) -> SaveWait {
        self.pump_edit();
        if let Some(at) = self.saved.iter().position(|saved| saved.id == request) {
            // The draft stays: only the server's answer ([`OfficeView::save_answered`]) says the save holds it.
            let saved = self.saved.remove(at);
            return SaveWait::Done(saved.bytes, saved.revision, saved.content);
        }
        if let Some(at) = self.failed.iter().position(|id| *id == request) {
            self.failed.remove(at);
            return SaveWait::Failed;
        }
        match self.model.get_mut().phase {
            Phase::Pages(_) | Phase::Sheets(_) => SaveWait::Waiting,
            _ => SaveWait::Failed,
        }
    }

    /// The server answered the save of content id `content` (the bytes [`OfficeView::save_wait`] handed over).
    /// Landed: that is the saved document, a draft equal to it goes. Queued: saved here, the draft stays until the
    /// upload lands. Not landed: the edits are unsaved again; the worker counts them again (a lock seals them) and a
    /// fresh snapshot is asked, so the draft holds what the save would have.
    pub(crate) fn save_answered(&mut self, content: u64, answer: SaveAnswer) {
        match answer {
            SaveAnswer::Landed => {
                if let Some(tap) = &mut self.tap {
                    tap.saved(content);
                }
            }
            SaveAnswer::Queued => {
                if let Some(tap) = &mut self.tap {
                    tap.queued(content);
                }
            }
            SaveAnswer::NotLanded => {
                let can_edit = self.can_edit();
                if let Some(host) = self.host.get_mut() {
                    host.save_not_landed();
                    if can_edit && self.tap.is_some() {
                        let _ = host.save_bytes(Purpose::Snapshot);
                    }
                }
            }
        }
    }

    /// What is typed goes on from version `base`, and from the save `after` while its upload is not known to have landed
    /// ([`recovery::Tap::based_on`]). Typed past the last save: a fresh snapshot is asked, so the draft on this PC names
    /// them too.
    pub(crate) fn went_on_from(&mut self, base: i64, after: Option<String>) {
        let Some(tap) = &mut self.tap else {
            return;
        };
        if !(tap.based_on(base, after) && tap.typed_on()) || self.offer_waits() || !self.can_edit() {
            return;
        }
        if let Some(host) = self.host.get_mut() {
            let _ = host.save_bytes(Purpose::Snapshot);
        }
    }

    /// A save that was stored here became no version: what it holds is unsaved again. Not while an earlier draft is
    /// offered: that is the one draft this PC keeps of the file.
    pub(crate) fn save_undone(&mut self) {
        if self.offer_waits() {
            return;
        }
        if let Some(tap) = &mut self.tap {
            tap.not_clean();
        }
        // No content is the saved one any more: the id says nothing here.
        self.save_answered(0, SaveAnswer::NotLanded);
    }

    /// The editor's next answer, if any arrived (and none is being kept for the pixels of its key: [`OfficeView::held_for`]).
    pub(crate) fn next_answer(&mut self) -> Option<EditAnswer> {
        self.pump_edit();
        if self.held_for().is_some() {
            return None;
        }
        self.edit_out.pop_front()
    }

    /// Move what the editing session answered into the view: an `Edited` first changes what the view holds, then it
    /// is handed on.
    fn pump_edit(&mut self) {
        let events = match self.host.get_mut() {
            Some(host) if self.editing.is_some() => host.poll_edit(),
            _ => return,
        };
        for event in events {
            match event {
                HostEdit::Edited(edited) => {
                    if let Some(tap) = &mut self.tap {
                        tap.edited(edited.content);
                    }
                    self.apply_edited(&edited);
                    self.edit_out.push_back(EditAnswer::Edited(*edited));
                }
                HostEdit::Clip { text, html } => {
                    // Answers come in the order asked: this one is the oldest copy's.
                    if !self.copies.is_empty() {
                        self.copies.remove(0);
                    }
                    self.edit_out.push_back(EditAnswer::Clip { text, html });
                }
                HostEdit::Layouts(names) => self.edit_out.push_back(EditAnswer::Layouts(names)),
                // A snapshot (the host's own timer) is kept as the file's recovery blob and never reaches a save.
                HostEdit::Saved {
                    purpose: Purpose::Snapshot,
                    content,
                    bytes,
                    ..
                } => {
                    self.held = Some(content);
                    if let Some(tap) = &mut self.tap {
                        if self.drafts_soon {
                            tap.keep_soon(bytes);
                        } else {
                            tap.keep(&bytes);
                        }
                    }
                }
                HostEdit::Saved {
                    id,
                    revision,
                    content,
                    bytes,
                    ..
                } => {
                    self.held = Some(content);
                    self.saved.push(SavedBytes {
                        id,
                        revision,
                        content,
                        bytes,
                    });
                }
                // A copy the helper could not answer at all is said, and so is a tool it did not do; any other
                // refusal waits for who asked it.
                HostEdit::Failed { id, too_large } => match self.copies.iter().position(|copy| *copy == id) {
                    Some(at) => {
                        self.copies.remove(at);
                        if too_large {
                            self.edit_out.push_back(EditAnswer::CopyTooLarge);
                        }
                    }
                    None => {
                        self.model.get_mut().not_renamed(id);
                        if let Some(at) = self.tools.iter().position(|(tool, _)| *tool == id) {
                            if let Some((_, Some(sent))) = self.tools.remove(at) {
                                let count = self.slides_without(&sent, at);
                                slide_edit::refused(sent, count);
                            }
                            self.edit_out.push_back(EditAnswer::NotDone);
                        } else if let Some(at) = self.typed.iter().position(|(sent, _)| *sent == id) {
                            cell_editor::set_refused(self.typed.remove(at).map(|(_, words)| words));
                        } else {
                            self.failed.push(id);
                        }
                    }
                },
                // The restarted helper's content ids start again at 0 on what it reopened.
                HostEdit::Restored { at } => {
                    let content = self.held.replace(0);
                    if let Some(tap) = &mut self.tap {
                        // The flush stamps nothing from here: the restarted ids mean nothing against a saved version.
                        tap.helper_restarted();
                    }
                    self.edit_out.push_back(EditAnswer::Restored { at, content });
                }
                HostEdit::ReadOnly => self.edit_out.push_back(EditAnswer::Stopped),
            }
        }
    }

    /// What an `Edited` names is not the document any more: the pictures of the pages it redraws (all of them when it
    /// says everything, or the pages or slides changed) stay on screen, stale, until the new ones come, and the blocks
    /// of cells it changed are asked again. What is asked next is of this revision or a later one, and a re-asked block
    /// replaces the old block whole.
    fn apply_edited(&mut self, edited: &Edited) {
        let kind = self.kind;
        let everything = matches!(edited.dirty, Dirty::All) || edited.pages.is_some() || edited.slides.is_some();
        let pictures = self.pictures.get_mut();
        pictures.revision = pictures.revision.max(edited.revision);
        // The new pages first: what is asked again below is asked at their sizes.
        if let Some(opened) = &edited.pages {
            self.resize(opened.pages, opened.sizes.clone());
        } else if let Some(count) = edited.slides {
            self.recount_deck(count);
            slide_edit::helper_count(count);
        }
        match kind {
            OfficeKind::Xlsx | OfficeKind::Xls => {
                let all = matches!(edited.dirty, Dirty::All);
                let sheets: HashSet<u32> = edited.cells.iter().map(|(sheet, _)| *sheet).collect();
                self.stale_until_drawn(
                    |key| matches!(key, OfficePicture::Anchor { sheet, .. } if all || sheets.contains(sheet)),
                );
                self.model.get_mut().edited_cells(&edited.cells);
                self.model.get_mut().names_at(edited.content);
            }
            OfficeKind::Docx => self.stale_pictures(edited, everything),
            _ => {
                let slides: HashSet<u32> = match &edited.dirty {
                    Dirty::Rects(rects) => rects.iter().map(|rect| rect.page).collect(),
                    Dirty::All => HashSet::new(),
                };
                if !everything && slides.len() <= 1 {
                    // A key typed on a slide: it stays up until its new picture comes.
                    self.stale_pictures(edited, false);
                } else {
                    // Slides came, went or moved: the picture held for the stage may be another slide's, so it goes.
                    // The strip's thumbnails stay until theirs come.
                    self.keys.pop_front();
                    self.pictures
                        .get_mut()
                        .drop_where(|key| !matches!(key, OfficePicture::Thumb { .. }));
                    self.stale_until_drawn(|key| match key {
                        OfficePicture::Page { page, .. } | OfficePicture::Thumb { slide: page, .. } => {
                            everything || slides.contains(page)
                        }
                        _ => false,
                    });
                }
            }
        }
        self.model.get_mut().dirty = true;
        // The words and the outline of a document are read again (what is drawn is of the revision it claims).
        if kind == OfficeKind::Docx {
            let regrown = edited.pages.is_some() || matches!(edited.dirty, Dirty::All);
            self.stats_later();
            if regrown && let Some(host) = self.host.get_mut() {
                host.request_outline();
            }
        }
    }

    /// The held pictures `hit` names stay on screen, marked stale, and the window's next draw asks them again; an ask on
    /// its way for one ends.
    fn stale_until_drawn(&mut self, hit: impl Fn(&OfficePicture) -> bool) {
        let stale = self.pictures.get_mut().stale_where(hit, |_| None);
        if let Some(host) = self.host.get_mut() {
            for id in stale.ended {
                host.cancel(id);
            }
        }
    }

    /// A document's `Edited`: what its dirty rects hit stays on screen, marked stale, and is asked again when the window
    /// wants it; an ask on its way for it ends; a tile no rect hits is left alone.
    fn stale_pictures(&mut self, edited: &Edited, everything: bool) {
        let scales = |key: &OfficePicture| match *key {
            OfficePicture::Tile {
                zoom_pct,
                dpi,
                col,
                row,
                page,
            } => Some((page, scale_of(zoom_pct, dpi), col, row)),
            _ => None,
        };
        let sizes = self.model.get_mut().sizes.clone();
        let rects: Vec<_> = match &edited.dirty {
            Dirty::Rects(rects) => rects.clone(),
            Dirty::All => Vec::new(),
        };
        let hit = |key: &OfficePicture| match *key {
            OfficePicture::Page { page, .. }
            | OfficePicture::Backdrop { page, .. }
            | OfficePicture::Thumb { slide: page, .. } => everything || rects.iter().any(|rect| rect.page == page),
            OfficePicture::Tile { .. } => {
                let Some((page, scale, col, row)) = scales(key) else {
                    return false;
                };
                if everything {
                    return true;
                }
                let Some(region) = sizes
                    .get(page as usize)
                    .and_then(|size| tile_region(size, scale, col, row))
                else {
                    return true;
                };
                rects.iter().filter(|rect| rect.page == page).any(|rect| {
                    let [x0, y0, x1, y1] = dirty_box(&rect.rect, scale);
                    x0 < (region.x + region.w) as f32
                        && x1 > region.x as f32
                        && y0 < (region.y + region.h) as f32
                        && y1 > region.y as f32
                })
            }
            OfficePicture::Anchor { .. } => false,
        };
        // The rows of a held tile that the edit changed, when they are a small part of it: those alone are asked.
        let patch_of = |key: &OfficePicture| -> Option<Rect> {
            if everything {
                return None;
            }
            let (page, scale, col, row) = scales(key)?;
            let region = sizes
                .get(page as usize)
                .and_then(|size| tile_region(size, scale, col, row))?;
            let mut bounds: Option<[f32; 4]> = None;
            for rect in rects.iter().filter(|rect| rect.page == page) {
                let b = dirty_box(&rect.rect, scale);
                bounds = Some(match bounds {
                    None => b,
                    Some(a) => [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])],
                });
            }
            let [bx0, by0, bx1, by1] = bounds?;
            let (x0, y0) = (bx0.max(region.x as f32), by0.max(region.y as f32));
            let (x1, y1) = (
                bx1.min((region.x + region.w) as f32),
                by1.min((region.y + region.h) as f32),
            );
            if x1 <= x0 || y1 <= y0 {
                return None;
            }
            let rows = Rect {
                x: x0 as u32 - region.x,
                y: y0 as u32 - region.y,
                w: (x1 - x0) as u32,
                h: (y1 - y0) as u32,
            };
            (rows.h * 8 <= region.h * PATCH_AT_MOST_EIGHTHS).then_some(rows)
        };
        let stale = self.pictures.get_mut().stale_where(hit, patch_of);
        if let Some(host) = self.host.get_mut() {
            for id in stale.ended {
                host.cancel(id);
            }
        }
        // Ask the redrawn pictures now, in this turn, not at the next draw: one wake and one frame fewer between the
        // helper's answer and its render (the window draws what is held, stale, meanwhile).
        // A key waits only for pictures that are on their way: one the host will not draw never lands.
        self.counting.set(true);
        let mut waiting = stale.waiting;
        // Tiles that were as the document showed them are redrawn by the rows the key changed, not whole: one request
        // for the rows across all of them (a request costs the helper and this process more than the pixels of a few
        // rows do). Tiles the host will not take the rows for are asked whole below.
        let (patched, refused) = self.ask_patches(stale.patches);
        waiting.extend(refused);
        // The renderer draws in the order it is asked: where the caret is first, a page before the strip's thumbnails.
        let caret = edited.caret.as_ref().map(|at| (at.page, at.rect.y));
        let mut order: Vec<OfficePicture> = waiting.iter().copied().collect();
        order.sort_by_key(|key| from_caret(key, caret));
        let mut unasked = Vec::new();
        for key in &order {
            let pictures = self.pictures.get_mut();
            if pictures.asking.contains_key(key) {
                continue;
            }
            if pictures.refused.contains(key) {
                unasked.push(*key);
                continue;
            }
            let turn = pictures.turn;
            if let Asked::Id(id) = self.ask(*key) {
                let pictures = self.pictures.get_mut();
                pictures.out.insert(id, Out::new(*key, turn));
                pictures.asking.insert(*key, id);
            } else {
                unasked.push(*key);
            }
        }
        self.counting.set(false);
        for key in &unasked {
            waiting.remove(key);
        }
        waiting.extend(patched);
        // A key waits for the slide it was typed on, not for its thumbnail in the strip.
        waiting.retain(|key| !matches!(key, OfficePicture::Thumb { .. }));
        // The key's time runs to the last of those on screen; a key typed over a not yet drawn one takes its place.
        let start = self.keys.pop_front().unwrap_or_else(Instant::now);
        let edited_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut carried = Vec::new();
        for older in &mut self.measures {
            older.waiting.retain(|key| !waiting.contains(key));
        }
        self.measures.retain_mut(|older| {
            let keep = !older.waiting.is_empty();
            if !keep {
                carried.push((older.start, older.edited_ms));
                carried.append(&mut older.carried);
            }
            keep
        });
        if waiting.is_empty() {
            for (start, edited_ms) in carried {
                self.record(start, edited_ms);
            }
            self.record(start, edited_ms);
        } else {
            self.measures.push(Measure {
                start,
                edited_ms,
                carried,
                waiting,
            });
        }
    }

    /// Ask the helper for the rows `patches` name (`(x, y, w, h)` in the tile's own pixels) of the held tiles they are
    /// for, to be painted over the copies this view keeps: one request for each page at each scale, for all the tiles of
    /// it. Returns the tiles whose rows are on their way, and those the host would not take the rows of (asked whole by
    /// the caller).
    fn ask_patches(&mut self, patches: Vec<(OfficePicture, Rect)>) -> (Vec<OfficePicture>, Vec<OfficePicture>) {
        type Group = ((u32, u16, u16), Vec<(OfficePicture, Rect)>);
        let mut groups: Vec<Group> = Vec::new();
        for (key, rows) in patches {
            let OfficePicture::Tile {
                page, zoom_pct, dpi, ..
            } = key
            else {
                continue;
            };
            match groups.iter_mut().find(|(group, _)| *group == (page, zoom_pct, dpi)) {
                Some((_, members)) => members.push((key, rows)),
                None => groups.push(((page, zoom_pct, dpi), vec![(key, rows)])),
            }
        }
        let (mut patched, mut refused) = (Vec::new(), Vec::new());
        for ((page, zoom_pct, dpi), members) in groups {
            let keys: Vec<OfficePicture> = members.iter().map(|(key, _)| *key).collect();
            if self.ask_patch_group(page, scale_of(zoom_pct, dpi), members) {
                patched.extend(keys);
            } else {
                refused.extend(keys);
            }
        }
        (patched, refused)
    }

    /// One request for the rows of `members` (tiles of page `page` at `scale`, each with its rows in its own pixels): the
    /// rectangle that holds them all. `false`: not asked.
    fn ask_patch_group(&mut self, page: u32, scale: f32, members: Vec<(OfficePicture, Rect)>) -> bool {
        let turn = self.pictures.get_mut().turn;
        let Some(size) = self.model.get_mut().sizes.get(page as usize).copied() else {
            return false;
        };
        let (mut left, mut top, mut right, mut bottom) = (u32::MAX, u32::MAX, 0u32, 0u32);
        let mut tiles = Vec::with_capacity(members.len());
        for (key, rows) in members {
            let OfficePicture::Tile { col, row, .. } = key else {
                return false;
            };
            let Some(tile) = tile_region(&size, scale, col, row) else {
                return false;
            };
            let (x, y) = (tile.x + rows.x, tile.y + rows.y);
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + rows.w);
            bottom = bottom.max(y + rows.h);
            tiles.push(PatchTile {
                key,
                at: (tile.x, tile.y),
                rows,
            });
        }
        let Some(first) = tiles.first().map(|tile| tile.key) else {
            return false;
        };
        let region = Rect {
            x: left,
            y: top,
            w: right - left,
            h: bottom - top,
        };
        let Some(id) = self
            .host
            .get_mut()
            .as_mut()
            .and_then(|host| host.request_page(page, scale, Some(region)))
        else {
            return false;
        };
        self.count_ask(u64::from(region.w) * u64::from(region.h));
        let pictures = self.pictures.get_mut();
        for tile in &tiles {
            pictures.asking.insert(tile.key, id);
        }
        let mut out = Out::new(first, turn);
        out.patch = Some(Patch { region, tiles });
        pictures.out.insert(id, out);
        true
    }

    /// Typing paused: the pages held under the tiles that keys left stale, and that the window still wants, are asked
    /// again (one whole page each, once, not one per key).
    fn refresh_backdrops(&mut self) {
        let pictures = self.pictures.get_mut();
        let turn = pictures.turn;
        let stale: Vec<OfficePicture> = pictures
            .held
            .iter()
            .filter(|(key, held)| {
                is_backdrop(key)
                    && held.stale
                    && held.sought.saturating_add(2) >= turn
                    && !pictures.asking.contains_key(*key)
            })
            .map(|(key, _)| *key)
            .collect();
        for key in stale {
            if let Asked::Id(id) = self.ask(key) {
                let pictures = self.pictures.get_mut();
                pictures.out.insert(id, Out::new(key, turn));
                pictures.asking.insert(key, id);
            }
        }
    }

    /// A picture of `key` is held: the keys waiting for it may be on screen now.
    fn drawn(&mut self, key: OfficePicture) {
        let mut done = Vec::new();
        for measure in &mut self.measures {
            measure.waiting.remove(&key);
            if measure.waiting.is_empty() {
                done.push((measure.start, measure.edited_ms));
                done.append(&mut measure.carried);
            }
        }
        self.measures.retain(|measure| !measure.waiting.is_empty());
        for (start, edited_ms) in done {
            self.record(start, edited_ms);
        }
    }

    fn record(&mut self, start: Instant, edited_ms: u64) {
        let ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        if self.samples.len() < 10_000 {
            self.samples.push(ms);
        }
        if self.since.len() < 10_000 {
            self.since.push(ms);
            self.since_edit.push(edited_ms.min(ms));
            self.since_pix.push(ms.saturating_sub(edited_ms));
        }
        crate::office_log::typing_key(ms, edited_ms);
    }

    /// The words are asked once typing pauses: this edit moves the due time, and a timer rings the window then.
    fn stats_later(&mut self) {
        let mut due = self.stats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        due.at = Some(Instant::now() + STATS_PAUSE);
        let Some(wake) = self.wake.clone() else {
            return;
        };
        if due.armed {
            return;
        }
        due.armed = true;
        let shared = self.stats.clone();
        let spawned = std::thread::Builder::new().name("office-stats".into()).spawn(move || {
            loop {
                let wait = {
                    let mut due = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    match due.at {
                        Some(at) if at > Instant::now() => at - Instant::now(),
                        Some(_) => {
                            due.armed = false;
                            break;
                        }
                        None => {
                            due.armed = false;
                            return;
                        }
                    }
                };
                std::thread::sleep(wait);
            }
            wake();
        });
        if spawned.is_err() {
            due.armed = false;
        }
    }

    /// Typing paused: ask for the words and the headings once.
    fn stats_if_due(&mut self) {
        let due = {
            let mut due = self.stats.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match due.at {
                Some(at) if at <= Instant::now() => due.at.take().is_some(),
                _ => false,
            }
        };
        if due && let Some(host) = self.host.get_mut() {
            host.request_stats();
            // A heading typed on a page that was there already is in the outline too.
            host.request_outline();
        }
        if due {
            self.typing_line();
            // Typing paused: the pages held under the tiles that the keys left stale are redrawn now, once.
            self.refresh_backdrops();
        }
    }

    /// The typing line on stderr for the keys since the last one; a key still waiting [`LOST_AFTER`] after its edit
    /// is lost.
    fn typing_line(&mut self) {
        let mut lost = 0;
        self.measures.retain_mut(|measure| {
            let late = measure.start.elapsed() >= LOST_AFTER;
            if late {
                lost += 1 + measure.carried.len() as u64;
            }
            !late
        });
        self.lost += lost;
        let work = crate::office_log::TypingWork {
            edit: &mut self.since_edit,
            pix: &mut self.since_pix,
            asks: self.asked_n.take(),
            px: self.asked_px.take(),
        };
        crate::office_log::typing_stderr(&mut self.since, self.lost, work);
        self.since.clear();
        self.since_edit.clear();
        self.since_pix.clear();
        self.lost = 0;
    }

    /// The host's pages changed under an editing session (the count or a size): the held body is updated in place
    /// (its page, zoom and outline stay), never rebuilt. `None`: handled. `Some`: not that case.
    fn resize_in_place(&mut self, state: HostState) -> Option<HostState> {
        let paged = matches!(self.kind, OfficeKind::Docx | OfficeKind::Pptx);
        match state {
            HostState::Pages { pages, sizes } if self.editing.is_some() && paged => {
                let model = self.model.get_mut();
                if !matches!(model.phase, Phase::Pages(_)) {
                    return Some(HostState::Pages { pages, sizes });
                }
                if model.sizes != sizes || model.phase != Phase::Pages(pages) {
                    self.resize(pages, sizes);
                }
                None
            }
            state => Some(state),
        }
    }

    /// `pages` pages of `sizes`: the body's counts and sizes. The pictures of a page that is gone, or has another size
    /// now, go with it; the others stay on screen, stale, until they are drawn again. A deck's slide on the stage goes
    /// too: with a slide more or less, its place may be another slide's.
    fn resize(&mut self, pages: u32, sizes: Vec<PageSize>) {
        let model = self.model.get_mut();
        if model.phase == Phase::Pages(pages) && model.sizes == sizes {
            return;
        }
        let deck = self.kind == OfficeKind::Pptx;
        let stays = |key: &OfficePicture| {
            let page = match *key {
                OfficePicture::Thumb { slide, .. } => slide,
                OfficePicture::Page { page, .. }
                | OfficePicture::Backdrop { page, .. }
                | OfficePicture::Tile { page, .. }
                    if !deck =>
                {
                    page
                }
                _ => return false,
            };
            let at = page as usize;
            sizes.get(at).is_some_and(|size| model.sizes.get(at) == Some(size))
        };
        let asked: Vec<u64> = {
            let pictures = self.pictures.get_mut();
            pictures.held.retain(|key, held| {
                held.stale = true;
                stays(key)
            });
            pictures.refused.clear();
            pictures.asking.clear();
            pictures.out.drain().map(|(id, _)| id).collect()
        };
        if let Some(host) = self.host.get_mut() {
            for id in asked {
                host.cancel(id);
            }
        }
        let model = self.model.get_mut();
        model.phase = Phase::Pages(pages);
        match &mut model.body {
            Body::Doc(doc) => {
                doc.view.pages = pages;
                doc.view.page_sizes_pt = sizes.iter().map(|size| (size.w_pt, size.h_pt)).collect();
                doc.page = doc.page.clamp(1, pages.max(1));
            }
            Body::Deck(deck) => {
                set_deck_count(deck, pages);
                deck.view.page_pt = deck_page_pt(&sizes).unwrap_or(deck.view.page_pt);
            }
            _ => {}
        }
        model.sizes = sizes;
        model.dirty = true;
    }

    /// How many slides the deck has without the refused change `sent`, which was pressed before the tools from `later` on:
    /// the editor's own count, and the slide changes among those tools, which are answered after it.
    fn slides_without(&self, sent: &slide_edit::Sent, later: usize) -> u32 {
        let known = match &self.model.borrow().body {
            Body::Deck(deck) => deck.view.count,
            _ => sent.count,
        };
        let waiting = self.tools.iter().skip(later).filter_map(|(_, sent)| sent.as_ref());
        waiting.fold(known, |count, sent| count.saturating_add_signed(sent.delta)).max(1)
    }

    fn recount_deck(&mut self, count: u32) {
        let model = self.model.get_mut();
        if let Body::Deck(deck) = &mut model.body {
            set_deck_count(deck, count);
            model.dirty = true;
        }
    }

    /// The body as this view holds it (a test reads it after a close: the text is overwritten).
    #[cfg(test)]
    pub(crate) fn held_body(&self) -> Body {
        self.model.borrow().body.clone()
    }

    /// How many pictures are held and their bytes.
    #[cfg(test)]
    pub(crate) fn held_pictures(&self) -> (usize, u64) {
        let pictures = self.pictures.borrow();
        (pictures.held.len(), pictures.held_bytes())
    }

    /// The copy of the pixels a held tile keeps for the rows a key paints over it.
    #[cfg(test)]
    pub(crate) fn held_copy(&self, which: OfficePicture) -> Option<Vec<u8>> {
        self.pictures
            .borrow()
            .held
            .get(&which)
            .and_then(|held| held.copy.as_ref().map(|copy| copy.to_vec()))
    }

    /// Whether the held `which` is stale (an edit redrew it and its replacement has not landed).
    #[cfg(test)]
    pub(crate) fn is_stale(&self, which: OfficePicture) -> Option<bool> {
        self.pictures.borrow().held.get(&which).map(|held| held.stale)
    }

    /// The revision `which` was held under.
    #[cfg(test)]
    pub(crate) fn held_at(&self, which: OfficePicture) -> Option<u64> {
        self.pictures.borrow().held.get(&which).map(|held| held.revision)
    }

    /// Whether `which` is held.
    #[cfg(test)]
    pub(crate) fn holds(&self, which: OfficePicture) -> bool {
        self.pictures.borrow().held.contains_key(&which)
    }

    /// Every picture and ask goes, and the body's text is overwritten.
    fn forget(&mut self) {
        self.pictures.get_mut().forget();
        let model = self.model.get_mut();
        model.body.wipe();
        model.sizes.clear();
        model.sheets.clear();
        model.more = 0;
        model.asked.clear();
        model.inflight.clear();
        model.names = cells::Names::default();
        for answer in self.edit_out.drain(..) {
            wipe_answer(answer);
        }
        self.saved.clear();
        self.failed.clear();
        self.typed.clear();
        self.tools.clear();
        cell_editor::set_refused(None);
        slide_edit::clear_refused();
    }

    /// The host's state, as the window draws it.
    fn take_state(&mut self, state: HostState) {
        let state = match self.resize_in_place(state) {
            Some(state) => state,
            None => return,
        };
        let kind = self.kind;
        let editing = self.editing.is_some();
        let failure = |state| Phase::State(state);
        let phase = match &state {
            HostState::Opening => failure(ViewState::Opening),
            HostState::Pages { pages, .. } if matches!(kind, OfficeKind::Docx | OfficeKind::Doc | OfficeKind::Pptx) => {
                Phase::Pages(*pages)
            }
            HostState::Sheets { sheets, more } if matches!(kind, OfficeKind::Xlsx | OfficeKind::Xls) => {
                Phase::Sheets(u32::try_from(sheets.len()).unwrap_or(u32::MAX).saturating_add(*more))
            }
            // The renderer answered with another kind of document than the file's: not shown.
            HostState::Pages { .. } | HostState::Sheets { .. } => failure(ViewState::Stopped { retried: true }),
            HostState::NoPreview(HostNoPreview::ThisType | HostNoPreview::Password) => {
                failure(ViewState::NoPreview(Reason::UnsupportedType))
            }
            HostState::NoPreview(HostNoPreview::NoSandbox) => failure(ViewState::NoPreview(Reason::NotOnThisComputer)),
            HostState::NoPreview(HostNoPreview::NeedsWindowsUpdate) => {
                failure(ViewState::NoPreview(Reason::NeedsWindowsUpdate))
            }
            HostState::NoPreview(HostNoPreview::NotInstalled) => failure(ViewState::Stopped { retried: true }),
            HostState::CannotOpen(CannotOpen::Damaged) => failure(ViewState::NoPreview(Reason::DamagedOrOverLimit)),
            HostState::CannotOpen(CannotOpen::TooLarge) => failure(ViewState::NoPreview(Reason::TooLarge)),
            HostState::Stopped { can_retry, .. } => failure(ViewState::Stopped { retried: !can_retry }),
            HostState::Closed(_) => Phase::Closed,
        };
        if phase == self.model.get_mut().phase {
            wipe_state(state);
            return;
        }
        match phase {
            Phase::Pages(_) | Phase::Sheets(_) => {
                if let Some(times) = self.open_times.as_mut() {
                    times.mark_loaded();
                }
            }
            Phase::State(ViewState::Opening) => {}
            _ => self.open_times = None,
        }
        // Whatever was open before goes, whatever this one is.
        self.forget();
        // An editing session that ends is told once: the document on screen is no longer live.
        if self.editing.is_some() && matches!(phase, Phase::State(shown) if shown != ViewState::Opening) {
            self.edit_out.push_back(EditAnswer::Stopped);
        }
        let kept = self.kept;
        let model = self.model.get_mut();
        model.phase = phase;
        model.dirty = true;
        match (phase, state) {
            (Phase::Pages(pages), HostState::Pages { sizes, .. }) => {
                if kind == OfficeKind::Pptx {
                    let mut view = DeckView::of(pages);
                    view.page_pt = deck_page_pt(&sizes).unwrap_or(view.page_pt);
                    model.body = Body::Deck(DeckBody::new(view));
                } else {
                    let view = DocView {
                        pages,
                        page_sizes_pt: sizes.iter().map(|size| (size.w_pt, size.h_pt)).collect(),
                        outline: Vec::new(),
                        words: 0,
                        zoom: 100,
                        older_format: kind == OfficeKind::Doc,
                    };
                    // No language is known from the renderer: none is said.
                    model.body = Body::Doc(DocBody::new(view, ""));
                    if let Some(host) = self.host.get_mut() {
                        host.request_outline();
                        host.request_stats();
                    }
                }
                model.sizes = sizes;
            }
            (Phase::Sheets(_), HostState::Sheets { sheets: named, more }) => {
                model.sheets = named.iter().map(|sheet| (sheet.rows, sheet.cols)).collect();
                model.more = more;
                model.room = editing;
                let extent = model.extent_of(model.sheets.first().copied().unwrap_or((0, 0)));
                let mut tabs = Vec::with_capacity(named.len());
                for mut sheet in named {
                    tabs.push(std::mem::take(&mut sheet.name));
                }
                model.body = Body::Sheet(SheetView {
                    tabs,
                    active: 0,
                    col_widths: Vec::new(),
                    row_heights: Vec::new(),
                    cells: sheets::Cells::live(),
                    selection: None,
                    current: sheets::Cell { row: 0, col: 0 },
                    formula: String::new(),
                    frozen: (0, 0),
                    merges: Vec::new(),
                    sheet: 0,
                    extent,
                    top_left: sheets::Cell { row: 0, col: 0 },
                    anchors: Vec::new(),
                    missing_content: false,
                    more: sheets::More {
                        unnamed: more,
                        open: false,
                    },
                });
                model.named();
                if let Some(range) = model.block(0, 0, FIRST_ROWS, FIRST_COLS)
                    && let Some(host) = self.host.get_mut()
                    && host.request_cells(0, range)
                {
                    model.expect(0, range);
                    model.remember(range);
                }
            }
            (Phase::State(shown), state) => {
                wipe_state(state);
                model.body = Body::OfficeState(StateBody::new(shown, kept));
            }
            (Phase::Closed, HostState::Closed(why)) => {
                // The body was wiped by `forget`, and every picture dropped. A lock or a sign-out says so once.
                model.dirty = false;
                if why != CloseWhy::Closed {
                    model.closing = Some(Body::Stopped(Stopped::SessionChanged));
                }
            }
            (_, state) => wipe_state(state),
        }
    }

    /// A picture came: held under the key it was asked for. `true`: the window draws it.
    fn take_picture(&mut self, id: u64, w: u32, h: u32, rgba: Vec<u8>, missing_content: bool) -> bool {
        let tiles_of_an_editor = self.editing.is_some() && self.kind == OfficeKind::Docx;
        let pictures = self.pictures.get_mut();
        let Some(out) = pictures.out.remove(&id) else {
            wipe_rgba(rgba);
            return false;
        };
        let keys = out.keys();
        for key in &keys {
            pictures.asking.remove(key);
        }
        let bytes = u64::from(w) * u64::from(h) * 4;
        if let Some(patch) = out.patch {
            // Rows of tiles held: painted over their copies. Whatever does not fit leaves a tile stale (asked whole later).
            self.paint_patch(patch, (w, h), rgba);
        } else {
            if w == 0 || h == 0 || rgba.len() as u64 != bytes {
                wipe_rgba(rgba);
                pictures.refused.insert(out.key);
                return false;
            }
            // An editor's tile keeps a copy of its pixels, for the rows a key will paint over it.
            let copy = (tiles_of_an_editor && matches!(out.key, OfficePicture::Tile { .. }))
                .then(|| Zeroizing::new(rgba.clone()));
            let pixels = rune::Pixels::new();
            pixels.set(w, h, rgba);
            pictures.held.insert(
                out.key,
                Held {
                    pixels,
                    bytes: bytes * (1 + u64::from(copy.is_some())),
                    size: (w, h),
                    copy,
                    wanted: out.wanted,
                    sought: out.wanted,
                    #[cfg(test)]
                    revision: pictures.revision,
                    stale: out.stale,
                },
            );
        }
        for key in keys {
            self.drawn(key);
        }
        if let Some(times) = self.open_times.take() {
            times.finish();
        }
        if missing_content {
            let model = self.model.get_mut();
            match &mut model.body {
                Body::Doc(doc) if doc.quiet.is_none() => {
                    doc.quiet = Some(states::QUIET_LINE);
                    model.dirty = true;
                }
                Body::Sheet(view) if !view.missing_content => {
                    view.missing_content = true;
                    model.dirty = true;
                }
                _ => {}
            }
        }
        true
    }

    /// The rows `patch` asked came (`got`: the size of the answer): painted over the copy each of its tiles keeps, and the
    /// tile's pixels set again from it. A tile that is gone, or has no copy, or rows that do not fit it or the answer, are
    /// left as they are: the tile stays stale and the window asks it whole at its next build.
    fn paint_patch(&mut self, patch: Patch, got: (u32, u32), rgba: Vec<u8>) {
        let pictures = self.pictures.get_mut();
        #[cfg(test)]
        let revision = pictures.revision;
        let Patch { region, tiles } = patch;
        let sound = got == (region.w, region.h)
            && got.0 > 0
            && got.1 > 0
            && rgba.len() as u64 == u64::from(got.0) * u64::from(got.1) * 4;
        for tile in tiles.iter().filter(|_| sound) {
            let Some(held) = pictures.held.get_mut(&tile.key) else {
                continue;
            };
            let (tile_w, tile_h) = held.size;
            let rows = tile.rows;
            // Where the tile's rows are in the answer.
            let place = (tile.at.0 + rows.x)
                .checked_sub(region.x)
                .zip((tile.at.1 + rows.y).checked_sub(region.y));
            let Some((from_x, from_y)) = place else {
                continue;
            };
            let fits = rows.w > 0
                && rows.h > 0
                && rows.x.saturating_add(rows.w) <= tile_w
                && rows.y.saturating_add(rows.h) <= tile_h
                && from_x.saturating_add(rows.w) <= region.w
                && from_y.saturating_add(rows.h) <= region.h;
            let Some(copy) = held.copy.as_mut().filter(|_| fits) else {
                continue;
            };
            let row_bytes = rows.w as usize * 4;
            for line in 0..rows.h as usize {
                let to = ((rows.y as usize + line) * tile_w as usize + rows.x as usize) * 4;
                let at = ((from_y as usize + line) * region.w as usize + from_x as usize) * 4;
                copy[to..to + row_bytes].copy_from_slice(&rgba[at..at + row_bytes]);
            }
            held.pixels.set(tile_w, tile_h, copy.to_vec());
            held.stale = false;
            #[cfg(test)]
            {
                held.revision = revision;
            }
        }
        wipe_rgba(rgba);
    }

    fn take_outline(&mut self, mut entries: Vec<OutlineEntry>) {
        let model = self.model.get_mut();
        let Body::Doc(doc) = &mut model.body else {
            for entry in &mut entries {
                entry.text.zeroize();
            }
            return;
        };
        // Asked at every pause in the typing: most answers say what the window shows already.
        let same = doc.view.outline.len() == entries.len()
            && doc.view.outline.iter().zip(&entries).all(|((level, text, page), entry)| {
                *level == entry.level && *text == entry.text && *page == entry.page.saturating_add(1)
            });
        if same {
            for entry in &mut entries {
                entry.text.zeroize();
            }
            return;
        }
        for (_, text, _) in &mut doc.view.outline {
            text.zeroize();
        }
        // The protocol's pages are from 0; the outline's from 1.
        doc.view.outline = entries
            .into_iter()
            .map(|entry| (entry.level, entry.text, entry.page.saturating_add(1)))
            .collect();
        model.dirty = true;
    }

    fn take_cells(&mut self, sheet: u32, range: CellRange, mut data: CellData) {
        let model = self.model.get_mut();
        // An answer to a block asked before an edit was sent is older than the edit: dropped, and the block is asked
        // again at the next draw (its fresh answer replaces the block whole).
        if !model.answered(sheet, &range) {
            wipe_cells(&mut data);
            model.forget_asked(&range);
            model.dirty = true;
            return;
        }
        match &model.body {
            Body::Sheet(view) if view.sheet == sheet => {}
            _ => {
                wipe_cells(&mut data);
                return;
            }
        }
        model.merge(range, data);
        model.dirty = true;
    }

    /// The end of a poll: the cap, then what scrolled past is cancelled; the wanted set starts again.
    ///
    /// The window polls at the start of every frame and builds the view only when something changed, so most polls
    /// follow no build (a pointer that moves, a popover that closes: 240 a second on a fast screen). Such a poll
    /// says nothing about what the view wants, and counts against no ask: counted, every ask of the last build was
    /// cancelled on the third poll after it (12 ms at 240 Hz), its answer discarded, and nothing asked again until the
    /// next build (dc-R3). A
    /// build is known by what it wanted: one that wants no picture at all (a sheet with no chart in view) counts
    /// nothing either, and the asks still out then are answered and held under the cap.
    fn end_turn(&mut self) {
        let pictures = self.pictures.get_mut();
        pictures.hold_to(self.cap);
        let Pictures {
            out, asking, wanted, ..
        } = pictures;
        let built = !wanted.is_empty();
        let mut gone = Vec::new();
        for (id, ask) in out.iter_mut() {
            if ask.keys().iter().any(|key| wanted.contains(key)) {
                ask.misses = 0;
            } else if built {
                ask.misses = ask.misses.saturating_add(1);
                if ask.misses >= UNWANTED_POLLS {
                    gone.push(*id);
                }
            }
        }
        let mut cancelled = Vec::new();
        for id in gone {
            if let Some(ask) = out.remove(&id) {
                for key in ask.keys() {
                    asking.remove(&key);
                    cancelled.push(key);
                }
            }
            if let Some(host) = self.host.get_mut() {
                host.cancel(id);
            }
        }
        wanted.clear();
        pictures.turn += u64::from(built);
        // A picture nobody wants any more is never drawn: no key waits for it.
        for key in cancelled {
            self.drawn(key);
        }
    }
}

impl Drop for OfficeView {
    fn drop(&mut self) {
        self.close(CloseWhy::Closed);
    }
}

/// Overwrite the names a state carries that nobody took.
fn wipe_state(state: HostState) {
    if let HostState::Sheets { mut sheets, .. } = state {
        for sheet in &mut sheets {
            sheet.name.zeroize();
        }
    }
}

fn wipe_cells(data: &mut CellData) {
    for cell in &mut data.cells {
        cell.text.zeroize();
        if let Some(formula) = cell.formula.as_mut() {
            formula.zeroize();
        }
        cell.value = None;
    }
}

/// Whether `op` is a tool the person presses as one step: its refusal is said. Typing, moving and selecting are
/// refused in ordinary work and say nothing.
fn is_a_tool(op: &EditOp) -> bool {
    matches!(
        op,
        EditOp::NumberFormat(_)
            | EditOp::FillColour(_)
            | EditOp::AutoSum
            | EditOp::Sort { .. }
            | EditOp::Filter
            | EditOp::MakeTable
            | EditOp::RenameSheet { .. }
            | EditOp::Table { .. }
            | EditOp::NewSlide { .. }
            | EditOp::DuplicateSlide(_)
            | EditOp::DeleteSlide(_)
            | EditOp::MoveSlide { .. }
            | EditOp::SetLayout { .. }
    )
}

/// An answer nobody took: its text is overwritten.
fn wipe_answer(answer: EditAnswer) {
    if let EditAnswer::Clip { mut text, html } = answer {
        text.zeroize();
        if let Some(mut html) = html {
            html.zeroize();
        }
    }
}

/// The size of a deck's slides, in whole points, as the renderer states it (a deck has one slide size: the first
/// slide's). `None`: no slide, or a size no slide has (the view keeps the one it has).
fn deck_page_pt(sizes: &[PageSize]) -> Option<(u32, u32)> {
    let size = sizes.first()?;
    let whole = |pt: f32| (pt.is_finite() && (1.0..=100_000.0).contains(&pt)).then(|| pt.round() as u32);
    Some((whole(size.w_pt)?, whole(size.h_pt)?))
}

/// A deck of `count` slides: the filmstrip's slides again, the slide on the stage kept when it is still there.
fn set_deck_count(deck: &mut DeckBody, count: u32) {
    deck.view.slides = (1..=count).map(|n| SlideThumb { n }).collect();
    deck.view.count = count;
    deck.view.current = deck.view.current.clamp(1, count.max(1));
}

#[cfg(test)]
mod open_total_tests {
    use super::*;
    use crate::log_file::{AppLog, FILE_NAME, MAX_FILE_BYTES};

    /// One line per open, the numbers in order, nothing of the file; a second finish (a second picture) writes nothing.
    #[test]
    fn open_total_line_once_in_order_without_path() {
        let dir = tempfile::tempdir().unwrap();
        let log = AppLog::open(dir.path(), MAX_FILE_BYTES).expect("the log opens");
        tracing::subscriber::with_default(log, || {
            let note = ReadNote {
                here: true,
                pressed: Instant::now(),
                read_ms: 42,
            };
            let mut times = OpenTimes {
                note,
                opened: Instant::now(),
                loaded: None,
            };
            times.mark_loaded();
            let mut slot = Some(times);
            for _ in 0..2 {
                if let Some(times) = slot.take() {
                    times.finish();
                }
            }
        });
        let text = std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("office open: total")).collect();
        assert_eq!(lines.len(), 1, "{text}");
        let at = |key: &str| lines[0].find(key).unwrap_or_else(|| panic!("{key} in {}", lines[0]));
        let order = ["total_ms=", "read_ms=42", "here=true", "load_ms=", "first_page_ms="].map(at);
        assert!(order.windows(2).all(|w| w[0] < w[1]), "fields in order: {}", lines[0]);
        assert!(
            !lines[0].contains('/') && !lines[0].contains('\\'),
            "no path: {}",
            lines[0]
        );
    }
}
