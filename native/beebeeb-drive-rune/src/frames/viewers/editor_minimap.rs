//! The editor's minimap (ux-21): an 80 px wide picture of the whole file, one pixel row per line (at most
//! 2,000 rows), drawn at the editor's right edge with the visible part as a box. Pressing it scrolls the editor.
//! A line is [`ROW_H`] tall, so a short file has a short map; a file too long for that fills the height.
//! The picture is cached by a hash of the text, so a frame without an edit only hashes and reuses it.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use rune::{Color, El, Pixels, ScrollPos, col, el};

use crate::theme::tokens::Theme;
use crate::ui::kit;

/// The map's width in pixels (and points).
pub const WIDTH: u32 = 80;
/// The most rows the map has; longer files share rows.
pub const MAX_ROWS: usize = 2_000;
/// A line's height on the map, in points.
const ROW_H: f32 = 2.0;
/// The editor's line height in points: how tall a text is that does not scroll.
const LINE_H: f32 = 21.0;
/// The viewport height before the editor has said it, in points.
const DEFAULT_VIEW: f32 = 600.0;
/// How much of its colour's opacity a letter keeps on the map, in the light theme and in the dark one.
const LETTER_LIGHT: f32 = 0.45;
const LETTER_DARK: f32 = 0.60;
/// The least height of the box, in points.
const BOX_MIN: f32 = 4.0;
/// The scroll key of the editor body (`text::editor`'s `viewer-body`).
const SCROLL_KEY: &str = "viewer-body";

thread_local! {
    static SCROLL: Cell<[f32; 3]> = const { Cell::new([0.0, DEFAULT_VIEW, 0.0]) };
    static CACHE: RefCell<Option<(u64, Pixels)>> = const { RefCell::new(None) };
}

/// The file is left: the picture of its text is let go.
pub(super) fn forget() {
    let _ = CACHE.try_with(|c| c.take());
}

/// The editor body's scroll, as its viewport reports it: the offset, the viewport height and the furthest offset.
pub fn note_scroll(at: ScrollPos) {
    SCROLL.with(|s| s.set([at.offset[1], at.viewport[1], at.max[1]]));
}

#[cfg(test)]
pub(super) fn set_scroll_for_test(offset: f32) {
    SCROLL.with(|s| s.set([offset, 0.0, 0.0]));
}

/// The scroll the editor last reported.
pub fn current_scroll() -> f32 {
    SCROLL.with(|s| s.get()[0])
}

/// The rows a file of `lines` lines gets.
pub fn rows_for(lines: usize) -> usize {
    lines.clamp(1, MAX_ROWS)
}

/// The map's height in points for a file of `lines` lines with `room` points for it: the layout holds the picture to
/// the same (`max_h`), so it follows the window without a new view.
pub fn height_for(lines: usize, room: f32) -> f32 {
    (rows_for(lines) as f32 * ROW_H).min(room.max(ROW_H))
}

/// The whole text's height in points: what the editor scrolls through, wrapped lines and all; by its lines when it
/// does not scroll.
fn content(view: f32, max: f32, lines: usize) -> f32 {
    if max > 0.0 { max + view } else { view.max(lines as f32 * LINE_H) }
}

/// The top and the height of the box over the visible part, on a map `map` tall.
pub fn box_at(offset: f32, view: f32, content: f32, map: f32) -> (f32, f32) {
    if content <= 0.0 {
        return (0.0, map);
    }
    // Not one `clamp`: a map of one line is lower than the least height.
    let height = ((view / content).clamp(0.0, 1.0) * map).max(BOX_MIN).min(map);
    let top = ((offset / content).clamp(0.0, 1.0) * map).min(map - height);
    (top, height)
}

/// The editor's scroll offset that puts what is at `y` of a map `h` tall in the middle of the view.
pub fn scroll_at(y: f32, h: f32, view: f32, max: f32, lines: usize) -> f32 {
    if h <= 0.0 {
        return 0.0;
    }
    ((y / h).clamp(0.0, 1.0) * content(view, max, lines) - view / 2.0).min(max).max(0.0)
}

