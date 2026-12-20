//! Opening images (PNG, JPEG, JPEG XL, TIFF, HEIC, and what else
//! gdk-pixbuf reads) as documents: each becomes a PDF of one page that
//! shows it, so everything Makula does with PDFs works on it too.
//!
//! A JPEG goes into the PDF as it is (PDFs hold JPEG data), so its quality
//! does not change. Other images are decoded with gdk-pixbuf: those stored
//! losslessly (PNG, TIFF, …) go in compressed losslessly, photos stored
//! lossily (HEIC, AVIF, JPEG XL, WebP) as a JPEG of high quality, which
//! keeps the PDF the size of a photo.

use gtk::gdk_pixbuf::{Pixbuf, PixbufLoader};
use gtk::gio;
use gtk::prelude::*;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};

/// The longest side of a page whose image does not state its resolution,
/// at most: A4, in points.
const MAX_SIDE: f64 = 842.0;
/// The resolution assumed for an image that states none, in pixels per
/// inch (a pixel a point), unless that makes the page too large.
const DEFAULT_DPI: f64 = 72.0;
/// The quality of JPEGs made of lossily stored photos.
const JPEG_QUALITY: &str = "90";

/// The MIME types of the images offered when opening files; others
/// gdk-pixbuf reads open too.
pub const MIME_TYPES: [&str; 6] = [
    "image/png",
    "image/jpeg",
    "image/jxl",
    "image/tiff",
    "image/heic",
    "image/heif",
];

/// Whether the file `name`, which starts with `start`, is an image (not
/// a PDF), by its content or else its name.
pub fn is_image(name: &str, start: &[u8]) -> bool {
    if start.starts_with(b"%PDF") {
        return false;
    }
    let (content_type, _) = gio::content_type_guess(Some(name), start);
    gio::content_type_get_mime_type(&content_type)
        .is_some_and(|mime| mime.starts_with("image/") && mime != "image/svg+xml")
}

/// A PDF of one page showing the image `bytes` (from the file `name`, for
/// its type).
pub fn to_pdf(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    convert(name, bytes).map(|(pdf, _)| pdf)
}

/// Like `to_pdf`, with the image's size in pixels as it is shown: width
/// and height, after turning it like a camera says.
pub fn convert(name: &str, bytes: &[u8]) -> Result<(Vec<u8>, (i32, i32)), String> {
    let pixbuf = decode(bytes)?;
    let (width, height) = (pixbuf.width(), pixbuf.height());
    let orientation = pixbuf
        .option("orientation")
        .and_then(|o| o.parse::<u8>().ok())
        .unwrap_or(1);
    // Orientations 5 to 8 turn it by a quarter.
    let shown = if (5..=8).contains(&orientation) {
        (height, width)
    } else {
        (width, height)
    };
    let dpi = resolution(&pixbuf);

    // A JPEG as it is, turned like a camera says with the page's rotation;
    // mirrored ones are decoded, as are those PDFs cannot hold as they are.
    let rotate = match orientation {
        1 => Some(0),
        3 => Some(180),
        6 => Some(90),
        8 => Some(270),
        _ => None,
    };
    if let (Some(rotate), Some(color_space)) = (rotate, jpeg_color_space(bytes)) {
        let image = Image {
            data: bytes.to_vec(),
            filter: Some("DCTDecode"),
            color_space,
            width,
            height,
            alpha: None,
        };
        // Its stored size, before it is turned.
        return Ok((page_pdf(image, dpi, rotate), shown));
    }

    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let lossy = matches!(
        mime_type(name, bytes).as_deref(),
        Some("image/heic" | "image/heif" | "image/avif" | "image/jxl" | "image/webp")
    );
    let image = if lossy && !has_transparency(&pixbuf) {
        let jpeg = pixbuf
            .save_to_bufferv("jpeg", &[("quality", JPEG_QUALITY)])
            .map_err(|e| format!("Could not convert the image: {}", e.message()))?;
        let color_space = jpeg_color_space(&jpeg).ok_or("Could not convert the image")?;
        Image {
            data: jpeg,
            filter: Some("DCTDecode"),
            color_space,
            width: pixbuf.width(),
            height: pixbuf.height(),
            alpha: None,
        }
    } else {
        raw(&pixbuf)
    };
    Ok((page_pdf(image, dpi, 0), shown))
}

