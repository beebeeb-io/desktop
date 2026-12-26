//! Find in a PDF (DW-1506), from the PDF's own text. Part of [`EngineViewerSource`]
//! (`viewer.rs`), which hands `finds`, `find_later` and `found` here.
//!
//! The text is read on the worker that holds the document (`viewer_pdf_find.rs`), asked down the channel the pages
//! are, and answered under a serial (`viewer_pages.rs`). The window never waits for it: the frame asks when the words
//! change and takes the answer at a later poll (the worker wakes the window). What is found belongs to the
//! opening it was asked for: the opening's end drops the channels, and an answer that comes after it has nowhere to go.
//! Must not: log the words asked for.

use super::*;

/// Only a PDF has pages held (a text, a picture, a table has none): only a PDF can be searched.
fn pages_search(pages: Option<&Pages>) -> bool {
    pages.is_some()
}

impl<E: ViewerEngine> EngineViewerSource<E> {
    /// The open file is a PDF whose pages are held, for the session it was opened under.
    pub(super) fn viewer_find_finds(&self) -> bool {
        self.open.as_ref().is_some_and(|opening| {
            !opening.ended && pages_search(opening.pages.as_ref()) && Self::is_current(&self.engine, opening)
        })
    }

    /// Ask where `words` are. `false`: there is no text to look in (the worker has not opened the document yet, or it
    /// is gone).
    pub(super) fn viewer_find_ask(&mut self, file_id: &str, words: &str) -> bool {
        self.current(file_id)
            .and_then(|opening| opening.pages.as_ref())
            .is_some_and(|pages| pages.doc.borrow().is_some() && pages.ask_find(words))
    }

    /// Where the words last asked for are, once the worker looked.
    pub(super) fn viewer_find_found(&mut self, file_id: &str) -> Option<Vec<crate::frames::viewers::source::Match>> {
        self.current(file_id)?.pages.as_ref()?.take_found()
    }
}

#[cfg(test)]
#[path = "viewer_find_tests.rs"]
mod find_tests;
