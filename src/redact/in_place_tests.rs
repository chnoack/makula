//! Removing text in place, checked as poppler sees it: synthetic one-page
//! PDFs covering specific scenarios (rotation, kerning and scaling,
//! composite fonts, marked content, drawings that must force a fallback to
//! flattening) are built, redacted with `redact_in_place`, and checked with
//! `verify`.

use gtk::glib;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream, dictionary};

use super::{Redaction, redact_in_place, verify};
use crate::page::PageRef;
use crate::save::{self, Edits, Signatures};
use crate::search::find_on_page;

/// Helvetica as `/F1`, without widths: one of the standard fonts.
fn helvetica() -> Dictionary {
    dictionary! { "Font" => dictionary! { "F1" => dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    }}}
}

/// A document of one page that draws `content`, its media box offset and
/// cropped, turned by `rotate`.
fn page(content: &str, resources: Dictionary, rotate: i64) -> (Document, ObjectId) {
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => tree, "Contents" => content, "Resources" => resources,
    });
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1, "Rotate" => rotate,
            "MediaBox" => vec![(-20).into(), 10.into(), 600.into(), 800.into()],
            "CropBox" => vec![0.into(), 20.into(), 590.into(), 790.into()],
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    (doc, page)
}

/// `doc` with `content` on page `id`.
pub(super) fn with_content(doc: &Document, id: ObjectId, content: &[u8]) -> Document {
    let mut doc = doc.clone();
    let content = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
    doc.get_dictionary_mut(id).unwrap().set("Contents", content);
    doc
}

fn open(doc: &Document) -> poppler::Document {
    let mut bytes = Vec::new();
    doc.clone().save_to(&mut bytes).unwrap();
    poppler::Document::from_bytes(&glib::Bytes::from_owned(bytes), None).unwrap()
}

/// Where `text` is on `page`, a little enlarged.
fn find(page: &poppler::Page, text: &str) -> [f64; 4] {
    let found = find_on_page(page, text);
    assert!(!found.is_empty(), "“{text}” not found");
    let (x1, y1, x2, y2) = found[0].rects[0];
    [x1 - 1.0, y1 - 1.0, x2 + 1.0, y2 + 1.0]
}

/// What redacting `rects` on the page of `doc` came to.
struct Outcome {
    /// The text left, if the page was edited in place and passed the check.
    text: Result<String, String>,
    /// Its content, decompressed.
    content: Vec<u8>,
}

/// Redact `rects` on page `id` of `doc` with `redact_in_place`, check the
/// result against `verify`, and report what text is left or why it failed.
fn redact(mut doc: Document, id: ObjectId, rects: &[[f64; 4]]) -> Outcome {
    let before = open(&doc);
    let original = before.page(0).unwrap();
    let redactions: Vec<Redaction> = rects
        .iter()
        .map(|&rect| Redaction {
            rect,
            fill: [0.2, 0.4, 0.6],
        })
        .collect();
    let in_place = match redact_in_place(&mut doc, id, original.size(), &redactions) {
        Ok(in_place) => in_place,
        Err(e) => {
            return Outcome {
                text: Err(e),
                content: Vec::new(),
            };
        }
    };
    let after = open(&doc);
    let edited = after.page(0).unwrap();
    let content = doc.get_page_content(id);
    let control = open(&with_content(&doc, id, &in_place.control));
    let control = control.page(0).unwrap();
    let text = verify(&edited, &control, &original, &redactions, &in_place.removed)
        .map(|()| edited.text().map(|t| t.to_string()).unwrap_or_default());
    Outcome { text, content }
}

/// Build a one-page document showing `content`, find `secret` on it, and
/// redact just that.
fn redact_text(content: &str, rotate: i64, secret: &str) -> Outcome {
    let (doc, id) = page(content, helvetica(), rotate);
    let rect = find(&open(&doc).page(0).unwrap(), secret);
    redact(doc, id, &[rect])
}

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

