//! The invisible text layer of recognized words, written over a page.
//!
//! The text is Unicode: set in a composite font (`Identity-H`) whose codes
//! are the characters' code points, two bytes each, with a `ToUnicode` map
//! saying so, and Tesseract's glyphless font, which draws nothing: what is
//! seen stays the page's own image. Every character advances half an em,
//! so each word is stretched to its recognized box exactly. Like
//! highlights, the layer only adds to a page, so it is saved incrementally
//! where the rest of the save allows.

use lopdf::{Dictionary, Document, IncrementalDocument, Object, ObjectId, Stream, dictionary};

use super::Line;
use crate::markup::{Existing, add_font_incremental, own_dict, unique_name};
use crate::redact::overlap;
use crate::redact::space::PageSpace;
use crate::save::inherited;

/// Tesseract's font that draws nothing.
const GLYPHLESS: &[u8] = include_bytes!("glyphless.ttf");
/// The font's name in its dictionaries.
const FONT_NAME: &str = "GlyphLessFont";
/// How far every character advances, in thousandths of the font size.
const ADVANCE: f64 = 500.0;
/// The font's ascent and descent, in thousandths of the font size: a line
/// of text spans its recognized box, the baseline a fifth above its bottom.
const ASCENT: f64 = 800.0;
const DESCENT: f64 = -200.0;

/// `lines` without the words that overlap any of `areas` (redactions, in
/// the same page coordinates), and without lines left empty: nothing under
/// a redaction is written back as text.
pub fn without(lines: &[Line], areas: &[[f64; 4]]) -> Vec<Line> {
    lines
        .iter()
        .map(|line| Line {
            rect: line.rect,
            words: line
                .words
                .iter()
                .filter(|w| !areas.iter().any(|&a| overlap(a, w.rect)))
                .cloned()
                .collect(),
        })
        .filter(|line| !line.words.is_empty())
        .collect()
}

/// `text` as the font's codes: UTF-16 code units of the characters in the
/// Basic Multilingual Plane (what OCR finds), U+FFFD for any other.
fn codes(text: &str) -> Vec<u8> {
    text.chars()
        .flat_map(|c| u16::try_from(u32::from(c)).unwrap_or(0xfffd).to_be_bytes())
        .collect()
}

