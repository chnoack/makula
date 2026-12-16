//! Text selection model and text extraction.
//!
//! `Selection` is pure state (no GTK types): the viewer updates it from mouse
//! and keyboard input and uses `highlight_rects` to paint it and `text` to
//! copy it, both backed by poppler's own text layer on the UI thread.

use poppler::{Page, Rectangle, SelectionStyle};

use crate::page::PageRef;

/// Poppler returns the highlight region as integer rectangles; asking at this
/// multiple of the screen resolution makes them line up with the glyphs.
const OVERSAMPLE: f64 = 4.0;

/// What the user currently has selected.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Selection {
    #[default]
    None,
    /// A mouse selection on one page: two corners in PDF points (top-left
    /// origin) and the granularity (glyph / word / line).
    Area {
        page: PageRef,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        granularity: Granularity,
    },
    /// The whole text layer of one page (`v`).
    Page(PageRef),
    /// The whole text layer of the document (`V`).
    Document,
}

/// Unit a drag selection snaps to, set by how many times the user clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Granularity {
    #[default]
    Glyph,
    Word,
    Line,
}

impl Granularity {
    /// Granularity for a click with `n` presses (1 = single, 2 = double, …).
    pub fn from_clicks(n: u32) -> Self {
        match n {
            0 | 1 => Granularity::Glyph,
            2 => Granularity::Word,
            _ => Granularity::Line,
        }
    }

    fn style(self) -> SelectionStyle {
        match self {
            Granularity::Glyph => SelectionStyle::Glyph,
            Granularity::Word => SelectionStyle::Word,
            Granularity::Line => SelectionStyle::Line,
        }
    }
}

fn rect(x1: f64, y1: f64, x2: f64, y2: f64) -> Rectangle {
    let mut r = Rectangle::new();
    r.set_x1(x1);
    r.set_y1(y1);
    r.set_x2(x2);
    r.set_y2(y2);
    r
}

impl Selection {
    pub fn is_none(&self) -> bool {
        matches!(self, Selection::None)
    }

    /// The selection rectangle and style to highlight on `page`, which is
    /// `at`, if the selection touches that page.
    fn region_on(&self, at: PageRef, page: &Page) -> Option<(Rectangle, SelectionStyle)> {
        match *self {
            Selection::None => None,
            Selection::Area {
                page: p,
                x1,
                y1,
                x2,
                y2,
                granularity,
            } if p == at => Some((rect(x1, y1, x2, y2), granularity.style())),
            Selection::Area { .. } => None,
            Selection::Page(p) if p != at => None,
            Selection::Page(_) | Selection::Document => {
                let (w, h) = page.size();
                Some((rect(0.0, 0.0, w, h), SelectionStyle::Glyph))
            }
        }
    }

    /// Highlight rectangles on `page`, which is `at`, in logical pixels
    /// relative to the page's top-left corner at the given `scale`.
    pub fn highlight_rects(
        &self,
        at: PageRef,
        page: &Page,
        scale: f64,
    ) -> Vec<(f64, f64, f64, f64)> {
        let Some((mut r, style)) = self.region_on(at, page) else {
            return Vec::new();
        };
        let Some(region) = page.selected_region(scale * OVERSAMPLE, style, &mut r) else {
            return Vec::new();
        };
        (0..region.num_rectangles())
            .map(|i| {
                let r = region.rectangle(i);
                (
                    r.x() as f64 / OVERSAMPLE,
                    r.y() as f64 / OVERSAMPLE,
                    r.width() as f64 / OVERSAMPLE,
                    r.height() as f64 / OVERSAMPLE,
                )
            })
            .collect()
    }

    /// The boxes of the selected text on `page`, which is `at`, in poppler's
    /// page coordinates (points, top-left origin): what a highlight placed
    /// over this selection should cover.
    pub fn highlight_boxes(&self, at: PageRef, page: &Page) -> Vec<[f64; 4]> {
        self.highlight_rects(at, page, 1.0)
            .into_iter()
            .map(|(x, y, w, h)| [x, y, x + w, y + h])
            .collect()
    }

    /// The selected text, or `None` if nothing (or only whitespace) is
    /// selected. `pages` are the pages shown (deleted ones left out), and
    /// `lookup` finds them.
    pub fn text(
        &self,
        lookup: impl Fn(PageRef) -> Option<Page>,
        pages: &[PageRef],
    ) -> Option<String> {
        let text = match *self {
            Selection::None => return None,
            Selection::Area {
                page,
                x1,
                y1,
                x2,
                y2,
                granularity,
            } => {
                let page = lookup(page)?;
                page.selected_text(granularity.style(), &mut rect(x1, y1, x2, y2))
                    .map(|s| s.to_string())
            }
            Selection::Page(page) => lookup(page)?.text().map(|s| s.to_string()),
            Selection::Document => {
                let texts: Vec<String> = pages
                    .iter()
                    .filter_map(|&p| lookup(p)?.text().map(|s| s.to_string()))
                    .collect();
                Some(texts.join("\n\n"))
            }
        }?;
        (!text.trim().is_empty()).then_some(text)
    }

