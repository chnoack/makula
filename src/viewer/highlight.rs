//! Highlighting the current selection in yellow, permanently, on saving.
//!
//! This only records the highlight on `OpenDocument` and shows it on the
//! canvas (`draw.rs`) and the thumbnails; the content actually added to the
//! saved PDF is built later, on save, in `crate::highlight`.

use super::Viewer;
use crate::highlight::{self, Highlight};
use crate::page::PageRef;
use crate::selection::Selection;

impl Viewer {
    /// Highlight whatever is selected (a drag, a whole page or the whole
    /// document), then clear the selection. A no-op, with a toast, if
    /// nothing is selected or it has no text.
    pub(super) fn highlight_selection(&self) {
        let selection = self.0.state.borrow().selection;
        match self.highlight_pages(selection) {
            0 if selection.is_none() => self.toast("Nothing selected"),
            0 => self.toast("The selection contains no text"),
            _ => {
                self.set_selection(Selection::None);
                self.sync_highlights();
                self.update_view();
            }
        }
    }

    /// Highlight every page `selection` touches that has text under it;
    /// returns how many pages got a highlight.
    fn highlight_pages(&self, selection: Selection) -> usize {
        let pages: Vec<PageRef> = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return 0;
            };
            match selection {
                Selection::None => return 0,
                Selection::Document => doc.pages.as_slice().to_vec(),
                Selection::Area { page, .. } | Selection::Page(page) => vec![page],
            }
        };

        let mut highlighted = 0;
        for page in pages {
            let rects = {
                let state = self.0.state.borrow();
                let Some(doc) = state.doc.as_ref() else {
                    return highlighted;
                };
                let Some(poppler_page) = doc.poppler_page(page) else {
                    continue;
                };
                selection.highlight_boxes(page, &poppler_page)
            };
            if rects.is_empty() {
                continue;
            }
            if let Some(doc) = self.0.state.borrow_mut().doc.as_mut() {
                doc.highlight(
                    page,
                    Highlight {
                        rects,
                        color: highlight::COLOR,
                    },
                );
                highlighted += 1;
            }
        }
        highlighted
    }

    /// Show the highlights in the thumbnails.
    pub(super) fn sync_highlights(&self) {
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_highlights(&doc.highlights);
        }
    }
}