fn number(v: f64) -> String {
    let s = format!("{v:.4}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" {
        "0".to_owned()
    } else {
        s.to_owned()
    }
}

/// The content stream of the layer: `lines` (poppler's page coordinates,
/// mapped through `space`) in invisible text, in font `font`. It starts by
/// closing the `q` put before the page's own content, so whatever that
/// leaves set does not move the text.
fn content(space: &PageSpace, font: &str, lines: &[Line]) -> Vec<u8> {
    let mut out = format!("Q\nBT\n/{font} 1 Tf\n3 Tr\n").into_bytes();
    // The user space directions of the page's right and up, from `at`.
    let axes = |(x, y): (f64, f64)| {
        let origin = space.to_user((x, y));
        let right = space.to_user((x + 1.0, y));
        let up = space.to_user((x, y - 1.0));
        (
            origin,
            (right.0 - origin.0, right.1 - origin.1),
            (up.0 - origin.0, up.1 - origin.1),
        )
    };
    // Text from `x` on the line's baseline, `width` points wide for `count`
    // characters, `size` points high.
    let mut show = |x: f64, baseline: f64, width: f64, size: f64, shown: &[u8]| {
        let count = (shown.len() / 2) as f64;
        let stretch = width / (count * ADVANCE / 1000.0);
        let (o, r, u) = axes((x, baseline));
        let matrix = [
            r.0 * stretch,
            r.1 * stretch,
            u.0 * size,
            u.1 * size,
            o.0,
            o.1,
        ]
        .map(number);
        out.extend(format!("{} Tm\n", matrix.join(" ")).into_bytes());
        out.push(b'<');
        for byte in shown {
            out.extend(format!("{byte:02X}").into_bytes());
        }
        out.extend(b"> Tj\n");
    };
    for line in lines {
        let size = (line.rect[3] - line.rect[1]).max(1.0);
        let baseline = line.rect[3] + DESCENT / 1000.0 * size;
        let mut previous: Option<f64> = None;
        for word in &line.words {
            let [x1, _, x2, _] = word.rect;
            // A space between words, filling the gap, so text copied or
            // searched has its spaces.
            if let Some(end) = previous {
                show(end, baseline, (x1 - end).max(0.01), size, &codes(" "));
            }
            show(x1, baseline, (x2 - x1).max(0.01), size, &codes(&word.text));
            previous = Some(x2);
        }
    }
    out.extend(b"ET\n");
    out
}

/// The font's objects, added to `add`: returns the font dictionary's id.
fn add_font(mut add: impl FnMut(Object) -> ObjectId) -> ObjectId {
    let mut file = Stream::new(
        dictionary! { "Length1" => GLYPHLESS.len() as i64 },
        GLYPHLESS.to_vec(),
    );
    let _ = file.compress();
    let file = add(file.into());
    let descriptor = add(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => FONT_NAME,
        "Flags" => 5,
        "FontBBox" => vec![0.into(), (DESCENT as i64).into(), (ADVANCE as i64).into(), (ASCENT as i64).into()],
        "ItalicAngle" => 0,
        "Ascent" => ASCENT as i64,
        "Descent" => DESCENT as i64,
        "CapHeight" => ASCENT as i64,
        "StemV" => 80,
        "FontFile2" => file,
    }
    .into());
    // Every character is the font's one glyph.
    let mut gids = Stream::new(Dictionary::new(), [0u8, 1].repeat(0x10000));
    let _ = gids.compress();
    let gids = add(gids.into());
    let descendant = add(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => FONT_NAME,
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal("Adobe"),
            "Ordering" => Object::string_literal("Identity"),
            "Supplement" => 0,
        },
        "FontDescriptor" => descriptor,
        // An integer: poppler reads no other.
        "DW" => ADVANCE as i64,
        "CIDToGIDMap" => gids,
    }
    .into());
    let mut to_unicode = Stream::new(Dictionary::new(), to_unicode());
    let _ = to_unicode.compress();
    let to_unicode = add(to_unicode.into());
    add(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => FONT_NAME,
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![descendant.into()],
        "ToUnicode" => to_unicode,
    }
    .into())
}

/// A `ToUnicode` map from every two-byte code to the same code point,
/// without the surrogates, which are no characters on their own.
fn to_unicode() -> Vec<u8> {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
         1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n",
    );
    let firsts: Vec<u32> = (0..=0xffu32)
        .filter(|b| !(0xd8..=0xdf).contains(b))
        .collect();
    // At most 100 ranges a block.
    for block in firsts.chunks(100) {
        out.push_str(&format!("{} beginbfrange\n", block.len()));
        for &b in block {
            out.push_str(&format!("<{b:02X}00> <{b:02X}FF> <{b:02X}00>\n"));
        }
        out.push_str("endbfrange\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out.into_bytes()
}

/// A content stream with just `q`, to put before the page's own content.
fn save_state() -> Stream {
    Stream::new(Dictionary::new(), b"q\n".to_vec())
}

/// Append the text layer of `lines` to page `page_id` as an incremental
/// update: new content streams and a font, with nothing existing touched.
/// `geometry` is the file as it was before this save, to place the text
/// and to avoid a font name already in use.
pub fn apply_incremental(
    doc: &mut IncrementalDocument,
    geometry: &Document,
    page_id: ObjectId,
    size: (f64, f64),
    lines: &[Line],
) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(geometry, page_id, size)?;
    let existing = Existing::of(geometry, page_id);
    let name = unique_name("MakulaOCR", &existing.font_names);
    let font = add_font(|object| doc.new_document.add_object(object));
    add_font_incremental(doc, page_id, &name, font)?;

    let before = doc.new_document.add_object(save_state());
    let mut layer = Stream::new(Dictionary::new(), content(&space, &name, lines));
    let _ = layer.compress();
    let layer = doc.new_document.add_object(layer);
    doc.opt_clone_object_to_new_document(page_id)
        .map_err(|e| e.to_string())?;
    let mut contents = vec![Object::Reference(before)];
    contents.extend(existing.contents);
    contents.push(Object::Reference(layer));
    doc.new_document
        .get_object_mut(page_id)
        .and_then(Object::as_dict_mut)
        .map_err(|e| e.to_string())?
        .set("Contents", Object::Array(contents));
    Ok(())
}

