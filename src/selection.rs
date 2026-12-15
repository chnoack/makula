//! Text selection model and text extraction.

use poppler::{Document, Page, Rectangle, SelectionStyle};

/// What the user currently has selected.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Selection {
    #[default]
    None,
    /// A mouse selection on one page: two corners in PDF points (top-left
    /// origin) and the granularity (glyph / word / line).
    Area {
        page: i32,
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        granularity: Granularity,
    },
    /// The whole text layer of one page (`v`).
    Page(i32),
    /// The whole text layer of the document (`V`).
    Document,
}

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

    /// The selection rectangle and style to highlight on page `index`, if the
    /// selection touches that page.
    fn region_on(&self, page: &Page) -> Option<(Rectangle, SelectionStyle)> {
        let index = page.index();
        match *self {
            Selection::None => None,
            Selection::Area {
                page: p,
                x1,
                y1,
                x2,
                y2,
                granularity,
            } if p == index => Some((rect(x1, y1, x2, y2), granularity.style())),
            Selection::Area { .. } => None,
            Selection::Page(p) if p != index => None,
            Selection::Page(_) | Selection::Document => {
                let (w, h) = page.size();
                Some((rect(0.0, 0.0, w, h), SelectionStyle::Glyph))
            }
        }
    }

    /// Highlight rectangles on `page`, in logical pixels relative to the page's
    /// top-left corner at the given `scale`.
    pub fn highlight_rects(&self, page: &Page, scale: f64) -> Vec<(f64, f64, f64, f64)> {
        let Some((mut r, style)) = self.region_on(page) else {
            return Vec::new();
        };
        // Ask poppler for the region at a higher resolution than the screen so
        // the integer rectangles it returns line up with the glyphs.
        const OVERSAMPLE: f64 = 4.0;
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

    /// The selected text, or `None` if nothing (or only whitespace) is selected.
    pub fn text(&self, doc: &Document) -> Option<String> {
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
                let page = doc.page(page)?;
                page.selected_text(granularity.style(), &mut rect(x1, y1, x2, y2))
                    .map(|s| s.to_string())
            }
            Selection::Page(index) => doc.page(index)?.text().map(|s| s.to_string()),
            Selection::Document => {
                let pages: Vec<String> = (0..doc.n_pages())
                    .filter_map(|i| doc.page(i)?.text().map(|s| s.to_string()))
                    .collect();
                Some(pages.join("\n\n"))
            }
        }?;
        (!text.trim().is_empty()).then_some(text)
    }

    /// Short human description for the footer status.
    pub fn describe(&self, n_pages: i32) -> String {
        match *self {
            Selection::None => String::new(),
            Selection::Area { page, .. } => format!("Selection on page {}", page + 1),
            Selection::Page(page) => format!("Page {} selected", page + 1),
            Selection::Document => format!("All {n_pages} pages selected"),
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

    #[test]
    fn describe() {
        assert_eq!(Selection::None.describe(3), "");
        assert_eq!(Selection::Page(0).describe(3), "Page 1 selected");
        assert_eq!(Selection::Document.describe(3), "All 3 pages selected");
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;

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

        assert_eq!(Selection::None.text(&doc), None);

        let page = Selection::Page(0).text(&doc).unwrap();
        assert!(page.contains("Hello Makula") && page.contains("second line"));
        assert!(!page.contains("Page two"));

        let all = Selection::Document.text(&doc).unwrap();
        assert!(all.contains("Hello Makula") && all.contains("the end"));

        // Drag across the first line only.
        let line = Selection::Area {
            page: 0,
            x1: 30.0,
            y1: 40.0,
            x2: 390.0,
            y2: 65.0,
            granularity: Granularity::Glyph,
        };
        let text = line.text(&doc).unwrap();
        assert!(text.contains("Hello"), "{text:?}");
        assert!(!text.contains("second"), "{text:?}");

        // Double-click on a word selects just that word.
        let word = Selection::Area {
            page: 0,
            x1: 50.0,
            y1: 55.0,
            x2: 50.0,
            y2: 55.0,
            granularity: Granularity::Word,
        };
        assert_eq!(word.text(&doc).unwrap().trim(), "Hello");

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn highlights_only_the_selected_page() {
        let (doc, path) = sample_document("highlight");
        let first = doc.page(0).unwrap();
        let second = doc.page(1).unwrap();

        assert!(!Selection::Page(0).highlight_rects(&first, 2.0).is_empty());
        assert!(Selection::Page(0).highlight_rects(&second, 2.0).is_empty());
        assert!(!Selection::Document.highlight_rects(&second, 2.0).is_empty());
        assert!(Selection::None.highlight_rects(&first, 2.0).is_empty());

        let _ = std::fs::remove_file(path);
    }
}
