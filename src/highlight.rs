//! Permanent text highlighting: painting over the selected text's glyph
//! boxes in yellow, for good, not just in the viewer.
//!
//! Unlike `crate::redact`, this never removes or rewrites anything a page
//! already has: it only adds a small new content stream (filling the boxes,
//! blended with `/BM /Multiply` so the text under it stays legible, exactly
//! like the live selection/search overlays in `viewer/draw.rs`) and an
//! `/ExtGState` resource for that blend mode. Because nothing existing is
//! touched, `save.rs` can apply it as part of an *incremental* update
//! (`apply_incremental`) wherever possible, the same way it appends
//! rotations; `apply_rewrite` does the same thing against a plain
//! `lopdf::Document`, for the cases (deletions, inserted pages, redactions)
//! that already rewrite the whole file.

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, dictionary};

use crate::redact::space::{PageSpace, page_box};
use crate::save::{inherited, inherited_rotation};

/// An area to highlight on a page, in the page coordinates poppler uses:
/// points from the top-left corner of the page as its file shows it (with
/// the file's own rotation, without makula's). One `Highlight` is one user
/// action, so it may cover several rectangles (a multi-line selection).
#[derive(Debug, Clone, PartialEq)]
pub struct Highlight {
    pub rects: Vec<[f64; 4]>,
    /// RGB from 0 to 1.
    pub color: [f64; 3],
}

/// The soft yellow already used for search matches in `viewer/draw.rs`,
/// reused here so the live preview and the saved result look identical.
pub const COLOR: [f64; 3] = [1.0, 0.93, 0.35];

/// What a page already has that adding a highlight must not collide with or
/// lose: the names already taken in its `/ExtGState` resources, and its
/// current `/Contents`, flattened to the list to append to.
struct Existing {
    gs_names: BTreeSet<Vec<u8>>,
    contents: Vec<Object>,
}

impl Existing {
    fn of(doc: &Document, page: ObjectId) -> Self {
        let gs_names = inherited(doc, page, "Resources")
            .and_then(|r| doc.dereference(r).ok())
            .and_then(|(_, o)| o.as_dict().ok())
            .and_then(|r| r.get(b"ExtGState").ok())
            .and_then(|g| doc.dereference(g).ok())
            .and_then(|(_, o)| o.as_dict().ok())
            .map(|d| d.iter().map(|(name, _)| name.clone()).collect())
            .unwrap_or_default();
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
        Self { gs_names, contents }
    }
}

/// "MakulaHL", or with "_2", "_3", … appended until it is not in `taken`.
fn unique_gs_name(taken: &BTreeSet<Vec<u8>>) -> String {
    let base = "MakulaHL";
    if !taken.contains(base.as_bytes()) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base}_{n}"))
        .find(|name| !taken.contains(name.as_bytes()))
        .expect("some suffix is free")
}

/// The content stream filling `highlights`' boxes (mapped through `space`
/// into user space) with their color, blended through `gs_name`.
fn content_bytes(space: &PageSpace, gs_name: &str, highlights: &[Highlight]) -> Vec<u8> {
    let mut out = format!("q /{gs_name} gs\n").into_bytes();
    for highlight in highlights {
        let [r, g, b] = highlight.color;
        out.extend(format!("{r:.4} {g:.4} {b:.4} rg\n").into_bytes());
        for &rect in &highlight.rects {
            let [x1, y1, x2, y2] = space.to_user_rect(rect);
            out.extend(
                format!("{x1:.4} {y1:.4} {:.4} {:.4} re f\n", x2 - x1, y2 - y1).into_bytes(),
            );
        }
    }
    out.extend(b"Q\n");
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

/// An `ExtGState` dictionary blending at full strength with `/BM /Multiply`.
fn multiply_gs() -> Dictionary {
    dictionary! { "Type" => "ExtGState", "ca" => 1.0, "BM" => "Multiply" }
}

/// Append `highlights` to page `page_id` as an incremental update: a new
/// content stream and `ExtGState`, with nothing existing touched.
/// `geometry` is the file as it was before this save (`prev_documents`), to
/// place the highlights correctly and to avoid an `ExtGState` name already
/// in use.
pub fn apply_incremental(
    doc: &mut IncrementalDocument,
    geometry: &Document,
    page_id: ObjectId,
    size: (f64, f64),
    highlights: &[Highlight],
) -> Result<(), String> {
    if highlights.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(geometry, page_id, size)?;
    let existing = Existing::of(geometry, page_id);
    let gs_name = unique_gs_name(&existing.gs_names);
    let gs_id = doc.new_document.add_object(multiply_gs());
    doc.add_graphics_state(page_id, gs_name.clone(), gs_id)
        .map_err(|e| e.to_string())?;

    let mut stream = Stream::new(
        Dictionary::new(),
        content_bytes(&space, &gs_name, highlights),
    );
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
fn own_dict(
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

/// Apply `highlights` to page `page_id` of `doc` directly: used where the
/// file is rewritten anyway (deletions, inserted pages, redactions), so
/// there is no separate "before this save" document to read geometry from.
pub fn apply_rewrite(
    doc: &mut Document,
    page_id: ObjectId,
    size: (f64, f64),
    highlights: &[Highlight],
) -> Result<(), String> {
    if highlights.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(doc, page_id, size)?;
    let existing = Existing::of(doc, page_id);
    let gs_name = unique_gs_name(&existing.gs_names);

    let fallback = inherited(doc, page_id, "Resources").cloned();
    let resources = own_dict(doc, page_id, "Resources", fallback)?;
    let states = own_dict(doc, resources, "ExtGState", None)?;
    let gs_id = doc.add_object(multiply_gs());
    doc.get_dictionary_mut(states)
        .map_err(|e| e.to_string())?
        .set(gs_name.clone(), gs_id);

    let mut stream = Stream::new(
        Dictionary::new(),
        content_bytes(&space, &gs_name, highlights),
    );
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
    fn unique_names_avoid_collisions() {
        let mut taken = BTreeSet::new();
        assert_eq!(unique_gs_name(&taken), "MakulaHL");
        taken.insert(b"MakulaHL".to_vec());
        assert_eq!(unique_gs_name(&taken), "MakulaHL_2");
        taken.insert(b"MakulaHL_2".to_vec());
        assert_eq!(unique_gs_name(&taken), "MakulaHL_3");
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

        let highlight = Highlight {
            rects: vec![[40.0, 90.0, 120.0, 110.0]],
            color: COLOR,
        };
        apply_rewrite(
            &mut doc,
            page,
            (300.0, 400.0),
            std::slice::from_ref(&highlight),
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
        assert_eq!(name, b"MakulaHL");
        let gs = doc.get_dictionary(gs_id.as_reference().unwrap()).unwrap();
        assert_eq!(gs.get(b"BM").unwrap().as_name().unwrap(), b"Multiply");

        // Still a well-formed, renderable page with its text intact.
        let rendered = open(&doc);
        assert_eq!(rendered.n_pages(), 1);
        assert_eq!(rendered.page(0).unwrap().text().unwrap().trim(), "Hello");
    }

    #[test]
    fn does_nothing_for_no_highlights() {
        let (mut doc, page) = sample();
        let before = doc.get_dictionary(page).unwrap().clone();
        apply_rewrite(&mut doc, page, (300.0, 400.0), &[]).unwrap();
        assert_eq!(doc.get_dictionary(page).unwrap(), &before);
    }
}
