//! The live half of the document scene (V3-5): what is asked of the renderer, and how a page is drawn from its answers.

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{El, Pixels, SurfaceFit, el};

use beebeeb_office_protocol::check;
use beebeeb_office_protocol::office::PageSize;

use super::{DocBody, PAGE_GAP, box_pt, paper_box, shell, size_pt};
use crate::frames::viewers::kinds::{OfficePicture, TILE_PX, uses_tiles};

/// What a live document asks its renderer for: every key at most once per frame (the answer is kept for the frame),
/// whoever in the frame asks.
pub struct Asks<'a> {
    ask: &'a dyn Fn(OfficePicture) -> Option<Pixels>,
    seen: RefCell<HashMap<OfficePicture, Option<Pixels>>>,
}

impl<'a> Asks<'a> {
    pub fn new(ask: &'a dyn Fn(OfficePicture) -> Option<Pixels>) -> Self {
        Asks {
            ask,
            seen: RefCell::new(HashMap::new()),
        }
    }

    /// The picture of `which`: asked of the source the first time this frame, the same answer after.
    pub fn get(&self, which: OfficePicture) -> Option<Pixels> {
        if let Some(held) = self.seen.borrow().get(&which) {
            return held.clone();
        }
        let answer = (self.ask)(which);
        self.seen.borrow_mut().insert(which, answer.clone());
        answer
    }
}

/// A live scene's inputs: how it asks, the window's DPI (96 at a scale of 1) and the screen it draws on, in points.
pub struct Live<'a> {
    pub asks: &'a Asks<'a>,
    pub dpi: u16,
    pub screen: (f32, f32),
}

/// The pages whose pictures are asked (1-based, first to last): those that touch the band from one screen above the
/// stage's top to one screen below its foot, where the stage's viewport stands (`docs_scroll`). Measured from the offset,
/// not from the top page's top: a page taller than the band (200 %, a short window) still brings the next one when its
/// foot is near. The walk stops at the band's foot, so a long document costs the pages above it, not all of them.
pub fn asked_pages(doc: &DocBody, screen_h: f32) -> (u32, u32) {
    let pages = doc.view.pages.max(1);
    let y = doc.view_y();
    let (band_top, band_bottom) = (y - screen_h, y + 2.0 * screen_h);
    let (mut lo, mut hi) = (None, 1);
    let mut top = super::scroll::PAD_TOP;
    for n in 1..=pages {
        if top > band_bottom {
            break;
        }
        let bottom = top + box_pt(doc, n).1;
        if bottom >= band_top {
            lo.get_or_insert(n);
            hi = n;
        }
        top = bottom + PAGE_GAP;
    }
    let lo = lo.unwrap_or_else(|| doc.page.clamp(1, pages));
    (lo, hi.max(lo))
}

/// Page `n`, `top` points below the stage's top, when it is on the screen: its pictures are asked before those of the
/// pages above and below it. The renderer draws in the order it is asked, and after a jump (a heading, a match, the
/// scroll bar) the page above the screen is one nobody looks at. The page held under the tiles comes first: one picture
/// shows the page whole. Each key is asked once a frame ([`Asks::get`]), so [`paper_live`] finds these answers kept.
pub(super) fn ask_on_screen(n: u32, doc: &DocBody, live: &Live, top: f32) {
    if top >= live.screen.1 || top + box_pt(doc, n).1 <= 0.0 {
        return;
    }
    if !uses_tiles(doc.view.zoom, live.dpi) {
        live.asks.get(OfficePicture::Page {
            page: n - 1,
            zoom_pct: doc.view.zoom,
            dpi: live.dpi,
        });
        return;
    }
    let Some(grid) = TileGrid::of(doc, n, live.dpi) else {
        return;
    };
    live.asks.get(OfficePicture::Backdrop {
        page: n - 1,
        dpi: live.dpi,
    });
    for row in grid.rows_in(-top, live.screen.1 - top) {
        for col in 0..grid.cols {
            live.asks.get(OfficePicture::Tile {
                page: n - 1,
                zoom_pct: doc.view.zoom,
                dpi: live.dpi,
                col,
                row,
            });
        }
    }
}