/// The letters of `text`, without spaces: poppler may split and order
/// words differently where text was removed.
fn letters(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[test]
fn only_the_text_under_a_redaction_goes() {
    for rotate in [0, 90, 180, 270] {
        let content = "BT /F1 20 Tf 72 700 Td (public secret public) Tj ET \
                       BT /F1 20 Tf 72 650 Td (next line) Tj ET";
        let outcome = redact_text(content, rotate, "secret");
        let text = outcome.text.unwrap_or_else(|e| panic!("{rotate}°: {e}"));
        let mut words = words(&text);
        words.sort_unstable();
        assert_eq!(words, ["line", "next", "public", "public"], "{rotate}°");
        assert!(!outcome.content.windows(6).any(|w| w == b"secret"));
    }
}

#[test]
fn spacing_kerning_and_scaling_keep_the_rest_in_place() {
    let content = "BT /F1 18 Tf 1.5 Tc 4 Tw 85 Tz 2 Ts 72 700 Td \
                   [(pub) -60 (lic sec) 120 (ret mo) 30 (re)] TJ ET";
    let text = redact_text(content, 0, "secret").text.unwrap();
    assert_eq!(letters(&text), "publicmore");
}

#[test]
fn turned_and_scaled_text() {
    let content = "q 0 1 -1 0 300 200 cm BT /F1 1 Tf 20 0 0 18 0 0 Tm \
                   (public secret public) Tj ET Q";
    let text = redact_text(content, 0, "secret").text.unwrap();
    assert_eq!(letters(&text), "publicpublic");
}

#[test]
fn next_line_operators() {
    let content = "BT /F1 16 Tf 20 TL 72 700 Td (first line) Tj (secret line) ' \
                   3 1 (more secret words) \" ET";
    let (doc, id) = page(content, helvetica(), 0);
    let original = open(&doc);
    let page = original.page(0).unwrap();
    let found = find_on_page(&page, "secret");
    assert_eq!(found.len(), 2);
    let rects: Vec<[f64; 4]> = found
        .iter()
        .map(|m| {
            let (x1, y1, x2, y2) = m.rects[0];
            [x1 - 1.0, y1 - 1.0, x2 + 1.0, y2 + 1.0]
        })
        .collect();
    let text = redact(doc, id, &rects).text.unwrap();
    assert_eq!(words(&text), ["first", "line", "line", "more", "words"]);
}

#[test]
fn invisible_text_goes_too() {
    // A scan's recognized text: invisible, over the image.
    let content = "BT 3 Tr /F1 20 Tf 72 700 Td (public secret) Tj ET";
    let text = redact_text(content, 0, "secret").text.unwrap();
    assert_eq!(words(&text), ["public"]);
}

#[test]
fn unbalanced_content_does_not_move_the_fill() {
    // The content leaves a transform and a text object open.
    let content = "q 1 0 0 1 30 -40 cm BT /F1 20 Tf 72 700 Td (public secret) Tj";
    let text = redact_text(content, 0, "secret").text.unwrap();
    assert_eq!(words(&text), ["public"]);
}

#[test]
fn actual_text_of_redacted_content_goes() {
    let content = "/Span <</MCID 0 /ActualText (the secret)>> BDC \
                   BT /F1 20 Tf 72 700 Td (public secret) Tj ET EMC \
                   /Span <</ActualText (kept)>> BDC BT /F1 20 Tf 72 600 Td (other) Tj ET EMC";
    // Where "secret" is: poppler finds the actual text instead.
    let plain = "BT /F1 20 Tf 72 700 Td (public secret) Tj ET";
    let (doc, _) = page(plain, helvetica(), 0);
    let rect = find(&open(&doc).page(0).unwrap(), "secret");
    let (doc, id) = page(content, helvetica(), 0);
    let outcome = redact(doc, id, &[rect]);
    assert_eq!(words(&outcome.text.unwrap()), ["public", "kept"]);
    let content = String::from_utf8_lossy(&outcome.content);
    assert!(!content.contains("the secret"), "{content}");
    assert!(content.contains("(kept)"));
}

#[test]
fn composite_fonts() {
    // Two bytes per character, the CID being the character's code.
    let hex = |s: &str| s.bytes().map(|b| format!("00{b:02x}")).collect::<String>();
    let content = format!(
        "BT /F1 20 Tf 72 700 Td <{}> Tj ET",
        hex("public secret public")
    );
    let (mut doc, id) = page(&content, dictionary! {}, 0);
    let to_unicode = doc.add_object(Stream::new(
        dictionary! {},
        b"/CIDInit /ProcSet findresource begin 12 dict begin begincmap \
          /CMapName /Identity def 1 begincodespacerange <0000> <FFFF> endcodespacerange \
          1 beginbfrange <0000> <00FF> <0000> endbfrange endcmap \
          CMapName currentdict /CMap defineresource pop end end"
            .to_vec(),
    ));
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type0", "BaseFont" => "Helvetica",
        "Encoding" => "Identity-H", "ToUnicode" => to_unicode,
        "DescendantFonts" => vec![dictionary! {
            "Type" => "Font", "Subtype" => "CIDFontType2", "BaseFont" => "Helvetica",
            "CIDSystemInfo" => dictionary! {
                "Registry" => Object::string_literal("Adobe"),
                "Ordering" => Object::string_literal("Identity"), "Supplement" => 0,
            },
            "DW" => 600, "W" => vec![32.into(), 32.into(), 300.into()],
            "FontDescriptor" => dictionary! {
                "Type" => "FontDescriptor", "FontName" => "Helvetica", "Flags" => 32,
                "FontBBox" => vec![0.into(), (-200).into(), 1000.into(), 900.into()],
                "ItalicAngle" => 0, "Ascent" => 900, "Descent" => -200,
                "CapHeight" => 700, "StemV" => 80,
            },
        }.into()],
    });
    doc.get_dictionary_mut(id).unwrap().set(
        "Resources",
        dictionary! { "Font" => dictionary! { "F1" => font } },
    );
    let rect = find(&open(&doc).page(0).unwrap(), "secret");
    let text = redact(doc, id, &[rect]).text.unwrap();
    assert_eq!(words(&text), ["public", "public"]);
}

