//! Flattening a page: replacing what it draws by an image of it, with the
//! redactions painted in. The fallback for pages `redact_in_place` cannot
//! safely edit, or whose edit fails `check::verify`: nothing of the
//! original content is left to recover text from.

use gtk::{cairo, gdk_pixbuf, glib};
use lopdf::{Dictionary, Document, ObjectId, Stream, dictionary};

use super::Redaction;
use super::cleanup::{Scope, clean_up};
use super::space::PageSpace;

/// Resolution of flattened pages.
const DPI: f64 = 300.0;
/// Pixels of a flattened page at most (a huge page gets less than `DPI`).
const MAX_PIXELS: f64 = 40e6;
/// The name the page's image goes by in its resources.
const IMAGE: &str = "MakulaPage";

/// Replace what page `id` of `doc` draws by an image of `original` (the
/// same page, opened with poppler) with `redactions` painted in. Its
/// annotations over the redactions go too, with their form fields, and so
/// does what else of the page could hold the text: its thumbnail, private
/// data of the application that made it, and the alternative and actual
/// text of its tags.
pub fn flatten_page(
    doc: &mut Document,
    id: ObjectId,
    original: &poppler::Page,
    redactions: &[Redaction],
) -> Result<(), String> {
    let error = |e: lopdf::Error| e.to_string();
    let space = PageSpace::of(doc, id, original.size())?;
    let image = render(original, redactions)?;
    let image = doc.add_object(image);
    let [a, b, c, d, e, f] = space.image_matrix();
    let content = format!("q {a:.4} {b:.4} {c:.4} {d:.4} {e:.4} {f:.4} cm /{IMAGE} Do Q");
    let content = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));

    let areas: Vec<[f64; 4]> = redactions
        .iter()
        .map(|r| space.to_user_rect(r.rect))
        .collect();
    clean_up(doc, id, &areas, Scope::Page)?;

    let page = doc.get_dictionary_mut(id).map_err(error)?;
    page.set("Contents", content);
    page.set(
        "Resources",
        dictionary! { "XObject" => dictionary! { IMAGE => image } },
    );
    // The thumbnail shows the old page; application data (Illustrator's,
    // say) can hold all of it; the transparency group and the structure
    // keys belonged to the old content.
    for key in ["Thumb", "PieceInfo", "Group", "StructParents"] {
        page.remove(key.as_bytes());
    }
    Ok(())
}

/// The page as an image XObject, at `DPI`, without its annotations (they
/// stay annotations), with `redactions` painted in.
fn render(page: &poppler::Page, redactions: &[Redaction]) -> Result<Stream, String> {
    let error = |e: cairo::Error| e.to_string();
    let (w, h) = page.size();
    let scale = (DPI / 72.0).min((MAX_PIXELS / (w * h).max(1.0)).sqrt());
    let width = (w * scale).ceil().max(1.0) as i32;
    let height = (h * scale).ceil().max(1.0) as i32;
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, width, height).map_err(error)?;
    {
        let cr = cairo::Context::new(&surface).map_err(error)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().map_err(error)?;
        cr.scale(scale, scale);
        page.render_full(&cr, false, poppler::RenderAnnotsFlags::NONE);
        for redaction in redactions {
            let [x1, y1, x2, y2] = redaction.rect;
            let [r, g, b] = redaction.fill;
            cr.set_source_rgb(r, g, b);
            cr.rectangle(x1, y1, x2 - x1, y2 - y1);
            cr.fill().map_err(error)?;
        }
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| e.to_string())?;
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for row in data.chunks(stride).take(height as usize) {
        // Rgb24 is native-endian 0xXXRRGGBB.
        for pixel in row[..width as usize * 4].as_chunks::<4>().0 {
            let value = u32::from_ne_bytes(*pixel);
            rgb.extend([(value >> 16) as u8, (value >> 8) as u8, value as u8]);
        }
    }
    Ok(encode(rgb, width, height))
}

