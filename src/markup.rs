//! Permanent rectangle markup: a colored border with a transparent fill,
//! drawn over an area of a page to encircle or mark it, for good, not just
//! in the viewer. A markup may also carry a short label: centered, and
//! center-aligned line by line, inside the rectangle.
//!
//! Like `crate::highlight`, this never removes or rewrites anything a page
//! already has: it only adds a small new content stream (stroking and
//! lightly filling the rectangles, and drawing any text) and the
//! `/ExtGState` and `/Font` resources that content needs. Because nothing
//! existing is touched, `save.rs` can apply it as part of an *incremental*
//! update (`apply_incremental`) wherever possible, the same way it appends
//! highlights; `apply_rewrite` does the same thing against a plain
//! `lopdf::Document`, for the cases (deletions, inserted pages, redactions)
//! that already rewrite the whole file.

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, dictionary};

use crate::redact::core_fonts;
use crate::redact::space::{PageSpace, page_box};
use crate::save::{inherited, inherited_rotation};

/// A rectangle marked on a page, in the page coordinates poppler uses:
/// points from the top-left corner of the page as its file shows it (with
/// the file's own rotation, without makula's).
#[derive(Debug, Clone, PartialEq)]
pub struct Markup {
    /// `[x1, y1, x2, y2]`, with `x1 <= x2` and `y1 <= y2`.
    pub rect: [f64; 4],
    /// Border (and, at `FILL_ALPHA`, fill) color, RGB from 0 to 1.
    pub color: [f64; 3],
    /// A label centered inside the rectangle; empty for none. `\n` starts a
    /// new line, each one centered on its own within the block.
    pub text: String,
}

impl Markup {
    /// The rectangle between the corners `a` and `b`, in `color`, with no
    /// text yet.
    pub fn new(a: (f64, f64), b: (f64, f64), color: [f64; 3]) -> Self {
        Self {
            rect: [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)],
            color,
            text: String::new(),
        }
    }

    pub fn width(&self) -> f64 {
        self.rect[2] - self.rect[0]
    }

    pub fn height(&self) -> f64 {
        self.rect[3] - self.rect[1]
    }
}

/// The colors offered in the popover shown after drawing a rectangle, the
/// default (red) first.
pub const PALETTE: [(&str, [f64; 3]); 4] = [
    ("Red", [0.85, 0.1, 0.1]),
    ("Black", [0.1, 0.1, 0.1]),
    ("Blue", [0.15, 0.4, 0.85]),
    ("Green", [0.15, 0.65, 0.25]),
];

/// The color a rectangle starts with, before the user picks one from the
/// popover: thick enough a red border to be easily seen, not so thick it
/// covers much of the page.
pub const DEFAULT_COLOR: [f64; 3] = PALETTE[0].1;

/// Border width, in PDF points.
pub const BORDER_WIDTH: f64 = 2.0;

/// How opaque the interior fill is: barely there, so the content under it
/// stays legible. Also used by `viewer/draw.rs` so the live preview matches
/// what gets saved.
pub const FILL_ALPHA: f64 = 0.12;

/// What a page already has that adding a markup must not collide with or
/// lose: the names already taken in its `/ExtGState` and `/Font` resources,
/// and its current `/Contents`, flattened to the list to append to.
pub(crate) struct Existing {
    gs_names: BTreeSet<Vec<u8>>,
    pub(crate) font_names: BTreeSet<Vec<u8>>,
    pub(crate) contents: Vec<Object>,
}

/// The names already in the page's `/Resources/<key>` dictionary (e.g.
/// `ExtGState`, `Font`), so a newly added resource avoids clashing.
fn resource_names(doc: &Document, page: ObjectId, key: &[u8]) -> BTreeSet<Vec<u8>> {
    inherited(doc, page, "Resources")
        .and_then(|r| doc.dereference(r).ok())
        .and_then(|(_, o)| o.as_dict().ok())
        .and_then(|r| r.get(key).ok())
        .and_then(|g| doc.dereference(g).ok())
        .and_then(|(_, o)| o.as_dict().ok())
        .map(|d| d.iter().map(|(name, _)| name.clone()).collect())
        .unwrap_or_default()
}