    /// Short human description for the footer status. `pages` are the pages
    /// shown, so the page numbers match what the user sees.
    pub fn describe(&self, pages: &[PageRef]) -> String {
        let number = |page: PageRef| {
            pages
                .iter()
                .position(|&p| p == page)
                .map_or(page.index, |p| p as i32)
                + 1
        };
        match *self {
            Selection::None => String::new(),
            Selection::Area { page, .. } => format!("Selection on page {}", number(page)),
            Selection::Page(page) => format!("Page {} selected", number(page)),
            Selection::Document => format!("All {} pages selected", pages.len()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_counts() {
        assert_eq!(Granularity::from_clicks(1), Granularity::Glyph);
        assert_eq!(Granularity::from_clicks(2), Granularity::Word);
        assert_eq!(Granularity::from_clicks(3), Granularity::Line);
        assert_eq!(Granularity::from_clicks(7), Granularity::Line);
    }

    fn own(indices: &[i32]) -> Vec<PageRef> {
        indices.iter().copied().map(PageRef::own).collect()
    }

    #[test]
    fn describe() {
        assert_eq!(Selection::None.describe(&own(&[0, 1, 2])), "");
        assert_eq!(
            Selection::Page(PageRef::own(0)).describe(&own(&[0, 1, 2])),
            "Page 1 selected"
        );
        assert_eq!(
            Selection::Document.describe(&own(&[0, 1, 2])),
            "All 3 pages selected"
        );
        // With page 2 deleted, page 3 of the file is shown as page 2.
        assert_eq!(
            Selection::Page(PageRef::own(2)).describe(&own(&[0, 2])),
            "Page 2 selected"
        );
        assert_eq!(
            Selection::Document.describe(&own(&[0, 2])),
            "All 2 pages selected"
        );
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;
    use poppler::Document;

    fn own(indices: &[i32]) -> Vec<PageRef> {
        indices.iter().copied().map(PageRef::own).collect()
    }

    /// Build a two-page PDF with a real text layer and open it with poppler.
    /// Tests run in parallel, so each one passes its own `name`.
    fn sample_document(name: &str) -> (Document, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("makula-test-{}-{name}.pdf", std::process::id()));
        {
            let surface = cairo::PdfSurface::new(400.0, 300.0, &path).unwrap();
            let cr = cairo::Context::new(&surface).unwrap();
            cr.set_font_size(20.0);
            for (first, second) in [("Hello Makula", "second line"), ("Page two", "the end")] {
                cr.move_to(40.0, 60.0);
                cr.show_text(first).unwrap();
                cr.move_to(40.0, 120.0);
                cr.show_text(second).unwrap();
                cr.show_page().unwrap();
            }
            surface.finish();
        }
        let uri = gtk::glib::filename_to_uri(&path, None).unwrap();
        (Document::from_file(&uri, None).unwrap(), path)
    }

    #[test]
    fn extracts_text_for_every_selection_kind() {
        let (doc, path) = sample_document("text");
        assert_eq!(doc.n_pages(), 2);

        assert_eq!(
            Selection::None.text(|p| doc.page(p.index), &own(&[0, 1])),
            None
        );

        let page = Selection::Page(PageRef::own(0))
            .text(|p| doc.page(p.index), &own(&[0, 1]))
            .unwrap();
        assert!(page.contains("Hello Makula") && page.contains("second line"));
        assert!(!page.contains("Page two"));

        let all = Selection::Document
            .text(|p| doc.page(p.index), &own(&[0, 1]))
            .unwrap();
        assert!(all.contains("Hello Makula") && all.contains("the end"));
        // Deleted pages are left out.
        let kept = Selection::Document
            .text(|p| doc.page(p.index), &own(&[1]))
            .unwrap();
        assert!(!kept.contains("Hello Makula") && kept.contains("the end"));

        // Drag across the first line only.
        let line = Selection::Area {
            page: PageRef::own(0),
            x1: 30.0,
            y1: 40.0,
            x2: 390.0,
            y2: 65.0,
            granularity: Granularity::Glyph,
        };
        let text = line.text(|p| doc.page(p.index), &own(&[0, 1])).unwrap();
        assert!(text.contains("Hello"), "{text:?}");
        assert!(!text.contains("second"), "{text:?}");

        // Double-click on a word selects just that word.
        let word = Selection::Area {
            page: PageRef::own(0),
            x1: 50.0,
            y1: 55.0,
            x2: 50.0,
            y2: 55.0,
            granularity: Granularity::Word,
        };
        assert_eq!(
            word.text(|p| doc.page(p.index), &own(&[0, 1]))
                .unwrap()
                .trim(),
            "Hello"
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn highlights_only_the_selected_page() {
        let (doc, path) = sample_document("highlight");
        let first = doc.page(0).unwrap();
        let second = doc.page(1).unwrap();

        assert!(
            !Selection::Page(PageRef::own(0))
                .highlight_rects(PageRef::own(0), &first, 2.0)
                .is_empty()
        );
        assert!(
            Selection::Page(PageRef::own(0))
                .highlight_rects(PageRef::own(1), &second, 2.0)
                .is_empty()
        );
        assert!(
            !Selection::Document
                .highlight_rects(PageRef::own(1), &second, 2.0)
                .is_empty()
        );
        assert!(
            Selection::None
                .highlight_rects(PageRef::own(0), &first, 2.0)
                .is_empty()
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn highlight_boxes_are_in_page_points() {
        let (doc, path) = sample_document("highlight-boxes");
        let first = doc.page(0).unwrap();
        let (w, h) = first.size();

        let boxes = Selection::Page(PageRef::own(0)).highlight_boxes(PageRef::own(0), &first);
        assert!(!boxes.is_empty());
        for [x1, y1, x2, y2] in boxes {
            assert!(x1 < x2 && y1 < y2);
            // In page points, not screen pixels at some zoom: well within
            // the page, not off in the thousands.
            assert!(x2 <= w && y2 <= h, "{x2}, {y2} vs {w}, {h}");
        }
        assert!(
            Selection::None
                .highlight_boxes(PageRef::own(0), &first)
                .is_empty()
        );

        let _ = std::fs::remove_file(path);
    }
}
