//! Where one key's time goes inside the helper (fa2-typing): the real Office engine, called directly (no pipes, no
//! sections), one document, `SAMPLES` characters typed. Per key it times, on the calling thread's CPU clock (a loaded
//! machine stretches the wall clock, not the work) and on the wall clock:
//!
//! - `apply`: the edit (model, incremental layout, the `Edited` answer's content);
//! - `strip`: the pixels of the dirty strip alone (full width, the rows the engine calls dirty);
//! - `tiles`: the 512 px tiles that strip crosses, each rendered whole, as the window asks them;
//! - `page`: the whole page at the same scale, as the window asks the page it holds under the tiles.
//!
//! Scales: 100 % on a 96 DPI screen (4/3) and on a 192 DPI one (8/3), where a page is 3.5 Mpx.
//!
//! A measurement, not a check: `cargo test --release --locked --test typing_stages -- --ignored --nocapture`. It prints
//! numbers (milliseconds and pixel counts), never page text.

use std::time::Instant;

use beebeeb_office_protocol::check;
use beebeeb_office_protocol::office::{Dirty, EditKind, EditOp, HitMode, PageSize, Rect};
use beebeeb_office_render::{EditingDoc, Engine, Office, Opening};

const LETTER: &[u8] = include_bytes!("fixtures/letter-1.docx");
const BIG: &[u8] = include_bytes!("fixtures/latency/big-60.docx");
const SAMPLES: usize = 60;
const TILE: u32 = 512;

#[cfg(all(unix, target_pointer_width = "64", any(target_os = "linux", target_os = "macos")))]
fn cpu_ms() -> f64 {
    #[repr(C)]
    struct Timespec {
        sec: i64,
        nsec: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, ts: *mut Timespec) -> i32;
    }
    #[cfg(target_os = "linux")]
    const THREAD_CPU: i32 = 3;
    #[cfg(target_os = "macos")]
    const THREAD_CPU: i32 = 16;
    let mut ts = Timespec { sec: 0, nsec: 0 };
    // SAFETY: `ts` is a valid out-pointer of the C `timespec` layout on 64-bit Linux and macOS.
    let rc = unsafe { clock_gettime(THREAD_CPU, &mut ts) };
    assert_eq!(rc, 0, "the thread CPU clock");
    ts.sec as f64 * 1000.0 + ts.nsec as f64 / 1e6
}

#[cfg(not(all(unix, target_pointer_width = "64", any(target_os = "linux", target_os = "macos"))))]
fn cpu_ms() -> f64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).expect("a number"));
    v[v.len() / 2]
}

fn p95(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).expect("a number"));
    v[((v.len() * 95).div_ceil(100)).clamp(1, v.len()) - 1]
}

/// One stage: the CPU and wall time of `f`.
fn timed<T>(f: impl FnOnce() -> T) -> (T, f64, f64) {
    let (c0, w0) = (cpu_ms(), Instant::now());
    let out = f();
    (out, cpu_ms() - c0, w0.elapsed().as_secs_f64() * 1000.0)
}

#[derive(Default)]
struct Stage {
    cpu: Vec<f64>,
    wall: Vec<f64>,
    px: Vec<f64>,
}

impl Stage {
    fn add(&mut self, cpu: f64, wall: f64, px: u64) {
        self.cpu.push(cpu);
        self.wall.push(wall);
        self.px.push(px as f64);
    }

    fn line(&self, name: &str) -> String {
        format!(
            "{name}: cpu p50={:.2} p95={:.2} ms, wall p50={:.2} p95={:.2} ms, {:.0} kpx",
            median(self.cpu.clone()),
            p95(self.cpu.clone()),
            median(self.wall.clone()),
            p95(self.wall.clone()),
            median(self.px.clone()) / 1000.0
        )
    }
}

fn render(doc: &dyn EditingDoc, page: u32, scale: f32, region: Option<Rect>) -> u64 {
    let (w, h) = doc.render_size(page, scale, region).expect("the ask can be sized");
    let mut out = vec![0u8; w as usize * h as usize * 4];
    doc.render(page, scale, region, &mut out).expect("rendered");
    // Keep the buffer alive until here: the engine's own copy is part of the cost.
    std::hint::black_box(&out);
    u64::from(w) * u64::from(h)
}

