//! The window's side of an open PDF, and the worker's ends of its channels (moved out of `viewer.rs`, which has no
//! lines to spare). Child of `viewer.rs`.
//!
//! Pages are asked of the worker that holds the document (it asks the confined helper: `viewer_pdf.rs`) and a few that
//! came back are kept: the page on screen and the ones nearest to it. The pages beside it are asked ahead
//! ([`Pages::ask_beside`]), so the next one is there when it is turned to. A find is asked down the same channel and
//! answered on its own, under a serial, and taken at a later poll: an answer for any other serial than the last one
//! asked (an earlier search, or one asked of a document that has since closed) is dropped here.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

use super::PAGES_KEPT;
use super::viewer_pdf::Ask;
use crate::frames::viewers::source::Match;

/// One page's answer from the worker: the page (from 1), its pixels or `None` when it could not be rendered, and
/// whether text of the page is not in the pixels (`viewer_pdf::Rendered::lacks_text`).
pub(super) type PageAnswer = (u32, Option<rune::Pixels>, bool);

/// A find's answer from the worker: the serial it was asked under, and where the words are.
pub(super) type FoundAnswer = (u64, Vec<Match>);

/// The window's side of an open PDF: pages are asked of the worker that holds the document, and the few nearest to the
/// one on screen are kept. Asking happens while the view is drawn (`ViewerSource::picture` takes `&self`), so what
/// changes then sits in cells; this is the window's thread's alone.
pub(super) struct Pages {
    ask: mpsc::Sender<Ask>,
    pub(super) got: mpsc::Receiver<PageAnswer>,
    /// The newest last. `None` pixels: that page could not be rendered.
    pub(super) kept: RefCell<VecDeque<PageAnswer>>,
    /// The page the worker was last asked for and has not answered.
    pub(super) asked: Cell<Option<u32>>,
    /// The page on screen, once the view said so: the pages kept are the nearest to it.
    shown: Cell<Option<u32>>,
    /// The document as the view was told, once the worker opened it.
    pub(super) doc: RefCell<Option<crate::frames::viewers::kinds::PdfDoc>>,
    /// Every page's width over its height, once the worker opened the document.
    shapes: Arc<OnceLock<Vec<f32>>>,
    found: mpsc::Receiver<FoundAnswer>,
    /// The serial of the last find asked.
    serial: Cell<u64>,
    /// The helper that draws the pages stopped (the worker said so, once): no page comes any more.
    stopped: Arc<AtomicBool>,
}

impl Pages {
    /// The window's side and the worker's ends of a new PDF's channels.
    pub(super) fn open(size: String) -> (Pages, PdfEnds) {
        let ((ask, asks), (page_answers, got), (found_answers, found)) =
            (mpsc::channel(), mpsc::channel(), mpsc::channel());
        let pages = Pages {
            ask,
            got,
            kept: RefCell::default(),
            asked: Cell::new(None),
            shown: Cell::new(None),
            doc: RefCell::new(None),
            shapes: Arc::default(),
            found,
            serial: Cell::new(0),
            stopped: Arc::default(),
        };
        let ends = PdfEnds {
            asks,
            answers: page_answers,
            found: found_answers,
            shapes: pages.shapes.clone(),
            stopped: pages.stopped.clone(),
            size,
        };
        (pages, ends)
    }

    /// The helper stopped since the last call (said once): the view shows Failed, with Try again.
    pub(super) fn take_stopped(&self) -> bool {
        self.stopped.swap(false, Ordering::SeqCst)
    }

    /// Take what the worker rendered since the last call. `true`: something came.
    pub(super) fn take_in(&self) -> bool {
        let mut kept = self.kept.borrow_mut();
        let mut came = false;
        while let Ok((page, pixels, lacks_text)) = self.got.try_recv() {
            kept.retain(|(held, ..)| *held != page);
            kept.push_back((page, pixels, lacks_text));
            while kept.len() > PAGES_KEPT {
                // The page farthest from the one on screen goes, the oldest of them first.
                let shown = self.shown.get().unwrap_or(page);
                let far = kept.iter().map(|(held, ..)| held.abs_diff(shown)).max();
                let at = kept.iter().position(|(held, ..)| Some(held.abs_diff(shown)) == far);
                kept.remove(at.unwrap_or(0));
            }
            if self.asked.get() == Some(page) {
                self.asked.set(None);
            }
            came = true;
        }
        came
    }

    pub(super) fn held(&self, page: u32) -> Option<Option<rune::Pixels>> {
        self.kept
            .borrow()
            .iter()
            .find(|(held, ..)| *held == page)
            .map(|(_, pixels, _)| pixels.clone())
    }

    /// Whether the kept picture of `page` lacks text the renderer had no font for.
    pub(super) fn lacks_text(&self, page: u32) -> bool {
        self.kept
            .borrow()
            .iter()
            .any(|(held, pixels, lacks_text)| *held == page && pixels.is_some() && *lacks_text)
    }

    /// The width over the height of `page` (from 1), when the document says.
    pub(super) fn shape(&self, page: u32) -> Option<f32> {
        let index = usize::try_from(page.checked_sub(1)?).ok()?;
        self.shapes.get()?.get(index).copied().filter(|shape| shape.is_finite() && *shape > 0.0)
    }

    /// Ask the worker for `page`, once until it answers.
    pub(super) fn ask_page(&self, page: u32) {
        if self.asked.get() != Some(page) && self.ask.send(Ask::Page(page)).is_ok() {
            self.asked.set(Some(page));
        }
    }

    /// The page `shown` is on screen. Once it is held, the next page and the one before it are asked for, one at a time,
    /// while nothing else is asked.
    pub(super) fn ask_beside(&self, shown: u32) {
        self.shown.set(Some(shown));
        let pages = self.doc.borrow().as_ref().map_or(0, |doc| doc.pages);
        if self.asked.get().is_some() || self.held(shown).is_none() {
            return;
        }
        let beside = [shown.saturating_add(1), shown.saturating_sub(1), shown.saturating_add(2)];
        if let Some(page) = beside
            .into_iter()
            .find(|page| (1..=pages).contains(page) && self.held(*page).is_none())
        {
            self.ask_page(page);
        }
    }

    /// Ask the worker where `words` are; the answer comes by [`Pages::take_found`]. `false`: the worker is gone.
    pub(super) fn ask_find(&self, words: &str) -> bool {
        let serial = self.serial.get() + 1;
        self.serial.set(serial);
        let ask = Ask::Find {
            serial,
            words: words.to_string(),
        };
        self.ask.send(ask).is_ok()
    }

    /// The answer to the last find asked, once it is here; an answer to an earlier one is dropped.
    pub(super) fn take_found(&self) -> Option<Vec<Match>> {
        while let Ok((answered, matches)) = self.found.try_recv() {
            if answered == self.serial.get() {
                return Some(matches);
            }
        }
        None
    }
}

/// The worker's ends of an open PDF's channels, and the size the view is told.
pub(super) struct PdfEnds {
    pub(super) asks: mpsc::Receiver<Ask>,
    pub(super) answers: mpsc::Sender<PageAnswer>,
    pub(super) found: mpsc::Sender<FoundAnswer>,
    pub(super) shapes: Arc<OnceLock<Vec<f32>>>,
    pub(super) stopped: Arc<AtomicBool>,
    pub(super) size: String,
}