/// The image `bytes`, decoded.
fn decode(bytes: &[u8]) -> Result<Pixbuf, String> {
    let failed = |e: gtk::glib::Error| format!("Could not read the image: {}", e.message());
    let loader = PixbufLoader::new();
    loader.write(bytes).map_err(failed)?;
    loader.close().map_err(failed)?;
    loader
        .pixbuf()
        .ok_or_else(|| "Could not read the image".to_owned())
}

fn mime_type(name: &str, bytes: &[u8]) -> Option<String> {
    let start = &bytes[..bytes.len().min(4096)];
    let (content_type, _) = gio::content_type_guess(Some(name), start);
    gio::content_type_get_mime_type(&content_type).map(|m| m.to_string())
}

/// The resolution `pixbuf` states, in pixels per inch, if it is
/// believable.
fn resolution(pixbuf: &Pixbuf) -> Option<(f64, f64)> {
    let read = |key: &str| {
        pixbuf
            .option(key)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|dpi| (30.0..=4800.0).contains(dpi))
    };
    let x = read("x-dpi")?;
    Some((x, read("y-dpi").unwrap_or(x)))
}

/// The color space of the JPEG `bytes` if a PDF can hold it as it is: 8
/// bits, gray or color (not CMYK, whose storage differs between programs).
fn jpeg_color_space(bytes: &[u8]) -> Option<&'static str> {
    if !bytes.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2;
    while at + 4 <= bytes.len() {
        if bytes[at] != 0xFF {
            return None;
        }
        let marker = bytes[at + 1];
        // Markers without a length.
        if marker == 0xFF {
            at += 1;
            continue;
        }
        if matches!(marker, 0x01 | 0xD0..=0xD7) {
            at += 2;
            continue;
        }
        let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        // A frame header (baseline, extended or progressive, Huffman-coded).
        if matches!(marker, 0xC0..=0xC2) {
            let header = bytes.get(at + 4..at + 2 + length)?;
            let (precision, components) = (*header.first()?, *header.get(5)?);
            return match (precision, components) {
                (8, 1) => Some("DeviceGray"),
                (8, 3) => Some("DeviceRGB"),
                _ => None,
            };
        }
        // Arithmetic coding, lossless, hierarchical: decode those.
        if matches!(marker, 0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF | 0xDA) {
            return None;
        }
        at += 2 + length;
    }
    None
}

fn has_transparency(pixbuf: &Pixbuf) -> bool {
    pixbuf.has_alpha() && pixels(pixbuf, &pixbuf.read_pixel_bytes()).any(|p| p[3] < 255)
}

/// The pixels of `pixbuf`, whose samples are `data`, row by row, each its
/// channels.
fn pixels<'a>(pixbuf: &Pixbuf, data: &'a [u8]) -> impl Iterator<Item = &'a [u8]> {
    let (width, height) = (pixbuf.width() as usize, pixbuf.height() as usize);
    let (stride, channels) = (pixbuf.rowstride() as usize, pixbuf.n_channels() as usize);
    (0..height).flat_map(move |y| {
        // The last row may be no longer than its pixels.
        let row = &data[y * stride..y * stride + width * channels];
        row.chunks_exact(channels)
    })
}

/// `pixbuf` as an image compressed losslessly: gray if it has no color,
/// with its transparency as a mask if it has any.
fn raw(pixbuf: &Pixbuf) -> Image {
    let bytes = pixbuf.read_pixel_bytes();
    let gray = pixels(pixbuf, &bytes).all(|p| p[0] == p[1] && p[1] == p[2]);
    let data: Vec<u8> = if gray {
        pixels(pixbuf, &bytes).map(|p| p[0]).collect()
    } else {
        pixels(pixbuf, &bytes)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect()
    };
    let alpha = has_transparency(pixbuf).then(|| pixels(pixbuf, &bytes).map(|p| p[3]).collect());
    Image {
        data,
        filter: None,
        color_space: if gray { "DeviceGray" } else { "DeviceRGB" },
        width: pixbuf.width(),
        height: pixbuf.height(),
        alpha,
    }
}

