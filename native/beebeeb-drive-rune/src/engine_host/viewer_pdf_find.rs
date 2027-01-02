//! Find in a PDF (DW-1506), from the PDF's own text: the words are looked for in the text the renderer's interpreter
//! reads off each page of the document, on the worker that holds it. The pages are drawn by the confined helper; this
//! is the one read of the file left in this process, begun at the first find. Child of `viewer_pdf.rs`.
//!
//! - Memory only: a page's text is read once and kept with the document ([`PageText`], at most [`TEXT_KEPT_MAX`]
//!   characters of the whole PDF; a page past that is read again at each search), and overwritten when the document is
//!   let go. Nothing is written, and neither the words asked for nor a page's text is logged.
//! - Case-insensitive, the whole PDF, page order; runs of spaces and line ends count as one space. What is found is
//!   boxes in the page's own points at 100 %, top left origin, one box per line the words are on.
//! - A page the renderer cannot write ([`writes_in_a_numbered_font_not_in_the_file`]) gives no match: its text is
//!   not in the pixels as it was written, and a box on it would point at the wrong place. A page with no text (a
//!   scan) gives none. Text in an OCR layer (drawn invisible) IS found: it is the page's own text.
//! - Limits: at most [`FIND_MATCHES_MAX`] matches, [`FIND_CHARS_MAX`] characters read per page. A page that makes the
//!   interpreter panic is skipped. The worker is asked between pages whether to go on, about every [`LOOK_UP`]: it
//!   serves the pages of the view meanwhile, and a newer search or a closed file ends this one.
//! - Not done: text in a form the page draws is read like any (the interpreter walks into it), a ligature written as
//!   one glyph is matched by its Unicode string, vertical writing gets boxes of the horizontal shape.

use std::time::Instant;

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_cmap::BfString;
use hayro::hayro_interpret::kurbo::{Affine, BezPath, Rect};
use hayro::hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, TransformExt, interpret_page,
};

use zeroize::Zeroize;

use super::*;
use crate::frames::viewers::source::Match;

/// The most matches one search returns (the bar counts them; a page of "e" must not fill memory).
pub const FIND_MATCHES_MAX: usize = 2_000;
/// The most characters read off one page.
pub const FIND_CHARS_MAX: usize = 400_000;
/// The most characters kept of one document (about 40 MB with their places).
pub const TEXT_KEPT_MAX: usize = 2_000_000;
/// How long a search runs before the worker looks up from it.
const LOOK_UP: Duration = Duration::from_millis(10);
/// How wide a glyph is taken to be when the font does not say, in thousandths of an em.
const GLYPH_WIDTH_DEFAULT: f64 = 500.0;
/// The widest a glyph's box is taken to be (a font's own number that is not in thousandths would not stretch a match
/// over the line).
const GLYPH_WIDTH_MAX: f64 = 3_000.0;
/// A glyph's box in thousandths of an em: from below the baseline to above the capitals.
const GLYPH_DESCENT: f64 = -200.0;
const GLYPH_ASCENT: f64 = 800.0;

/// One character of a page and where its glyph is (`None`: a space made up between runs, nowhere).
type Piece = (char, Option<Rect>);

/// The text of one page, in the order the page draws it.
#[derive(Default)]
struct Text {
    pieces: Vec<Piece>,
}

/// A character that is nowhere on the page (a space made up between runs).
const NOWHERE: [f32; 4] = [0.0, 0.0, -1.0, -1.0];

/// The text of one page as it is kept: each character as it is compared, and where it is (left, top, right, bottom in
/// the page's points; [`NOWHERE`]: not on the page). The characters are overwritten when it is let go.
#[derive(Default)]
pub(super) struct PageText {
    letters: Vec<char>,
    places: Vec<[f32; 4]>,
}

impl PageText {
    fn of(text: Text) -> PageText {
        let letters = text.pieces.iter().map(|(c, _)| folded(*c)).collect();
        let places = text
            .pieces
            .iter()
            .map(|(_, place)| place.map_or(NOWHERE, |at| [at.x0 as f32, at.y0 as f32, at.x1 as f32, at.y1 as f32]))
            .collect();
        PageText { letters, places }
    }
}

impl Drop for PageText {
    fn drop(&mut self) {
        self.letters.zeroize();
    }
}

impl Text {
    fn push_space(&mut self) {
        if self.pieces.last().is_some_and(|(c, _)| *c != ' ') {
            self.pieces.push((' ', None));
        }
    }
}