impl Existing {
    pub(crate) fn of(doc: &Document, page: ObjectId) -> Self {
        let gs_names = resource_names(doc, page, b"ExtGState");
        let font_names = resource_names(doc, page, b"Font");
        let contents = match doc
            .get_dictionary(page)
            .ok()
            .and_then(|p| p.get(b"Contents").ok())
        {
            Some(Object::Array(items)) => items.clone(),
            Some(obj @ Object::Reference(id)) => match doc.get_object(*id) {
                Ok(Object::Array(items)) => items.clone(),
                _ => vec![obj.clone()],
            },
            Some(other) => vec![other.clone()],
            None => Vec::new(),
        };
        Self {
            gs_names,
            font_names,
            contents,
        }
    }
}

/// `base`, or with "_2", "_3", … appended until it is not in `taken`.
pub(crate) fn unique_name(base: &str, taken: &BTreeSet<Vec<u8>>) -> String {
    if !taken.contains(base.as_bytes()) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|name| !taken.contains(name.as_bytes()))
        .expect("some suffix is free")
}

/// Padding kept clear around a markup's text, inside its border, in points.
/// Also used by `viewer/draw.rs`'s live preview, so it matches what gets
/// saved.
pub(crate) const TEXT_PADDING: f64 = 4.0;
/// Font size text starts at, shrinking to fit; the smallest it shrinks to.
/// Also used by `viewer/draw.rs`.
pub(crate) const MAX_TEXT_SIZE: f64 = 14.0;
pub(crate) const MIN_TEXT_SIZE: f64 = 6.0;
/// Line spacing, as a multiple of the font size. Also used by
/// `viewer/draw.rs`.
pub(crate) const LINE_SPACING: f64 = 1.2;

/// `text`, as the single-byte WinAnsiEncoding Helvetica's glyphs use: ASCII
/// as itself, anything else (accents, non-Latin scripts, emoji, …) replaced
/// with `?` — good enough for a short markup label, without embedding a
/// wider font.
fn encode_text(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| if c.is_ascii() { c as u8 } else { b'?' })
        .collect()
}

/// `bytes` with `(`, `)` and `\` backslash-escaped, as a PDF string literal
/// needs.
fn escape_pdf_string(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if matches!(b, b'(' | b')' | b'\\') {
            out.push(b'\\');
        }
        out.push(b);
    }
    out
}

/// The advance of WinAnsiEncoding byte `byte` set in Helvetica at `size`
/// points; a byte with no mapped or measured glyph (control characters,
/// unmapped slots) is given a generic one-third-of-an-em width, so layout
/// degrades instead of failing.
fn glyph_width(byte: u8, size: f64) -> f64 {
    core_fonts::WIN_ANSI[byte as usize]
        .and_then(|name| {
            core_fonts::HELVETICA
                .widths
                .binary_search_by(|(n, _)| (*n).cmp(name))
                .ok()
        })
        .map(|found| f64::from(core_fonts::HELVETICA.widths[found].1) / 1000.0 * size)
        .unwrap_or(size / 3.0)
}

/// The width of `bytes` set in Helvetica at `size` points.
fn text_width(bytes: &[u8], size: f64) -> f64 {
    bytes.iter().map(|&b| glyph_width(b, size)).sum()
}

/// Word-wrap `text` into lines that fit within `avail_w`, measuring a
/// candidate line with `width_of`, one explicit `\n`-delimited paragraph at
/// a time: words are greedily packed onto a line, breaking before the
/// first word that would overflow it (a single word wider than `avail_w`
/// on its own still gets its own line — there is no mid-word breaking). A
/// blank paragraph stays a blank line. Generic over `width_of` so both the
/// saved PDF's text (exact Helvetica metrics, below) and `viewer/draw.rs`'s
/// live preview (approximate cairo metrics) wrap the same way.
pub(crate) fn wrap_words(
    text: &str,
    avail_w: f64,
    mut width_of: impl FnMut(&str) -> f64,
) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.split_whitespace().next().is_none() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if current.is_empty() {
                word.to_owned()
            } else {
                format!("{current} {word}")
            };
            if current.is_empty() || width_of(&candidate) <= avail_w {
                current = candidate;
            } else {
                lines.push(std::mem::take(&mut current));
                current = word.to_owned();
            }
        }
        lines.push(current);
    }
    lines
}