#[test]
fn backgrounds_and_rules_stay_under_the_fill() {
    let content = "0.9 g 0 0 612 792 re f 0 G 72 695 m 400 695 l S \
                   0 g BT /F1 20 Tf 72 700 Td (public secret) Tj ET";
    let text = redact_text(content, 0, "secret").text.unwrap();
    assert_eq!(words(&text), ["public"]);
}

#[test]
fn anything_but_text_under_a_redaction_needs_flattening() {
    let text = "BT /F1 20 Tf 72 700 Td (public secret) Tj ET";
    let drawings = [
        // An image over the text…
        "q 300 0 0 40 60 690 cm BI /W 1 /H 1 /CS /G /BPC 8 ID \u{7f} EI Q",
        // …a drawing…
        "72 690 m 100 720 150 680 200 710 c S",
        // …a gradient filling the page.
        "/Sh1 sh",
        // Text in a font that is not understood.
        "BT /F2 20 Tf 200 700 Td (xx) Tj ET",
    ];
    for drawing in drawings {
        let content = format!("{text} {drawing}");
        let mut resources = helvetica();
        resources.set(
            "Shading",
            dictionary! { "Sh1" => dictionary! {
                "ShadingType" => 2, "ColorSpace" => "DeviceGray",
                "Coords" => vec![0.into(), 0.into(), 612.into(), 0.into()],
                "Function" => dictionary! {
                    "FunctionType" => 2, "Domain" => vec![0.into(), 1.into()],
                    "C0" => vec![0.into()], "C1" => vec![1.into()], "N" => 1,
                },
            }},
        );
        resources
            .get_mut(b"Font")
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("F2", dictionary! { "Subtype" => "Type3" });
        let (doc, id) = page(&content, resources, 0);
        let rect = find(&open(&doc).page(0).unwrap(), "secret");
        assert!(redact(doc, id, &[rect]).text.is_err(), "{drawing}");
    }
    // A barcode, bar by bar.
    let bars: String = (0..20)
        .map(|i| format!("{} 690 1 30 re f ", 72 + 3 * i))
        .collect();
    let (doc, id) = page(&format!("{text} {bars}"), helvetica(), 0);
    let rect = find(&open(&doc).page(0).unwrap(), "secret");
    let wide = [rect[0] - 80.0, rect[1], rect[2], rect[3]];
    assert!(redact(doc, id, &[wide]).text.is_err(), "bars");
    // An unmatched Q does not move the fill.
    let content = format!("{text} Q Q");
    assert!(redact_text(&content, 0, "secret").text.is_ok());

    // Elsewhere on the page, an image is no matter.
    let content = format!("{text} q 50 0 0 50 72 100 cm BI /W 1 /H 1 /CS /G /BPC 8 ID \u{7f} EI Q");
    assert!(redact_text(&content, 0, "secret").text.is_ok());
}