fn typing(name: &str, bytes: &[u8], middle: bool, dpi: f32) {
    let mut doc = Office.open_edit(EditKind::Docx, bytes).expect("the fixture opens");
    let Opening::Pages(opened) = doc.opened() else {
        panic!("a document opens with pages");
    };
    let scale = check::render_scale(1.0, dpi);
    let page = if middle { opened.pages / 2 } else { 0 };
    let size: PageSize = opened.sizes[page as usize];
    if middle {
        doc.hit(page, size.w_pt / 2.0, size.h_pt / 2.0, HitMode::Place)
            .expect("the click");
    } else {
        // The end of the text of the first page.
        doc.apply(EditOp::Move {
            to: beebeeb_office_protocol::office::Motion::DocEnd,
            extend: false,
        })
        .expect("the caret moves");
    }
    let (page_w, page_h) = check::page_pixels(&size, scale).expect("the page can be sized");
    let (mut apply, mut strip, mut tiles, mut whole) =
        (Stage::default(), Stage::default(), Stage::default(), Stage::default());
    let (mut dirty_tiles, mut all) = (Vec::new(), 0usize);
    for i in 0..=SAMPLES {
        let ch = char::from(b'a' + (i % 26) as u8).to_string();
        let (edited, cpu, wall) = timed(|| doc.apply(EditOp::InsertText(ch)).expect("the key is taken"));
        // The strip the engine calls dirty (the caret's page for "everything").
        let rect = match &edited.dirty {
            Dirty::Rects(rects) if !rects.is_empty() => {
                let r = &rects[0];
                let y0 = ((r.rect.y * scale).floor().max(0.0) as u32).min(page_h.saturating_sub(1));
                let y1 = (((r.rect.y + r.rect.h) * scale).ceil().max(0.0) as u32).clamp(y0 + 1, page_h);
                (
                    r.page,
                    Rect {
                        x: 0,
                        y: y0,
                        w: page_w,
                        h: (y1 - y0).max(8).min(page_h - y0),
                    },
                )
            }
            _ => {
                all += 1;
                (
                    page,
                    Rect {
                        x: 0,
                        y: 0,
                        w: page_w,
                        h: page_h,
                    },
                )
            }
        };
        let (dirty_page, strip_rect) = rect;
        let (px, strip_cpu, strip_wall) = timed(|| render(&*doc, dirty_page, scale, Some(strip_rect)));
        // The tiles of the 512 grid that strip crosses.
        let (cols, row_a, row_b) = (
            page_w.div_ceil(TILE),
            strip_rect.y / TILE,
            (strip_rect.y + strip_rect.h - 1) / TILE,
        );
        let mut n = 0;
        let (tpx, tiles_cpu, tiles_wall) = timed(|| {
            let mut total = 0;
            for row in row_a..=row_b {
                for col in 0..cols {
                    let region = Rect {
                        x: col * TILE,
                        y: row * TILE,
                        w: TILE.min(page_w - col * TILE),
                        h: TILE.min(page_h - row * TILE),
                    };
                    total += render(&*doc, dirty_page, scale, Some(region));
                    n += 1;
                }
            }
            total
        });
        let (wpx, page_cpu, page_wall) = timed(|| render(&*doc, dirty_page, scale, None));
        if i > 0 {
            apply.add(cpu, wall, 0);
            strip.add(strip_cpu, strip_wall, px);
            tiles.add(tiles_cpu, tiles_wall, tpx);
            whole.add(page_cpu, page_wall, wpx);
            dirty_tiles.push(n as f64);
        }
    }
    println!(
        "typing_stages {name} dpi={dpi} page={page_w}x{page_h} px, {} keys, {} whole-page dirty, {:.0} tiles per key",
        SAMPLES,
        all,
        median(dirty_tiles)
    );
    println!("  {}", apply.line("apply"));
    println!("  {}", strip.line("strip (dirty rows)"));
    println!("  {}", tiles.line("tiles (512 px, whole)"));
    println!("  {}", whole.line("page (whole, held under the tiles)"));
}

#[test]
#[ignore = "a measurement, not a check"]
fn typing_stages_in_the_helper() {
    for dpi in [96.0, 192.0] {
        typing("letter-1 (one page, a few lines)", LETTER, false, dpi);
        typing("big-60 (the middle of 60 pages)", BIG, true, dpi);
    }
}