/// An image to put in a PDF: its samples, already encoded with `filter`,
/// or to compress (`None`).
struct Image {
    data: Vec<u8>,
    filter: Option<&'static str>,
    color_space: &'static str,
    width: i32,
    height: i32,
    /// Its transparency, a byte a pixel.
    alpha: Option<Vec<u8>>,
}

/// The size of the page for an image `width` × `height` pixels at `dpi`
/// (unknown: see `DEFAULT_DPI` and `MAX_SIDE`), in points.
fn page_size(width: i32, height: i32, dpi: Option<(f64, f64)>) -> (f64, f64) {
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    match dpi {
        Some((x, y)) => (width * 72.0 / x, height * 72.0 / y),
        None => {
            let scale = (72.0 / DEFAULT_DPI).min(MAX_SIDE / width.max(height));
            (width * scale, height * scale)
        }
    }
}

fn image_stream(image: &Image, doc: &mut Document) -> Stream {
    let mut dict = dictionary! {
        "Type" => "XObject",
        "Subtype" => "Image",
        "Width" => image.width,
        "Height" => image.height,
        "ColorSpace" => image.color_space,
        "BitsPerComponent" => 8,
    };
    if let Some(alpha) = &image.alpha {
        let mut mask = Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => image.width,
                "Height" => image.height,
                "ColorSpace" => "DeviceGray",
                "BitsPerComponent" => 8,
            },
            alpha.clone(),
        );
        let _ = mask.compress();
        dict.set("SMask", doc.add_object(mask));
    }
    match image.filter {
        Some(filter) => {
            dict.set("Filter", filter);
            Stream::new(dict, image.data.clone()).with_compression(false)
        }
        None => {
            let mut stream = Stream::new(dict, image.data.clone());
            let _ = stream.compress();
            stream
        }
    }
}