/// Page `n` drawn from the renderer, its box as the file sizes it. Below the tile scale one whole picture; at or above
/// it the tiles that touch the asked band, each at its own place (integer pixels over the device factor), over the
/// held page at the lowest scale while any tile of this scale is still on its way. `top`: where the page starts, in
/// points below the stage's top as it was last seen scrolled (negative above it). Its box never depends on whether a
/// picture has come, so an answer never moves the pages.
pub(super) fn paper_live(n: u32, doc: &DocBody, live: &Live, top: f32) -> El {
    let zoom = doc.view.zoom;
    let page0 = n - 1;
    if !uses_tiles(zoom, live.dpi) {
        return paper_box(
            n,
            doc,
            live.asks.get(OfficePicture::Page {
                page: page0,
                zoom_pct: zoom,
                dpi: live.dpi,
            }),
        );
    }
    let (w, h) = box_pt(doc, n);
    let device = f32::from(live.dpi) / 96.0;
    // The renderer's raster of this page at this scale (the host cuts its tiles from the same one), and the layout
    // points one of its pixels takes in the page's box: the raster is sized from the file's points, the box from the
    // board's width, so the two differ by more than the device factor.
    let Some(grid) = TileGrid::of(doc, n, live.dpi) else {
        return paper_box(n, doc, None);
    };
    // The band, in this page's own points from its top: one screen above the first page, one below the screen.
    let (band_top, band_bottom) = (-live.screen.1 - top, 2.0 * live.screen.1 - top);
    let mut page = shell(n, doc).h(h);
    let mut tiles = Vec::new();
    // Only the rows that touch the band: the page's size is the file's, so the loop never walks every row of it.
    for row_ in grid.rows_in(band_top, band_bottom) {
        for col_ in 0..grid.cols {
            tiles.push((
                col_,
                row_,
                live.asks.get(OfficePicture::Tile {
                    page: page0,
                    zoom_pct: zoom,
                    dpi: live.dpi,
                    col: col_,
                    row: row_,
                }),
            ));
        }
    }
    // The page as held at the lowest scale is asked every frame; it is drawn under the tiles only while one of them is
    // still on its way. A key typed into the document redraws the tiles at once and this one when typing pauses (its own
    // key, `OfficePicture::Backdrop`): a stale one stays up meanwhile, and no key waits for it.
    let held = live.asks.get(OfficePicture::Backdrop {
        page: page0,
        dpi: live.dpi,
    });
    if tiles.iter().any(|(_, _, p)| p.is_none())
        && let Some(p) = held
    {
        page = page.child(
            el().key(format!("page-held-{n}"))
                .absolute(0.0, 0.0)
                .size(w, h)
                .pixels_fit(&p, SurfaceFit::Fill),
        );
    }
    for (col_, row_, pixels) in tiles {
        let Some(p) = pixels else { continue };
        let [x, y, tw, th] = grid.place(col_, row_, device);
        page = page.child(
            el().key(format!("page-{n}-tile-{col_}-{row_}"))
                .absolute(x, y)
                .size(tw, th)
                .pixels_fit(&p, SurfaceFit::Fill),
        );
    }
    page
}

/// The tiles of one page: the renderer's raster of it (pixels), cut in [`TILE_PX`] squares, on the page's box.
struct TileGrid {
    /// The raster's size, in pixels.
    raster: (u32, u32),
    cols: u32,
    rows: u32,
    /// Layout points per raster pixel, across and down: the page's box over the raster.
    fx: f32,
    fy: f32,
}

impl TileGrid {
    /// Page `n`'s grid at the stage's zoom and `dpi`: the raster is [`check::page_pixels`] at [`check::render_scale`],
    /// the rule the host cuts tiles by (`engine_host::viewer_office::tile_region`). `None`: no raster of that size.
    fn of(doc: &DocBody, n: u32, dpi: u16) -> Option<Self> {
        let (w_pt, h_pt) = size_pt(doc, n);
        let scale = check::render_scale(f32::from(doc.view.zoom) / 100.0, f32::from(dpi));
        let raster = check::page_pixels(&PageSize { w_pt, h_pt }, scale)?;
        let (w, h) = box_pt(doc, n);
        Some(TileGrid {
            raster,
            cols: raster.0.div_ceil(TILE_PX),
            rows: raster.1.div_ceil(TILE_PX),
            fx: w / raster.0 as f32,
            fy: h / raster.1 as f32,
        })
    }

    /// The rows of tiles that touch the band from `top` to `bottom`, in points from the page's top.
    fn rows_in(&self, top: f32, bottom: f32) -> std::ops::Range<u32> {
        let side = TILE_PX as f32 * self.fy;
        let first = (top / side).floor().max(0.0) as u32;
        let last = ((bottom / side).ceil().max(0.0) as u32).min(self.rows);
        first..last
    }

    /// Where tile (`col`, `row`) is drawn in the page's box, `[x, y, w, h]` in layout points: its pixels of the
    /// raster times the box's factor, each edge on a whole device pixel so two tiles share their edge exactly.
    fn place(&self, col: u32, row: u32, device: f32) -> [f32; 4] {
        let edge = |px: u32, f: f32| (px as f32 * f * device).round() / device;
        let (x0, y0) = (col.saturating_mul(TILE_PX), row.saturating_mul(TILE_PX));
        let (x1, y1) = (
            x0.saturating_add(TILE_PX).min(self.raster.0),
            y0.saturating_add(TILE_PX).min(self.raster.1),
        );
        let (left, top) = (edge(x0, self.fx), edge(y0, self.fy));
        [left, top, edge(x1, self.fx) - left, edge(y1, self.fy) - top]
    }
}