#[test]
fn the_check_finds_text_left_and_pages_changed() {
    let content = "BT /F1 20 Tf 72 700 Td (public secret) Tj ET";
    let (doc, _) = page(content, helvetica(), 0);
    let file = open(&doc);
    let original = file.page(0).unwrap();
    let rect = find(&original, "secret");
    let redaction = Redaction {
        rect,
        fill: [1.0; 3],
    };
    // Nothing removed: the text is still there.
    let error = verify(&original, &original, &original, &[redaction], &[]).unwrap_err();
    assert!(error.contains("text left"), "{error}");

    // Removed and filled, but the rest moved.
    let moved = "BT /F1 20 Tf 74 700 Td (public) Tj ET";
    let [x1, y1, x2, y2] = rect;
    let fill = format!("1 g {x1} {} {} {} re f", 790.0 - y2, x2 - x1, y2 - y1);
    let (doc, _) = page(&format!("{moved} {fill}"), helvetica(), 0);
    let file = open(&doc);
    let moved = file.page(0).unwrap();
    let error = verify(&moved, &original, &original, &[redaction], &[rect]).unwrap_err();
    assert!(error.contains("moved"), "{error}");
}

#[test]
fn saving_falls_back_to_an_image_where_needed() {
    // Two pages: text only, and text under an image.
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let mut kids = Vec::new();
    for content in [
        "BT /F1 20 Tf 72 700 Td (public secret) Tj ET",
        "BT /F1 20 Tf 72 700 Td (public secret) Tj ET \
         q 300 0 0 40 60 690 cm BI /W 1 /H 1 /CS /G /BPC 8 ID \u{7f} EI Q",
    ] {
        let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
        kids.push(Object::from(doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => tree, "Contents" => content,
            "Resources" => helvetica(),
        })));
    }
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => kids, "Count" => 2,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let path = std::env::temp_dir().join(format!("makula-redact-save-{}.pdf", std::process::id()));
    doc.save(&path).unwrap();

    let before = open(&doc);
    let redactions = (0..2)
        .map(|i| {
            let rect = find(&before.page(i).unwrap(), "secret");
            (
                PageRef::own(i),
                vec![Redaction {
                    rect,
                    fill: [1.0; 3],
                }],
            )
        })
        .collect();
    let edits = Edits {
        redactions,
        ..Edits::default()
    };
    let saved = save::save(&path, &edits, None, Signatures::Keep).unwrap();
    assert_eq!(saved.flattened, 1);
    let uri = glib::filename_to_uri(&path, None).unwrap();
    let after = poppler::Document::from_file(&uri, None).unwrap();
    let text = |i| {
        after
            .page(i)
            .unwrap()
            .text()
            .map(|t| t.to_string())
            .unwrap_or_default()
    };
    assert_eq!(words(&text(0)), ["public"]);
    assert_eq!(words(&text(1)), Vec::<&str>::new(), "flattened");
    let _ = std::fs::remove_file(path);
}