/// A PDF of one page filled by `image` at `dpi`, turned `rotate` degrees
/// clockwise.
fn page_pdf(image: Image, dpi: Option<(f64, f64)>, rotate: i64) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let (w, h) = page_size(image.width, image.height, dpi);
    let stream = image_stream(&image, &mut doc);
    let xobject = doc.add_object(stream);
    let content = format!("q {w:.4} 0 0 {h:.4} 0 0 cm /Im0 Do Q");
    let mut content = Stream::new(Dictionary::new(), content.into_bytes());
    let _ = content.compress();
    let content = doc.add_object(content);
    let tree = doc.new_object_id();
    let mut page = dictionary! {
        "Type" => "Page",
        "Parent" => tree,
        "MediaBox" => vec![0.into(), 0.into(), w.into(), h.into()],
        "Contents" => content,
        "Resources" => dictionary! { "XObject" => dictionary! { "Im0" => xobject } },
    };
    if rotate != 0 {
        page.set("Rotate", rotate);
    }
    let page = doc.add_object(page);
    doc.objects.insert(
        tree,
        Object::Dictionary(dictionary! {
            "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1,
        }),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
    doc.trailer.set("Root", catalog);
    let mut out = Vec::new();
    // Writing to memory does not fail.
    let _ = doc.save_to(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use gtk::gdk_pixbuf::Colorspace;
    use gtk::glib;

    use super::*;

    /// An image `width` × `height`, red on the left half, blue on the right;
    /// half transparent with `alpha`.
    fn picture(width: i32, height: i32, alpha: bool) -> Pixbuf {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, alpha, 8, width, height).unwrap();
        pixbuf.fill(0x0000_FFFF | if alpha { 0 } else { 0xFF });
        let red = Pixbuf::new(Colorspace::Rgb, alpha, 8, width / 2, height).unwrap();
        red.fill(0xFF00_00FF);
        red.copy_area(0, 0, width / 2, height, &pixbuf, 0, 0);
        if alpha {
            // The right half see-through: blue at no opacity.
            let clear = Pixbuf::new(Colorspace::Rgb, true, 8, width - width / 2, height).unwrap();
            clear.fill(0x0000_FF00);
            clear.copy_area(0, 0, width - width / 2, height, &pixbuf, width / 2, 0);
        }
        pixbuf
    }

    fn encoded(pixbuf: &Pixbuf, format: &str, options: &[(&str, &str)]) -> Vec<u8> {
        pixbuf.save_to_bufferv(format, options).unwrap()
    }

    /// The PDF's page: its size, and its image's dictionary and data.
    fn page_of(pdf: &[u8]) -> ((f64, f64), Dictionary, Vec<u8>, Option<i64>) {
        let doc = Document::load_mem(pdf).unwrap();
        let (_, &id) = doc.get_pages().iter().next().unwrap();
        let page = doc.get_dictionary(id).unwrap();
        let rotate = page.get(b"Rotate").and_then(Object::as_i64).ok();
        let resources = page.get(b"Resources").unwrap().as_dict().unwrap();
        let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
        let image_id = xobjects.get(b"Im0").unwrap().as_reference().unwrap();
        let image = doc.get_object(image_id).unwrap().as_stream().unwrap();
        let file = poppler::Document::from_bytes(&glib::Bytes::from(pdf), None).unwrap();
        let size = file.page(0).unwrap().size();
        (size, image.dict.clone(), image.content.clone(), rotate)
    }

    /// The color in the middle of the left and the right half of the page.
    fn halves(pdf: &[u8]) -> ([u8; 3], [u8; 3]) {
        let file = poppler::Document::from_bytes(&glib::Bytes::from(pdf), None).unwrap();
        let (w, h, pixels) = crate::export::render(&file.page(0).unwrap(), 1.0).unwrap();
        let at = |x: usize| {
            let i = 3 * ((h / 2) * w + x);
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        (at(w / 4), at(3 * w / 4))
    }

    fn close(a: [u8; 3], b: [u8; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 40)
    }

    const RED: [u8; 3] = [255, 0, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const WHITE: [u8; 3] = [255, 255, 255];

    #[test]
    fn a_png_becomes_a_page_its_size() {
        let png = encoded(
            &picture(600, 400, false),
            "png",
            &[("x-dpi", "300"), ("y-dpi", "300")],
        );
        assert!(is_image("scan.png", &png));
        let pdf = to_pdf("scan.png", &png).unwrap();
        let ((w, h), image, _, _) = page_of(&pdf);
        // 600 × 400 pixels at 300 dpi: 2 × 1⅓ inches.
        assert!(
            (w - 144.0).abs() < 0.01 && (h - 96.0).abs() < 0.01,
            "{w} × {h}"
        );
        assert_eq!(
            image.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );
        assert_eq!(
            image.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceRGB"
        );
        let (left, right) = halves(&pdf);
        assert!(close(left, RED) && close(right, BLUE), "{left:?} {right:?}");
    }

    #[test]
    fn a_jpeg_goes_in_as_it_is() {
        let jpeg = encoded(&picture(300, 200, false), "jpeg", &[("quality", "80")]);
        let pdf = to_pdf("photo.jpg", &jpeg).unwrap();
        let ((w, h), image, data, rotate) = page_of(&pdf);
        assert_eq!(
            image.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        assert_eq!(data, jpeg, "the very bytes");
        assert_eq!(rotate, None);
        // No resolution stated: a pixel a point.
        assert_eq!((w.round(), h.round()), (300.0, 200.0));
        let (left, right) = halves(&pdf);
        assert!(close(left, RED) && close(right, BLUE), "{left:?} {right:?}");
    }

    /// `jpeg` with an Exif orientation of `orientation`.
    fn oriented(jpeg: &[u8], orientation: u8) -> Vec<u8> {
        let mut exif = b"Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0".to_vec();
        exif.extend([orientation, 0, 0, 0, 0, 0, 0]);
        let mut out = jpeg[..2].to_vec();
        out.extend([0xFF, 0xE1]);
        out.extend(((exif.len() + 2) as u16).to_be_bytes());
        out.extend(exif);
        out.extend(&jpeg[2..]);
        out
    }

    #[test]
    fn a_turned_photo_is_shown_upright() {
        let jpeg = encoded(&picture(300, 200, false), "jpeg", &[("quality", "80")]);
        // Turned by the page, the JPEG untouched.
        for (orientation, degrees) in [(6, 90), (3, 180), (8, 270)] {
            let turned = oriented(&jpeg, orientation);
            let (_, _, data, rotate) = page_of(&to_pdf("photo.jpg", &turned).unwrap());
            assert_eq!(rotate, Some(degrees), "orientation {orientation}");
            assert_eq!(data, turned);
        }
        // Mirrored: decoded and turned, no rotation left to apply.
        let mirrored = oriented(&jpeg, 2);
        let pdf = to_pdf("photo.jpg", &mirrored).unwrap();
        let (_, image, _, rotate) = page_of(&pdf);
        assert_eq!(rotate, None);
        assert_eq!(
            image.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );
        let (left, right) = halves(&pdf);
        assert!(close(left, BLUE) && close(right, RED), "{left:?} {right:?}");
    }

    #[test]
    fn transparency_and_gray_are_kept() {
        let png = encoded(&picture(200, 100, true), "png", &[]);
        let pdf = to_pdf("logo.png", &png).unwrap();
        let (_, image, _, _) = page_of(&pdf);
        assert!(image.get(b"SMask").is_ok(), "a mask");
        let (left, right) = halves(&pdf);
        assert!(
            close(left, RED) && close(right, WHITE),
            "{left:?} {right:?}"
        );

        let gray = Pixbuf::new(Colorspace::Rgb, false, 8, 100, 100).unwrap();
        gray.fill(0x8080_80FF);
        let pdf = to_pdf("gray.tiff", &encoded(&gray, "tiff", &[])).unwrap();
        let (_, image, data, _) = page_of(&pdf);
        assert_eq!(
            image.get(b"ColorSpace").unwrap().as_name().unwrap(),
            b"DeviceGray"
        );
        assert!(data.len() < 1000, "compressed: {}", data.len());
    }

    #[test]
    fn a_large_image_without_resolution_fits_a4() {
        let png = encoded(&picture(4000, 3000, false), "png", &[]);
        let ((w, h), _, _, _) = page_of(&to_pdf("photo.png", &png).unwrap());
        assert!(
            (w - MAX_SIDE).abs() < 0.01 && (h - MAX_SIDE * 0.75).abs() < 0.01,
            "{w} × {h}"
        );
    }

    #[test]
    fn a_jpeg_xl_photo_becomes_a_jpeg() {
        let pixbuf = picture(300, 200, false);
        let rgb: Vec<u8> = pixels(&pixbuf, &pixbuf.read_pixel_bytes())
            .flatten()
            .copied()
            .collect();
        let jxl = crate::jxl::encode(300, 200, &rgb, 90.0).unwrap();
        let pdf = match to_pdf("photo.jxl", &jxl) {
            Ok(pdf) => pdf,
            Err(e) => return eprintln!("skipped: gdk-pixbuf reads no JPEG XL here ({e})"),
        };
        let (_, image, _, _) = page_of(&pdf);
        assert_eq!(
            image.get(b"Filter").unwrap().as_name().unwrap(),
            b"DCTDecode"
        );
        let (left, right) = halves(&pdf);
        assert!(close(left, RED) && close(right, BLUE), "{left:?} {right:?}");
    }

    #[test]
    fn pdfs_and_other_files_are_no_images() {
        assert!(!is_image("doc.pdf", b"%PDF-1.7\n"));
        assert!(!is_image("image.png", b"%PDF-1.7\n"), "the content counts");
        assert!(!is_image("notes.txt", b"just text"));
        assert!(to_pdf("broken.png", b"\x89PNG broken").is_err());
    }
}