impl<'a> Device<'a> for Text {
    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        // A run is one string of the page (a Tj / TJ): the next one is a new word unless the text says otherwise.
        self.push_space();
        // A glyph's own transform places it in text space only. The page's transform is the context's current one
        // (`find`'s top-down start, then the page's own `cm`s and forms): it comes in `props`. Both, once, put the box
        // where the page is drawn, as the renderer composes them; without it the box stays in the PDF's bottom-up
        // space and lands far from the words.
        let page = props.transform;
        for glyph in run.glyphs() {
            if self.pieces.len() >= FIND_CHARS_MAX {
                return;
            }
            let Some(unicode) = glyph.as_unicode() else { continue };
            let width = match &**glyph {
                Glyph::Outline(outline) => outline.advance_width(),
                Glyph::Type3(type3) => type3.advance_width(),
            }
            .map_or(GLYPH_WIDTH_DEFAULT, f64::from)
            .clamp(1.0, GLYPH_WIDTH_MAX);
            let place =
                (page * glyph.transform()).transform_rect_bbox(Rect::new(0.0, GLYPH_DESCENT, width, GLYPH_ASCENT));
            let text = match unicode {
                BfString::Char(c) => c.to_string(),
                BfString::String(s) => s,
            };
            for c in text.chars() {
                if c.is_whitespace() {
                    self.push_space();
                } else {
                    self.pieces.push((c, Some(place)));
                }
            }
        }
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
}

/// A character as it is compared: lower case (the first character of its lower case form).
fn folded(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// The words as they are searched: lower case, runs of white space as one space, none at the ends.
fn needle(words: &str) -> Vec<char> {
    words
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(folded)
        .collect()
}

/// The boxes of the characters at `places` (one match), one per line (characters whose boxes share a line are one box).
fn boxes(places: &[[f32; 4]], page: u32) -> Vec<Match> {
    let mut lines: Vec<Rect> = Vec::new();
    for [x0, y0, x1, y1] in places.iter().filter(|place| **place != NOWHERE) {
        let rect = Rect::new(f64::from(*x0), f64::from(*y0), f64::from(*x1), f64::from(*y1));
        match lines.last_mut() {
            Some(line) if overlap(line, &rect) => *line = line.union(rect),
            _ => lines.push(rect),
        }
    }
    lines
        .into_iter()
        .map(|line| Match {
            page,
            x: line.x0 as f32,
            y: line.y0 as f32,
            w: line.width() as f32,
            h: line.height() as f32,
        })
        .collect()
}

/// Whether two boxes are on the same line: they share more than half of the shorter one's height.
fn overlap(a: &Rect, b: &Rect) -> bool {
    let shared = a.y1.min(b.y1) - a.y0.max(b.y0);
    shared > 0.5 * a.height().min(b.height())
}

/// Where `needle` is in `text`, as boxes, in reading order; matches do not overlap.
fn search(text: &PageText, needle: &[char], page: u32, out: &mut Vec<Match>) {
    let letters = &text.letters;
    if needle.is_empty() || letters.len() < needle.len() {
        return;
    }
    let mut at = 0;
    while at + needle.len() <= letters.len() && out.len() < FIND_MATCHES_MAX {
        if letters[at..at + needle.len()] == *needle {
            out.extend(boxes(&text.places[at..at + needle.len()], page));
            at += needle.len();
        } else {
            at += 1;
        }
    }
}

/// The text of `page`; none for a page that lacks text in its picture, and for one the interpreter panics on.
fn read<'a>(page: &Page<'a>, cache: &InterpreterCache<'a>) -> PageText {
    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if writes_in_a_numbered_font_not_in_the_file(page) {
            return None;
        }
        let (width, height) = page.render_dimensions();
        let target = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
        // Page points at 100 %, the top left corner the origin: where the view draws a match. Every glyph box
        // goes through it once (`draw_glyph_run`).
        let transform: Affine = page.initial_transform(true).to_kurbo();
        let mut context = Context::new(transform, target, cache, page.xref(), InterpreterSettings::default());
        let mut text = Text::default();
        interpret_page(page, &mut context, &mut text);
        Some(text)
    }));
    read.ok().flatten().map(PageText::of).unwrap_or_default()
}

impl Document {
    /// Where `words` are in the document's text: every page in order, the pages that lack text skipped. Empty words find
    /// nothing. `go_on` is asked between pages, about every [`LOOK_UP`]; `None`: it said to stop.
    pub fn find(&self, words: &str, go_on: &mut dyn FnMut() -> bool) -> Option<Vec<Match>> {
        let needle = needle(words);
        let mut found = Vec::new();
        if needle.is_empty() {
            return Some(found);
        }
        let cache = InterpreterCache::new();
        let pages = self.pdf.pages();
        let mut texts = self.texts.borrow_mut();
        texts.resize_with(pages.len(), || None);
        let mut kept: usize = texts.iter().flatten().map(|text| text.letters.len()).sum();
        let mut looked_up = Instant::now();
        for (index, page) in pages.iter().enumerate() {
            if found.len() >= FIND_MATCHES_MAX {
                break;
            }
            if looked_up.elapsed() >= LOOK_UP {
                if !go_on() {
                    return None;
                }
                looked_up = Instant::now();
            }
            let number = u32::try_from(index + 1).unwrap_or(u32::MAX);
            if let Some(text) = &texts[index] {
                search(text, &needle, number, &mut found);
                continue;
            }
            let text = read(page, &cache);
            search(&text, &needle, number, &mut found);
            if kept + text.letters.len() <= TEXT_KEPT_MAX {
                kept += text.letters.len();
                texts[index] = Some(text);
            }
        }
        Some(found)
    }
}