/// Add the text layer of `lines` to page `page_id` of `doc` directly: where
/// the file is rewritten anyway.
pub fn apply_rewrite(
    doc: &mut Document,
    page_id: ObjectId,
    size: (f64, f64),
    lines: &[Line],
) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    let space = PageSpace::of(doc, page_id, size)?;
    let existing = Existing::of(doc, page_id);
    let name = unique_name("MakulaOCR", &existing.font_names);
    let fallback = inherited(doc, page_id, "Resources").cloned();
    let resources = own_dict(doc, page_id, "Resources", fallback)?;
    let fonts = own_dict(doc, resources, "Font", None)?;
    let font = add_font(|object| doc.add_object(object));
    doc.get_dictionary_mut(fonts)
        .map_err(|e| e.to_string())?
        .set(name.clone(), font);

    let before = doc.add_object(save_state());
    let mut layer = Stream::new(Dictionary::new(), content(&space, &name, lines));
    let _ = layer.compress();
    let layer = doc.add_object(layer);
    let mut contents = vec![Object::Reference(before)];
    contents.extend(existing.contents);
    contents.push(Object::Reference(layer));
    doc.get_dictionary_mut(page_id)
        .map_err(|e| e.to_string())?
        .set("Contents", Object::Array(contents));
    Ok(())
}