/// `wrap_words`, measuring with the saved PDF's exact Helvetica metrics,
/// encoded to the bytes `text_bytes` writes to the content stream.
fn wrap_text(text: &str, size: f64, avail_w: f64) -> Vec<Vec<u8>> {
    wrap_words(text, avail_w, |line| text_width(&encode_text(line), size))
        .iter()
        .map(|line| encode_text(line))
        .collect()
}

/// The content drawing `text` centered inside the rectangle `[x1, y1, x2,
/// y2]` (user space), word-wrapped and center-aligned line by line: font
/// size shrinks (from `MAX_TEXT_SIZE` down to `MIN_TEXT_SIZE`), rewrapping
/// at each size, until the widest line and the whole block of lines fit
/// inside it, the block is then vertically centered and clipped to the
/// rectangle, and each line is horizontally centered within it
/// independently.
fn text_bytes(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    text: &str,
    font_name: &str,
    color: [f64; 3],
) -> Vec<u8> {
    let avail_w = (x2 - x1 - 2.0 * TEXT_PADDING).max(0.0);
    let avail_h = (y2 - y1 - 2.0 * TEXT_PADDING).max(0.0);
    let mut size = MAX_TEXT_SIZE;
    let mut lines = wrap_text(text, size, avail_w);
    loop {
        let max_width = lines
            .iter()
            .map(|l| text_width(l, size))
            .fold(0.0, f64::max);
        let block_height = lines.len() as f64 * size * LINE_SPACING;
        if (max_width <= avail_w && block_height <= avail_h) || size <= MIN_TEXT_SIZE {
            break;
        }
        size = (size * 0.9).max(MIN_TEXT_SIZE);
        lines = wrap_text(text, size, avail_w);
    }
    let line_height = size * LINE_SPACING;
    let block_height = lines.len() as f64 * line_height;
    let center_x = (x1 + x2) / 2.0;
    let (inner_top, inner_bottom) = (y2 - TEXT_PADDING, y1 + TEXT_PADDING);
    let top = if block_height <= inner_top - inner_bottom {
        inner_bottom + ((inner_top - inner_bottom) + block_height) / 2.0
    } else {
        inner_top
    };

    let [r, g, b] = color;
    let mut out = format!(
        "q\n{x1:.4} {y1:.4} {:.4} {:.4} re W n\nBT\n/{font_name} {size:.4} Tf\n{r:.4} {g:.4} {b:.4} rg\n",
        x2 - x1,
        y2 - y1,
    )
    .into_bytes();
    for (i, line) in lines.iter().enumerate() {
        let width = text_width(line, size);
        let x = center_x - width / 2.0;
        // Roughly Helvetica's ascender below the line's top, so the glyphs
        // (not the line box) look vertically centered.
        let baseline = top - (i as f64) * line_height - size * 0.86;
        out.extend(format!("1 0 0 1 {x:.4} {baseline:.4} Tm\n(").into_bytes());
        out.extend(escape_pdf_string(line));
        out.extend(b") Tj\n");
    }
    out.extend(b"ET\nQ\n");
    out
}