/// `rgb` as an image XObject: lossless, unless JPEG is far smaller (a
/// photo, a scan).
fn encode(rgb: Vec<u8>, width: i32, height: i32) -> Stream {
    let dict = dictionary! {
        "Type" => "XObject", "Subtype" => "Image",
        "Width" => width, "Height" => height,
        "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
    };
    let jpeg = gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from(&rgb[..]),
        gdk_pixbuf::Colorspace::Rgb,
        false,
        8,
        width,
        height,
        width * 3,
    )
    .save_to_bufferv("jpeg", &[("quality", "92")])
    .ok();
    let mut lossless = Stream::new(dict.clone(), rgb);
    let _ = lossless.compress();
    match jpeg {
        Some(jpeg) if lossless.content.len() > 2 * jpeg.len() => {
            let mut dict = dict;
            dict.set("Filter", "DCTDecode");
            Stream::new(dict, jpeg)
        }
        _ => lossless,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::Object;

    use crate::search::find_on_page;

    /// A page offset in its media box, cropped, turned by `rotate`, with
    /// "secret" and "public" on it and a blue square; plus a second page.
    /// Returns the document and the first page.
    fn sample(rotate: i64) -> (Document, ObjectId) {
        let mut doc = Document::with_version("1.7");
        let tree = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let mut pages = Vec::new();
        for content in [
            "BT /F1 24 Tf 150 500 Td (secret) Tj ET BT /F1 24 Tf 150 200 Td (public) Tj ET \
             0 0 1 rg 300 300 50 50 re f",
            "BT /F1 24 Tf 150 500 Td (other) Tj ET",
        ] {
            let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
            pages.push(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => tree, "Contents" => content,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            }));
        }
        let kids: Vec<Object> = pages.iter().map(|&p| p.into()).collect();
        doc.objects.insert(
            tree,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => 2, "Rotate" => rotate,
                "MediaBox" => vec![100.into(), 50.into(), 500.into(), 650.into()],
                "CropBox" => vec![120.into(), 80.into(), 480.into(), 620.into()],
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        (doc, pages[0])
    }

    /// `doc` saved, and checked with qpdf (if it is installed).
    fn bytes(doc: &Document) -> Vec<u8> {
        let mut out = Vec::new();
        doc.clone().save_to(&mut out).unwrap();
        let path = std::env::temp_dir().join(format!(
            "makula-redact-{}-{:?}.pdf",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::write(&path, &out).unwrap();
        if let Ok(check) = std::process::Command::new("qpdf")
            .arg("--check")
            .arg(&path)
            .output()
        {
            let report = String::from_utf8_lossy(&check.stdout);
            assert!(
                check.status.success() && !report.contains("WARNING"),
                "{report}"
            );
        }
        let _ = std::fs::remove_file(path);
        out
    }

    fn open(bytes: &[u8]) -> poppler::Document {
        poppler::Document::from_bytes(&glib::Bytes::from(bytes), None).unwrap()
    }

    /// The page at 72 dpi without annotations: width, height, RGB rows.
    fn pixels(page: &poppler::Page) -> (usize, usize, Vec<[u8; 3]>) {
        let (w, h) = page.size();
        let (w, h) = (w.ceil() as i32, h.ceil() as i32);
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, w, h).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().unwrap();
            page.render_full(&cr, false, poppler::RenderAnnotsFlags::NONE);
        }
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let mut out = Vec::new();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let p = &data[y * stride + x * 4..][..4];
                let v = u32::from_ne_bytes([p[0], p[1], p[2], p[3]]);
                out.push([(v >> 16) as u8, (v >> 8) as u8, v as u8]);
            }
        }
        (w as usize, h as usize, out)
    }

    /// Where "secret" is, a little enlarged.
    fn secret(page: &poppler::Page) -> [f64; 4] {
        let found = find_on_page(page, "secret");
        let (x1, y1, x2, y2) = found[0].rects[0];
        [x1 - 2.0, y1 - 2.0, x2 + 2.0, y2 + 2.0]
    }

    /// Every stream of `bytes`, decompressed, run together.
    fn all_streams(bytes: &[u8]) -> Vec<u8> {
        let doc = Document::load_mem(bytes).unwrap();
        doc.objects
            .values()
            .filter_map(|o| o.as_stream().ok())
            .flat_map(|s| {
                s.decompressed_content()
                    .unwrap_or_else(|_| s.content.clone())
            })
            .collect()
    }

    #[test]
    fn the_text_under_a_redaction_is_gone_and_the_page_looks_the_same() {
        for rotate in [0, 90, 180, 270] {
            let (mut doc, page) = sample(rotate);
            let before = open(&bytes(&doc));
            let original = before.page(0).unwrap();
            let rect = secret(&original);
            let red = Redaction {
                rect,
                fill: [1.0, 0.0, 0.0],
            };
            flatten_page(&mut doc, page, &original, &[red]).unwrap();
            doc.prune_objects();
            let saved = bytes(&doc);

            let after = open(&saved);
            let flattened = after.page(0).unwrap();
            assert_eq!(flattened.size(), original.size(), "{rotate}°");
            let text = flattened.text().map(|t| t.to_string()).unwrap_or_default();
            assert!(text.trim().is_empty(), "{rotate}°: {text:?}");
            assert!(
                !all_streams(&saved).windows(6).any(|w| w == b"secret"),
                "{rotate}°"
            );
            // The other page is left alone.
            assert!(after.page(1).unwrap().text().unwrap().contains("other"));

            let (w, _, old) = pixels(&original);
            let (_, _, new) = pixels(&flattened);
            let at = |x: f64, y: f64| (y as usize) * w + x as usize;
            let center = at((rect[0] + rect[2]) / 2.0, (rect[1] + rect[3]) / 2.0);
            assert_eq!(
                new[center],
                [255, 0, 0],
                "{rotate}°: the redaction is filled"
            );
            // Elsewhere, the image matches the page it replaced.
            let mut differences = 0usize;
            let mut compared = 0usize;
            for (i, (a, b)) in old.iter().zip(&new).enumerate() {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                let near = x > rect[0] - 3.0
                    && x < rect[2] + 3.0
                    && y > rect[1] - 3.0
                    && y < rect[3] + 3.0;
                if near {
                    continue;
                }
                compared += 1;
                differences += a
                    .iter()
                    .zip(b)
                    .map(|(a, b)| a.abs_diff(*b) as usize)
                    .sum::<usize>();
            }
            let mean = differences as f64 / compared as f64 / 3.0;
            assert!(mean < 2.0, "{rotate}°: mean difference {mean}");
        }
    }

    #[test]
    fn annotations_fields_and_tags_over_a_redaction_go() {
        let (mut doc, page) = sample(0);
        let original_bytes = bytes(&doc);
        let original = open(&original_bytes).page(0).unwrap();
        let rect = secret(&original);
        // "secret" is at 150, 500 in user space: annotations there.
        let over = || vec![140.into(), 490.into(), 240.into(), 530.into()];
        let elsewhere = vec![140.into(), 190.into(), 240.into(), 230.into()];
        let note = doc.new_object_id();
        let popup = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Popup", "Parent" => note, "Rect" => vec![
                300.into(), 100.into(), 400.into(), 150.into(),
            ],
        });
        doc.objects.insert(
            note,
            Object::Dictionary(dictionary! {
                "Type" => "Annot", "Subtype" => "Text", "Rect" => over(),
                "Contents" => Object::string_literal("secret note"), "Popup" => popup,
            }),
        );
        let reply = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Text", "Rect" => elsewhere.clone(), "IRT" => note,
        });
        let link = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "Rect" => elsewhere,
        });
        let field = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "Rect" => over(),
            "T" => Object::string_literal("name"), "V" => Object::string_literal("secret value"),
        });
        doc.get_dictionary_mut(page).unwrap().set(
            "Annots",
            vec![
                note.into(),
                popup.into(),
                reply.into(),
                link.into(),
                field.into(),
            ],
        );
        // Tags with actual text, on this page and the other one.
        let root = doc.new_object_id();
        let other_page = doc.get_pages()[&2];
        let here = doc.add_object(dictionary! {
            "S" => "P", "P" => root, "Pg" => page, "K" => 0,
            "ActualText" => Object::string_literal("secret"),
        });
        let there = doc.add_object(dictionary! {
            "S" => "P", "P" => root, "Pg" => other_page, "K" => 0,
            "ActualText" => Object::string_literal("other"),
        });
        doc.objects.insert(
            root,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => vec![here.into(), there.into()],
            }),
        );
        let catalog = doc.catalog_mut().unwrap();
        catalog.set("StructTreeRoot", root);
        catalog.set("AcroForm", dictionary! { "Fields" => vec![field.into()] });

        flatten_page(
            &mut doc,
            page,
            &original,
            &[Redaction {
                rect,
                fill: [1.0; 3],
            }],
        )
        .unwrap();
        doc.prune_objects();
        let saved = bytes(&doc);
        let doc = Document::load_mem(&saved).unwrap();
        let page = doc.get_pages()[&1];
        let annotations: Vec<ObjectId> = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Annots")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_reference().unwrap())
            .collect();
        // The reply and the link stay, where they were; the note, its
        // pop-up and the field go.
        assert_eq!(annotations.len(), 2);
        let reply = doc.get_dictionary(annotations[0]).unwrap();
        assert!(!reply.has(b"IRT"));
        let link = doc.get_dictionary(annotations[1]).unwrap();
        assert_eq!(
            link.get(b"Rect").unwrap().as_array().unwrap()[1],
            Object::Integer(190)
        );
        let form = doc
            .catalog()
            .unwrap()
            .get(b"AcroForm")
            .unwrap()
            .as_dict()
            .unwrap();
        assert!(form.get(b"Fields").unwrap().as_array().unwrap().is_empty());
        let text = all_streams(&saved);
        assert!(!saved.windows(6).any(|w| w == b"secret"));
        assert!(!text.windows(6).any(|w| w == b"secret"));
        // The other page's tag keeps its text.
        assert!(saved.windows(5).any(|w| w == b"other"));
    }
}