/// A PDF of blank pages carrying just the text layers of `pages` (each
/// the size poppler shows its page at, and its lines): what recognized text
/// will be once saved, to select and search it before. Its pages are
/// unturned, so their coordinates are poppler's of the pages they stand for.
pub fn text_only(pages: &[((f64, f64), &[Line])]) -> Result<Vec<u8>, String> {
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let mut kids = Vec::new();
    for &((w, h), lines) in pages {
        let content = doc.add_object(Stream::new(Dictionary::new(), Vec::new()));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
            "Resources" => Dictionary::new(),
        });
        apply_rewrite(&mut doc, page, (w, h), lines)?;
        kids.push(Object::from(page));
    }
    let count = kids.len() as i64;
    doc.objects.insert(
        tree,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).map_err(|e| e.to_string())?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use gtk::glib;
    use lopdf::dictionary;

    use super::*;
    use crate::ocr::Word;

    fn word(text: &str, rect: [f64; 4]) -> Word {
        Word {
            text: text.to_owned(),
            rect,
        }
    }

    /// Two lines of words, as recognized on a page 300 × 400 points large.
    fn lines() -> Vec<Line> {
        vec![
            Line {
                rect: [40.0, 50.0, 260.0, 70.0],
                words: vec![
                    word("Größe", [40.0, 50.0, 100.0, 70.0]),
                    word("Ωμέγα", [110.0, 52.0, 170.0, 70.0]),
                    word("日本語", [180.0, 50.0, 260.0, 70.0]),
                ],
            },
            Line {
                rect: [40.0, 100.0, 200.0, 116.0],
                words: vec![
                    word("second", [40.0, 100.0, 110.0, 116.0]),
                    word("line", [120.0, 100.0, 200.0, 116.0]),
                ],
            },
        ]
    }

    /// A page 300 × 400 points, turned by `rotate`, drawing a gray box (an
    /// unbalanced `q` and a `cm` left set, as some files do).
    fn page(rotate: i64) -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let content = doc.add_object(Stream::new(
            Dictionary::new(),
            b"q 2 0 0 2 0 0 cm 0.5 g 10 10 50 50 re f".to_vec(),
        ));
        let pages = doc.new_object_id();
        let (w, h) = if rotate % 180 == 0 {
            (300, 400)
        } else {
            (400, 300)
        };
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()], "Rotate" => rotate,
        });
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into(),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        (doc, page)
    }

    fn open(doc: &mut Document) -> poppler::Document {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn the_words_come_back_where_they_were() {
        for rotate in [0, 90] {
            let (mut doc, id) = page(rotate);
            apply_rewrite(&mut doc, id, (300.0, 400.0), &lines()).unwrap();
            let file = open(&mut doc);
            let page = file.page(0).unwrap();
            assert_eq!(page.size(), (300.0, 400.0));
            let text = page.text().unwrap().to_string();
            assert_eq!(
                text.split_whitespace().collect::<Vec<_>>(),
                ["Größe", "Ωμέγα", "日本語", "second", "line"],
                "{rotate}°: {text:?}"
            );
            // Each word found where it was recognized.
            for line in lines() {
                for word in line.words {
                    let found = page.find_text(&word.text);
                    let rect = found
                        .first()
                        .unwrap_or_else(|| panic!("{} not found at {rotate}°", word.text));
                    // poppler's find rectangles count y from the bottom.
                    let (x1, y1, x2, y2) =
                        (rect.x1(), 400.0 - rect.y2(), rect.x2(), 400.0 - rect.y1());
                    let [wx1, _, wx2, _] = word.rect;
                    let [_, ly1, _, ly2] = line.rect;
                    for (got, want) in [(x1, wx1), (x2, wx2), (y1, ly1), (y2, ly2)] {
                        assert!(
                            (got - want).abs() < 1.0,
                            "{} at {rotate}°: {:?} for {:?}",
                            word.text,
                            (x1, y1, x2, y2),
                            (wx1, ly1, wx2, ly2)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn nothing_is_seen() {
        let (mut doc, id) = page(0);
        let before = open(&mut doc);
        apply_rewrite(&mut doc, id, (300.0, 400.0), &lines()).unwrap();
        let after = open(&mut doc);
        let render = |file: &poppler::Document| {
            let page = file.page(0).unwrap();
            let surface =
                gtk::cairo::ImageSurface::create(gtk::cairo::Format::Rgb24, 300, 400).unwrap();
            let cr = gtk::cairo::Context::new(&surface).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().unwrap();
            page.render(&cr);
            drop(cr);
            surface.take_data().unwrap().to_vec()
        };
        assert!(render(&before) == render(&after), "the layer draws nothing");
    }

    #[test]
    fn the_text_is_redacted_in_place() {
        let (mut doc, id) = page(0);
        apply_rewrite(&mut doc, id, (300.0, 400.0), &lines()).unwrap();
        // Over "Ωμέγα": the text interpreter understands the font, so the
        // word goes without the page becoming an image.
        let redaction = crate::redact::Redaction {
            rect: [110.0, 52.0, 170.0, 70.0],
            fill: [1.0; 3],
        };
        crate::redact::redact_in_place(&mut doc, id, (300.0, 400.0), &[redaction]).unwrap();
        let text = open(&mut doc).page(0).unwrap().text().unwrap().to_string();
        assert!(
            !text.contains("Ωμέγα") && text.contains("Größe") && text.contains("日本語"),
            "{text:?}"
        );
    }

    #[test]
    fn words_under_redactions_go() {
        let kept = without(
            &lines(),
            &[[100.0, 40.0, 175.0, 80.0], [0.0, 95.0, 300.0, 120.0]],
        );
        assert_eq!(kept.len(), 1);
        let words: Vec<&str> = kept[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["Größe", "日本語"]);
    }

    #[test]
    fn codes_are_code_points() {
        assert_eq!(codes("Aß"), [0, 0x41, 0, 0xdf]);
        assert_eq!(codes("😀"), [0xff, 0xfd]);
    }
}