/// The content stream stroking `markups`' rectangles (mapped through
/// `space` into user space) in their color, with a lightly filled interior
/// blended through `gs_name`, then any of their text, in `font_name` (only
/// needed, and only ever `None`, when no markup has text).
fn content_bytes(
    space: &PageSpace,
    gs_name: &str,
    font_name: Option<&str>,
    markups: &[Markup],
) -> Vec<u8> {
    let mut out = format!("q /{gs_name} gs\n{BORDER_WIDTH:.4} w\n").into_bytes();
    for markup in markups {
        let [r, g, b] = markup.color;
        out.extend(format!("{r:.4} {g:.4} {b:.4} rg\n{r:.4} {g:.4} {b:.4} RG\n").into_bytes());
        let [x1, y1, x2, y2] = space.to_user_rect(markup.rect);
        out.extend(format!("{x1:.4} {y1:.4} {:.4} {:.4} re B\n", x2 - x1, y2 - y1).into_bytes());
    }
    out.extend(b"Q\n");
    for markup in markups {
        if markup.text.is_empty() {
            continue;
        }
        let font_name = font_name.expect("a markup with text needs a font resource");
        let [x1, y1, x2, y2] = space.to_user_rect(markup.rect);
        out.extend(text_bytes(
            x1,
            y1,
            x2,
            y2,
            &markup.text,
            font_name,
            markup.color,
        ));
    }
    out
}

/// The page's size as poppler would show it (its crop or media box, turned
/// by its own `/Rotate`), for `PageSpace::of`.
pub fn page_size(doc: &Document, id: ObjectId) -> (f64, f64) {
    let [x0, y0, x1, y1] = page_box(doc, id, "CropBox")
        .or_else(|| page_box(doc, id, "MediaBox"))
        .unwrap_or([0.0, 0.0, 612.0, 792.0]);
    let (w, h) = (x1 - x0, y1 - y0);
    match inherited_rotation(doc, id).rem_euclid(360) {
        90 | 270 => (h, w),
        _ => (w, h),
    }
}

/// An `ExtGState` dictionary with the markups' fill and border transparency:
/// a faint fill (`ca`), a fully opaque border (`CA`).
fn markup_gs() -> Dictionary {
    dictionary! { "Type" => "ExtGState", "ca" => FILL_ALPHA, "CA" => 1.0 }
}

/// A plain Helvetica font dictionary, for any markup text: one of the 14
/// standard fonts every PDF reader has, so nothing needs embedding.
fn markup_font() -> Dictionary {
    dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" }
}

/// Add a font resource to a page incrementally: `IncrementalDocument` has
/// `add_graphics_state` for `/ExtGState` and `add_xobject` for `/XObject`,
/// but nothing for `/Font`, so this mirrors them.
pub(crate) fn add_font_incremental(
    doc: &mut IncrementalDocument,
    page_id: ObjectId,
    name: &str,
    font_id: ObjectId,
) -> Result<(), String> {
    let error = |e: lopdf::Error| e.to_string();
    let resources = doc
        .get_or_create_resources(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(error)?;
    if !resources.has(b"Font") {
        resources.set("Font", Dictionary::new());
    }
    let mut fonts = resources.get_mut(b"Font").map_err(error)?;
    if let Object::Reference(fonts_id) = *fonts {
        doc.opt_clone_object_to_new_document(fonts_id)
            .map_err(error)?;
        fonts = doc.new_document.get_object_mut(fonts_id).map_err(error)?;
    }
    Object::as_dict_mut(fonts)
        .map_err(error)?
        .set(name, Object::Reference(font_id));
    Ok(())
}

/// Append `markups` to page `page_id` as an incremental update: a new
/// content stream, its `ExtGState`, and (if any markup has text) a
/// `Font`, with nothing existing touched. `geometry` is the file as it was
/// before this save (`prev_documents`), to place the markups correctly and
/// to avoid a resource name already in use.
pub fn apply_incremental(
    doc: &mut IncrementalDocument,
    geometry: &Document,
    page_id: ObjectId,
    size: (f64, f64),
    markups: &[Markup],
) -> Result<(), String> {
    if markups.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(geometry, page_id, size)?;
    let existing = Existing::of(geometry, page_id);
    let gs_name = unique_name("MakulaMK", &existing.gs_names);
    let gs_id = doc.new_document.add_object(markup_gs());
    doc.add_graphics_state(page_id, gs_name.clone(), gs_id)
        .map_err(|e| e.to_string())?;

    let font_name = if markups.iter().any(|m| !m.text.is_empty()) {
        let name = unique_name("MakulaMKFont", &existing.font_names);
        let font_id = doc.new_document.add_object(markup_font());
        add_font_incremental(doc, page_id, &name, font_id)?;
        Some(name)
    } else {
        None
    };

    let stream_bytes = content_bytes(&space, &gs_name, font_name.as_deref(), markups);
    let mut stream = Stream::new(Dictionary::new(), stream_bytes);
    let _ = stream.compress();
    let content_id = doc.new_document.add_object(stream);

    doc.opt_clone_object_to_new_document(page_id)
        .map_err(|e| e.to_string())?;
    let mut contents = existing.contents;
    contents.push(Object::Reference(content_id));
    doc.new_document
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| e.to_string())?
        .set("Contents", Object::Array(contents));
    Ok(())
}