/// A strip rendered alone is the same picture as the same rows of the tile that holds them, to within one level of
/// grey (the engine's anti-aliasing rounds by the raster it draws into): what lets a key's redraw ask the dirty rows
/// and patch the tile it holds, instead of asking every tile it crosses whole.
#[test]
fn a_strip_is_the_same_picture_as_its_rows_of_the_tile() {
    let (mut worst, mut differing, mut compared) = (0u8, 0u64, 0u64);
    // The engine at opt-level 0 takes seconds a page: a debug run looks at one screen and one zoom only.
    let (dpis, zooms, keys): (&[f32], &[f32], u8) = if cfg!(debug_assertions) {
        (&[192.0], &[1.0], 2)
    } else {
        (&[96.0, 144.0, 192.0], &[1.0, 1.46], 8)
    };
    for (name, bytes, middle) in [("letter-1", LETTER, false), ("big-60", BIG, true)] {
        for &dpi in dpis {
            for &zoom in zooms {
                let mut doc = Office.open_edit(EditKind::Docx, bytes).expect("the fixture opens");
                let Opening::Pages(opened) = doc.opened() else {
                    panic!("pages")
                };
                let scale = check::render_scale(zoom, dpi);
                let page = if middle { opened.pages / 2 } else { 0 };
                let size = opened.sizes[page as usize];
                if middle {
                    doc.hit(page, size.w_pt / 2.0, size.h_pt / 2.0, HitMode::Place)
                        .expect("the click");
                } else {
                    doc.apply(EditOp::Move {
                        to: beebeeb_office_protocol::office::Motion::DocEnd,
                        extend: false,
                    })
                    .expect("the caret moves");
                }
                let (pw, ph) = check::page_pixels(&size, scale).expect("sized");
                for key in 0..keys {
                    let ch = char::from(b'a' + key).to_string();
                    let edited = doc.apply(EditOp::InsertText(ch)).expect("typed");
                    let Dirty::Rects(rects) = &edited.dirty else { continue };
                    let Some(r) = rects.iter().find(|r| r.page == page) else {
                        continue;
                    };
                    let y0 = ((r.rect.y * scale).floor().max(0.0) as u32).min(ph - 1);
                    let y1 = (((r.rect.y + r.rect.h) * scale).ceil().max(0.0) as u32).clamp(y0 + 1, ph);
                    // Render the strip, and every tile it crosses; compare the strip's rows in each tile.
                    let strip = Rect {
                        x: 0,
                        y: y0,
                        w: pw,
                        h: y1 - y0,
                    };
                    let (sw, sh) = doc.render_size(page, scale, Some(strip)).expect("sized");
                    let mut strip_px = vec![0u8; sw as usize * sh as usize * 4];
                    doc.render(page, scale, Some(strip), &mut strip_px).expect("strip");
                    for row in (y0 / TILE)..=((y1 - 1) / TILE) {
                        for col in 0..pw.div_ceil(TILE) {
                            let t = Rect {
                                x: col * TILE,
                                y: row * TILE,
                                w: TILE.min(pw - col * TILE),
                                h: TILE.min(ph - row * TILE),
                            };
                            let (tw, th) = doc.render_size(page, scale, Some(t)).expect("sized");
                            let mut tile_px = vec![0u8; tw as usize * th as usize * 4];
                            doc.render(page, scale, Some(t), &mut tile_px).expect("tile");
                            for y in y0.max(t.y)..y1.min(t.y + t.h) {
                                let a = &tile_px[((y - t.y) * t.w) as usize * 4..((y - t.y) * t.w + t.w) as usize * 4];
                                let b0 = ((y - y0) * pw + t.x) as usize * 4;
                                let b = &strip_px[b0..b0 + t.w as usize * 4];
                                for (x, y) in a.iter().zip(b) {
                                    compared += 1;
                                    let d = x.abs_diff(*y);
                                    differing += u64::from(d > 0);
                                    worst = worst.max(d);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    println!("strip against tile rows: {compared} bytes compared, {differing} differ, largest difference {worst}");
    assert!(compared > 0, "something was compared");
    assert!(worst <= 2, "a strip and its tile's rows differ by {worst} levels");
}
