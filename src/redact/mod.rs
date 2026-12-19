//! Redaction: removing what lies under rectangles drawn on a page, for good,
//! not just covering it.
//!
//! `viewer/redact.rs` lets the user draw the rectangles on a page;
//! `save.rs` applies them while saving, trying `redact_in_place` first and
//! falling back to `flatten_page` whenever that fails outright or `verify`
//! finds its result wanting.
//!
//! The text under the rectangles is removed from the page, and the
//! rectangles are painted over it (`redact_in_place`); the result is
//! checked with poppler (`verify`). Where that cannot be done, or the check
//! fails, the page is flattened instead: rendered to an image with the
//! rectangles painted in, which replaces everything it drew
//! (`flatten_page`). Either way nothing of what was under the rectangles is
//! left in the file.

mod check;
mod cleanup;
pub(crate) mod core_fonts;
#[cfg(test)]
mod corpus_tests;
mod flatten;
mod fonts;
#[cfg(test)]
mod in_place_tests;
pub(crate) mod space;
mod text;

pub use check::verify;
pub use flatten::flatten_page;

use lopdf::{Dictionary, Document, ObjectId, Stream};

use cleanup::{Scope, clean_up};
use space::PageSpace;

/// A rectangle to redact on a page, in the page coordinates poppler uses:
/// points from the top-left corner of the page as its file shows it (with
/// the file's own rotation, without makula's).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Redaction {
    /// `[x1, y1, x2, y2]`, with `x1 <= x2` and `y1 <= y2`.
    pub rect: [f64; 4],
    /// What the area is filled with, RGB from 0 to 1: the page's background
    /// around it.
    pub fill: [f64; 3],
}

impl Redaction {
    /// The rectangle between the corners `a` and `b`, filled with `fill`.
    pub fn new(a: (f64, f64), b: (f64, f64), fill: [f64; 3]) -> Self {
        Self {
            rect: [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)],
            fill,
        }
    }

    pub fn width(&self) -> f64 {
        self.rect[2] - self.rect[0]
    }

    pub fn height(&self) -> f64 {
        self.rect[3] - self.rect[1]
    }
}

/// Remove the text under `redactions` from page `id` of `doc` (poppler
/// shows it `size` points large), keep the rest of the page, and fill the
/// redactions; remove the annotations over them, and what else could hold
/// the text. Returns the boxes of the glyphs removed, in poppler's page
/// coordinates, and the control content, for `verify`.
///
/// Fails, leaving `doc` as it was, if anything but text is under a
/// redaction, or the page uses something this does not understand.
pub fn redact_in_place(
    doc: &mut Document,
    id: ObjectId,
    size: (f64, f64),
    redactions: &[Redaction],
) -> Result<InPlace, String> {
    let space = PageSpace::of(doc, id, size)?;
    let areas: Vec<([f64; 4], [f64; 3])> = redactions
        .iter()
        .map(|r| (space.to_user_rect(r.rect), r.fill))
        .collect();
    let redacted = text::redact_text(doc, id, &areas)?;
    let mut content = Stream::new(Dictionary::new(), redacted.content);
    let _ = content.compress();
    let content = doc.add_object(content);
    doc.get_dictionary_mut(id)
        .map_err(|e| e.to_string())?
        .set("Contents", content);
    let user: Vec<[f64; 4]> = areas.iter().map(|(rect, _)| *rect).collect();
    clean_up(doc, id, &user, Scope::Marked(&redacted.marked))?;
    Ok(InPlace {
        removed: redacted
            .removed
            .iter()
            .map(|&glyph| space.to_page_rect(glyph))
            .collect(),
        control: redacted.control,
    })
}

/// Remove the invisible text of page `id` of `doc` (poppler shows it
/// `size` points large), as `redact_in_place` removes text under
/// redactions. Fails, leaving `doc` as it was, on visible text, or content
/// this does not understand.
pub fn strip_invisible_text(
    doc: &mut Document,
    id: ObjectId,
    size: (f64, f64),
) -> Result<InPlace, String> {
    let space = PageSpace::of(doc, id, size)?;
    let stripped = text::strip_invisible_text(doc, id)?;
    let mut content = Stream::new(Dictionary::new(), stripped.content);
    let _ = content.compress();
    let content = doc.add_object(content);
    doc.get_dictionary_mut(id)
        .map_err(|e| e.to_string())?
        .set("Contents", content);
    Ok(InPlace {
        removed: stripped
            .removed
            .iter()
            .map(|&glyph| space.to_page_rect(glyph))
            .collect(),
        control: stripped.control,
    })
}

/// What text a page has, as far as removing invisible text goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageText {
    None,
    /// Only invisible text, which can be removed in place: a scan with
    /// recognized text, say.
    Invisible,
    /// Visible text, or content this does not understand.
    Other,
}

/// The text of page `id` of `doc`. Leaves `doc` as it is.
pub fn page_text(doc: &Document, id: ObjectId) -> PageText {
    match text::strip_invisible_text(doc, id) {
        Ok(stripped) if stripped.removed.is_empty() => PageText::None,
        Ok(_) => PageText::Invisible,
        Err(_) => PageText::Other,
    }
}

/// A page whose text was removed in place, to check.
pub struct InPlace {
    /// Boxes of the glyphs removed, in poppler's page coordinates.
    pub removed: Vec<[f64; 4]>,
    /// The page's content as it was, but written like its new content: a
    /// page with it is the control for `verify`.
    pub control: Vec<u8>,
}

/// Whether the rectangles `[x1, y1, x2, y2]` `a` and `b` overlap.
pub fn overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners_in_any_order() {
        let r = Redaction::new((50.0, 10.0), (20.0, 40.0), [1.0; 3]);
        assert_eq!(r.rect, [20.0, 10.0, 50.0, 40.0]);
        assert_eq!((r.width(), r.height()), (30.0, 30.0));
    }

    #[test]
    fn overlapping() {
        let a = [0.0, 0.0, 10.0, 10.0];
        assert!(overlap(a, [5.0, 5.0, 20.0, 20.0]));
        assert!(
            !overlap(a, [10.0, 0.0, 20.0, 10.0]),
            "touching is not overlapping"
        );
        assert!(!overlap(a, [0.0, 11.0, 10.0, 20.0]));
    }
}