/// Ensure `container`'s `key` is an indirect dictionary, creating an empty
/// one (or one copied from `fallback`, for a page without its own
/// `/Resources`) if it has none, promoting an inline one to indirect
/// otherwise. Returns its object id.
pub(crate) fn own_dict(
    doc: &mut Document,
    container: ObjectId,
    key: &str,
    fallback: Option<Object>,
) -> Result<ObjectId, String> {
    let error = |e: lopdf::Error| e.to_string();
    if !doc
        .get_dictionary(container)
        .map_err(error)?
        .has(key.as_bytes())
    {
        let value = fallback.unwrap_or_else(|| Object::Dictionary(Dictionary::new()));
        doc.get_dictionary_mut(container)
            .map_err(error)?
            .set(key, value);
    }
    match doc
        .get_dictionary(container)
        .map_err(error)?
        .get(key.as_bytes())
        .map_err(error)?
        .clone()
    {
        Object::Reference(id) => Ok(id),
        Object::Dictionary(dict) => {
            let id = doc.add_object(dict);
            doc.get_dictionary_mut(container)
                .map_err(error)?
                .set(key, id);
            Ok(id)
        }
        _ => Err(format!("the page's /{key} is not a dictionary")),
    }
}

/// Apply `markups` to page `page_id` of `doc` directly: used where the file
/// is rewritten anyway (deletions, inserted pages, redactions), so there is
/// no separate "before this save" document to read geometry from.
pub fn apply_rewrite(
    doc: &mut Document,
    page_id: ObjectId,
    size: (f64, f64),
    markups: &[Markup],
) -> Result<(), String> {
    if markups.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(doc, page_id, size)?;
    let existing = Existing::of(doc, page_id);
    let gs_name = unique_name("MakulaMK", &existing.gs_names);

    let fallback = inherited(doc, page_id, "Resources").cloned();
    let resources = own_dict(doc, page_id, "Resources", fallback)?;
    let states = own_dict(doc, resources, "ExtGState", None)?;
    let gs_id = doc.add_object(markup_gs());
    doc.get_dictionary_mut(states)
        .map_err(|e| e.to_string())?
        .set(gs_name.clone(), gs_id);

    let font_name = if markups.iter().any(|m| !m.text.is_empty()) {
        let name = unique_name("MakulaMKFont", &existing.font_names);
        let fonts = own_dict(doc, resources, "Font", None)?;
        let font_id = doc.add_object(markup_font());
        doc.get_dictionary_mut(fonts)
            .map_err(|e| e.to_string())?
            .set(name.clone(), font_id);
        Some(name)
    } else {
        None
    };

    let stream_bytes = content_bytes(&space, &gs_name, font_name.as_deref(), markups);
    let mut stream = Stream::new(Dictionary::new(), stream_bytes);
    let _ = stream.compress();
    let content_id = doc.add_object(stream);
    let mut contents = existing.contents;
    contents.push(Object::Reference(content_id));
    doc.get_dictionary_mut(page_id)
        .map_err(|e| e.to_string())?
        .set("Contents", Object::Array(contents));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib;

    #[test]
    fn corners_in_any_order() {
        let m = Markup::new((50.0, 10.0), (20.0, 40.0), DEFAULT_COLOR);
        assert_eq!(m.rect, [20.0, 10.0, 50.0, 40.0]);
        assert_eq!((m.width(), m.height()), (30.0, 30.0));
    }

    #[test]
    fn unique_names_avoid_collisions() {
        let mut taken = BTreeSet::new();
        assert_eq!(unique_name("MakulaMK", &taken), "MakulaMK");
        taken.insert(b"MakulaMK".to_vec());
        assert_eq!(unique_name("MakulaMK", &taken), "MakulaMK_2");
        taken.insert(b"MakulaMK_2".to_vec());
        assert_eq!(unique_name("MakulaMK", &taken), "MakulaMK_3");
    }

    /// A one-page document with a plain text box, 300×400 points.
    fn sample() -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"BT /F1 24 Tf 40 300 Td (Hello) Tj ET".to_vec(),
        ));
        let tree = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => content,
            "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
        });
        doc.objects.insert(
            tree,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        (doc, page)
    }

    fn open(doc: &Document) -> poppler::Document {
        let mut bytes = Vec::new();
        doc.clone().save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn adds_a_content_stream_and_graphics_state_without_touching_the_original() {
        let (mut doc, page) = sample();
        let original_id = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Contents")
            .unwrap()
            .as_reference()
            .unwrap();
        let original_bytes = doc
            .get_object(original_id)
            .unwrap()
            .as_stream()
            .unwrap()
            .content
            .clone();

        let markup = Markup::new((40.0, 90.0), (120.0, 110.0), DEFAULT_COLOR);
        apply_rewrite(
            &mut doc,
            page,
            (300.0, 400.0),
            std::slice::from_ref(&markup),
        )
        .unwrap();

        // The original content stream is untouched; a new one was appended.
        let dict = doc.get_dictionary(page).unwrap();
        let Object::Array(contents) = dict.get(b"Contents").unwrap() else {
            panic!("Contents did not become an array");
        };
        assert_eq!(contents.len(), 2);
        assert_eq!(contents[0], Object::Reference(original_id));
        assert_eq!(
            doc.get_object(original_id)
                .unwrap()
                .as_stream()
                .unwrap()
                .content,
            original_bytes
        );
        let new_stream = doc
            .get_object(contents[1].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let new_content = new_stream.decompressed_content().unwrap();
        assert!(new_content.windows(2).any(|w| w == b"re"));
        assert!(new_content.windows(1).any(|w| w == b"B"));
        assert!(new_content.windows(2).any(|w| w == b"gs"));

        let resources = dict.get(b"Resources").unwrap().as_reference().unwrap();
        let states = doc
            .get_dictionary(resources)
            .unwrap()
            .get(b"ExtGState")
            .unwrap()
            .as_reference()
            .unwrap();
        let states = doc.get_dictionary(states).unwrap();
        let (name, gs_id) = states.iter().next().expect("one graphics state added");
        assert_eq!(name, b"MakulaMK");
        let gs = doc.get_dictionary(gs_id.as_reference().unwrap()).unwrap();
        assert_eq!(gs.get(b"CA").unwrap().as_float().unwrap(), 1.0);

        // Still a well-formed, renderable page with its text intact.
        let rendered = open(&doc);
        assert_eq!(rendered.n_pages(), 1);
        assert_eq!(rendered.page(0).unwrap().text().unwrap().trim(), "Hello");
    }

    #[test]
    fn does_nothing_for_no_markups() {
        let (mut doc, page) = sample();
        let before = doc.get_dictionary(page).unwrap().clone();
        apply_rewrite(&mut doc, page, (300.0, 400.0), &[]).unwrap();
        assert_eq!(doc.get_dictionary(page).unwrap(), &before);
    }

    #[test]
    fn draws_centered_multiline_text_and_adds_a_font() {
        let (mut doc, page) = sample();
        let mut markup = Markup::new((40.0, 90.0), (260.0, 310.0), DEFAULT_COLOR);
        markup.text = "Caption\nsecond line".to_owned();
        apply_rewrite(
            &mut doc,
            page,
            (300.0, 400.0),
            std::slice::from_ref(&markup),
        )
        .unwrap();

        let dict = doc.get_dictionary(page).unwrap();
        let Object::Array(contents) = dict.get(b"Contents").unwrap() else {
            panic!("Contents did not become an array");
        };
        let new_stream = doc
            .get_object(contents[1].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let new_content = new_stream.decompressed_content().unwrap();
        assert!(new_content.windows(2).any(|w| w == b"BT"));
        assert!(new_content.windows(2).any(|w| w == b"Tj"));
        assert!(new_content.windows(2).any(|w| w == b"ET"));

        let resources = dict.get(b"Resources").unwrap().as_reference().unwrap();
        let fonts = doc
            .get_dictionary(resources)
            .unwrap()
            .get(b"Font")
            .unwrap()
            .as_reference()
            .unwrap();
        let fonts = doc.get_dictionary(fonts).unwrap();
        // The page's own "F1" is kept; "MakulaMKFont" is added alongside it.
        assert_eq!(fonts.iter().count(), 2);
        let font_id = fonts.get(b"MakulaMKFont").unwrap().as_reference().unwrap();
        let font = doc.get_dictionary(font_id).unwrap();
        assert_eq!(
            font.get(b"BaseFont").unwrap().as_name().unwrap(),
            b"Helvetica"
        );

        // Still a well-formed, renderable page with its own text intact,
        // plus the markup's own text, as real, extractable text.
        let rendered = open(&doc);
        assert_eq!(rendered.n_pages(), 1);
        let text = rendered.page(0).unwrap().text().unwrap();
        assert!(text.contains("Hello"));
        assert!(text.contains("Caption"));
        assert!(text.contains("second line"));
    }

    #[test]
    fn wraps_long_text_without_explicit_line_breaks() {
        let (mut doc, page) = sample();
        let mut markup = Markup::new((40.0, 90.0), (260.0, 310.0), DEFAULT_COLOR);
        markup.text = "one two three four five six seven eight nine ten".to_owned();
        apply_rewrite(
            &mut doc,
            page,
            (300.0, 400.0),
            std::slice::from_ref(&markup),
        )
        .unwrap();

        let dict = doc.get_dictionary(page).unwrap();
        let Object::Array(contents) = dict.get(b"Contents").unwrap() else {
            panic!("Contents did not become an array");
        };
        let new_stream = doc
            .get_object(contents[1].as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let new_content = new_stream.decompressed_content().unwrap();
        // No explicit line break in the text, so more than one "Tj" means
        // it was wrapped onto several lines rather than squeezed (or
        // shrunk arbitrarily small) onto one.
        let tj_count = new_content.windows(2).filter(|w| *w == b"Tj").count();
        assert!(
            tj_count > 1,
            "expected the text to wrap onto multiple lines"
        );

        let rendered = open(&doc);
        let text = rendered.page(0).unwrap().text().unwrap();
        for word in ["one", "five", "ten"] {
            assert!(text.contains(word));
        }
    }

    #[test]
    fn no_font_is_added_when_no_markup_has_text() {
        let (mut doc, page) = sample();
        let markup = Markup::new((40.0, 90.0), (120.0, 110.0), DEFAULT_COLOR);
        apply_rewrite(
            &mut doc,
            page,
            (300.0, 400.0),
            std::slice::from_ref(&markup),
        )
        .unwrap();

        let dict = doc.get_dictionary(page).unwrap();
        let resources = dict.get(b"Resources").unwrap().as_reference().unwrap();
        let resources = doc.get_dictionary(resources).unwrap();
        // The page's own "F1" is untouched, still inline: nothing promoted
        // it to an indirect dictionary, because no font was added to it.
        let fonts = match resources.get(b"Font").unwrap() {
            Object::Dictionary(d) => d,
            _ => panic!("expected the page's Font dict to stay inline"),
        };
        assert_eq!(fonts.iter().count(), 1);
    }
}