fn rgba(c: Color) -> [u8; 4] {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    [q(c.r), q(c.g), q(c.b), q(c.a)]
}

/// The map's pixels: `rows` rows of [`WIDTH`] pixels, transparent where the line is empty.
pub fn build(text: &str, file_name: &str, t: &Theme) -> (usize, Vec<u8>) {
    let lines = text.split('\n').count();
    let rows = rows_for(lines);
    let mut buf = vec![0u8; rows * WIDTH as usize * 4];
    let mut spans = super::editor_view::colours(file_name, text, t.dark).to_vec();
    spans.sort_by_key(|s| s.start);
    let plain = rgba(t.text_tertiary);
    let opacity = if t.dark { LETTER_DARK } else { LETTER_LIGHT };
    let (mut next, mut at) = (0usize, 0usize);
    for (i, line) in text.split('\n').enumerate() {
        let row = i * rows / lines;
        let base = row * WIDTH as usize * 4;
        let mut col = 0usize;
        for (off, ch) in line.char_indices() {
            if col >= WIDTH as usize {
                break;
            }
            let p = at + off;
            let w = if ch == '\t' { 4 } else { 1 };
            if !ch.is_whitespace() {
                while next < spans.len() && spans[next].end as usize <= p {
                    next += 1;
                }
                let mut colour = match spans.get(next) {
                    Some(s) if s.start as usize <= p => s.color.map(rgba).unwrap_or(plain),
                    _ => plain,
                };
                colour[3] = (f32::from(colour[3]) * opacity).round() as u8;
                let px = base + col * 4;
                buf[px..px + 4].copy_from_slice(&colour);
            }
            col += w;
        }
        at += line.len() + 1;
    }
    (rows, buf)
}

/// The cached picture of `text`, built when the text (or the theme's darkness) changed.
fn picture(text: &str, file_name: &str, t: &Theme) -> Pixels {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    file_name.hash(&mut h);
    t.dark.hash(&mut h);
    let key = h.finish();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if let Some((k, p)) = c.as_ref()
            && *k == key {
                return p.clone();
            }
        let (rows, buf) = build(text, file_name, t);
        let p = Pixels::new();
        p.set(WIDTH, rows as u32, buf);
        *c = Some((key, p.clone()));
        p
    })
}

/// The minimap: the picture with the visible part as a `t.selection` box with a hairline. `scroll` is the editor's
/// offset in points.
pub fn minimap(edit: &rune::TextEdit, file_name: &str, scroll: f32, t: &Theme) -> El {
    let text = &edit.text;
    let lines = text.split('\n').count();
    let [_, view, max] = SCROLL.with(Cell::get);
    let (top, height) = box_at(scroll, view, content(view, max, lines), height_for(lines, view));
    let pixels = picture(text, file_name, t);
    col()
        .key("editor-minimap")
        .w(WIDTH as f32)
        .h_full()
        .cursor(rune::Cursor::Pointer)
        .a11y_hidden()
        .on_drag_any(move |d, tx| {
            if matches!(d.phase, rune::Phase::Down | rune::Phase::Move) {
                let [_, view, max] = SCROLL.with(Cell::get);
                tx.scroll_to_y(SCROLL_KEY, scroll_at(d.y, height_for(lines, d.h), view, max, lines));
            }
        })
        .child(
            el().key("minimap-picture")
                .w_full()
                .h_full()
                .max_h(rows_for(lines) as f32 * ROW_H)
                .pixels(&pixels),
        )
        .child(
            el().key("minimap-view")
                .absolute(0.0, top)
                .size(WIDTH as f32, height)
                .fill(t.selection)
                .border(kit::HAIR, t.separator),
        )
}

#[cfg(test)]
#[path = "editor_minimap_tests.rs"]
mod tests;
