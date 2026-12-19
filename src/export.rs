//! Saving pages as images: PNG, or JPEG XL.
//!
//! The pages are rendered from the document as saving would write it
//! (`save::edited`), so what was changed and not yet saved is in the
//! images too — above all, nothing under a redaction shows.

use std::path::{Path, PathBuf};

use crate::save::{self, Edits};
use gtk::{cairo, gdk_pixbuf, glib};

/// JPEG XL quality, as in `cjxl`: text stays sharp, at about half the size
/// of lossless.
const JPEG_XL_QUALITY: f32 = 75.0;
/// Pages with more pixels than this, at the resolution asked for, are not
/// rendered: about A4 at 1000 dpi.
const MAX_PIXELS: f64 = 100e6;

/// An image format pages can be saved in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Lossless.
    Png,
    /// Lossy, at `JPEG_XL_QUALITY`.
    JpegXl,
}

impl Format {
    /// The file name extension, without the dot.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Png => "png",
            Format::JpegXl => "jxl",
        }
    }
}

/// The files `count` pages saved as `target` go to: `target` itself for
/// one; for more, numbered after its stem, as `report-01.png`,
/// `report-02.png`, ….
pub fn file_names(target: &Path, count: usize) -> Vec<PathBuf> {
    if count == 1 {
        return vec![target.to_owned()];
    }
    let stem = target.file_stem().unwrap_or_default().to_string_lossy();
    let extension = target
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let width = count.to_string().len().max(2);
    (1..=count)
        .map(|n| target.with_file_name(format!("{stem}-{n:0width$}{extension}")))
        .collect()
}

/// Save `pages` (positions in the edited document, from 0) of the PDF at
/// `source` with its unsaved `edits` as images in `format`, `dpi` pixels
/// per inch, to `file_names(target, pages.len())`. `password` opens
/// `source` if it is encrypted. Returns the files written.
pub fn export(
    source: &Path,
    password: Option<&str>,
    edits: &Edits,
    pages: &[i32],
    dpi: f64,
    format: Format,
    target: &Path,
) -> Result<Vec<PathBuf>, String> {
    let pdf = save::edited(source, password, edits)?;
    let document = poppler::Document::from_bytes(&glib::Bytes::from_owned(pdf), password)
        .map_err(|e| e.message().to_owned())?;
    let files = file_names(target, pages.len());
    for (&position, file) in pages.iter().zip(&files) {
        let page = crate::page::poppler_page(&document, position)
            .ok_or_else(|| format!("Page {} not found", position + 1))?;
        let (width, height, pixels) = render(&page, dpi / 72.0)?;
        let bytes = match format {
            Format::Png => png(width, height, pixels)?,
            Format::JpegXl => crate::jxl::encode(width, height, &pixels, JPEG_XL_QUALITY)?,
        };
        let (path, permissions) = save::writable_target(file)?;
        save::write_atomically(&path, &bytes, permissions)?;
    }
    Ok(files)
}

/// `page` on white at `scale` pixels per point, as RGB rows: width,
/// height, pixels.
pub(crate) fn render(page: &poppler::Page, scale: f64) -> Result<(usize, usize, Vec<u8>), String> {
    let (w, h) = page.size();
    let (width, height) = ((w * scale).round().max(1.0), (h * scale).round().max(1.0));
    if width * height > MAX_PIXELS {
        return Err("A page is too large to save at this resolution".into());
    }
    let (width, height) = (width as usize, height as usize);
    let error = |e: cairo::Error| e.to_string();
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, width as i32, height as i32)
            .map_err(error)?;
    {
        let cr = cairo::Context::new(&surface).map_err(error)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().map_err(error)?;
        cr.scale(width as f64 / w, height as f64 / h);
        page.render(&cr);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| e.to_string())?;
    let mut pixels = Vec::with_capacity(width * height * 3);
    for row in data.chunks(stride).take(height) {
        // Each pixel a native-endian 0xXXRRGGBB.
        for pixel in row[..4 * width].as_chunks::<4>().0 {
            let value = u32::from_ne_bytes(*pixel);
            pixels.extend([(value >> 16) as u8, (value >> 8) as u8, value as u8]);
        }
    }
    Ok((width, height, pixels))
}

pub(crate) fn png(width: usize, height: usize, pixels: Vec<u8>) -> Result<Vec<u8>, String> {
    let pixbuf = gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from_owned(pixels),
        gdk_pixbuf::Colorspace::Rgb,
        false,
        8,
        width as i32,
        height as i32,
        3 * width as i32,
    );
    pixbuf
        .save_to_bufferv("png", &[])
        .map_err(|e| e.message().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::PageRef;
    use crate::redact::Redaction;

    /// A two-page PDF (300 × 400 points), with black text near the top
    /// left of each.
    fn sample(name: &str) -> PathBuf {
        let path = folder(name).join("sample.pdf");
        let surface = cairo::PdfSurface::new(300.0, 400.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        cr.set_font_size(30.0);
        for text in ["one", "two"] {
            cr.move_to(40.0, 60.0);
            cr.show_text(text).unwrap();
            cr.show_page().unwrap();
        }
        surface.finish();
        path
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("makula-export-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Width, height and RGB pixels of an image file GdkPixbuf reads.
    fn read(path: &Path) -> (i32, i32, Vec<u8>) {
        let pixbuf = gdk_pixbuf::Pixbuf::from_file(path).unwrap();
        assert_eq!(pixbuf.n_channels(), 3, "{path:?}");
        let (w, stride) = (pixbuf.width() as usize, pixbuf.rowstride() as usize);
        let bytes = pixbuf.read_pixel_bytes();
        let pixels = bytes
            .chunks(stride)
            .take(pixbuf.height() as usize)
            .flat_map(|row| row[..3 * w].to_vec())
            .collect();
        (pixbuf.width(), pixbuf.height(), pixels)
    }

    #[test]
    fn numbered_names_for_several_pages() {
        let target = Path::new("/tmp/report.png");
        assert_eq!(file_names(target, 1), [PathBuf::from("/tmp/report.png")]);
        let names = file_names(target, 3);
        assert_eq!(names[0], PathBuf::from("/tmp/report-01.png"));
        assert_eq!(names[2], PathBuf::from("/tmp/report-03.png"));
        let many = file_names(Path::new("pages.jxl"), 120);
        assert_eq!(many[0], PathBuf::from("pages-001.jxl"));
        assert_eq!(many[119], PathBuf::from("pages-120.jxl"));
    }

    #[test]
    fn pages_are_saved_as_edited() {
        let source = sample("edited");
        let red = [1.0, 0.0, 0.0];
        // The first page turned, the second redacted where its text is.
        let edits = Edits {
            rotations: vec![(PageRef::own(0), 90)],
            redactions: vec![(
                PageRef::own(1),
                vec![Redaction {
                    rect: [30.0, 30.0, 150.0, 70.0],
                    fill: red,
                }],
            )],
            ..Edits::default()
        };
        let target = folder("edited").join("page.png");
        let files = export(&source, None, &edits, &[0, 1], 144.0, Format::Png, &target).unwrap();
        assert_eq!(files, file_names(&target, 2));

        // Twice the points at 144 dpi; the first page on its side.
        let (w, h, _) = read(&files[0]);
        assert_eq!((w, h), (800, 600));
        let (w, h, pixels) = read(&files[1]);
        assert_eq!((w, h), (600, 800));
        let at = |x: usize, y: usize| &pixels[3 * (y * w as usize + x)..][..3];
        // Under the redaction: red, nothing of the text; elsewhere white.
        for y in (70..130).step_by(4) {
            for x in (70..290).step_by(4) {
                assert_eq!(at(x, y), [255, 0, 0], "at {x}, {y}");
            }
        }
        assert_eq!(at(500, 700), [255, 255, 255]);
        // The text on the first page is there, unredacted.
        let (_, _, turned) = read(&files[0]);
        assert!(turned.chunks(3).any(|p| p == [0, 0, 0]));
    }

    #[test]
    fn jpeg_xl_is_close_and_smaller() {
        let source = sample("jxl");
        let dir = folder("jxl");
        let edits = Edits::default();
        let png = export(
            &source,
            None,
            &edits,
            &[1],
            150.0,
            Format::Png,
            &dir.join("p.png"),
        )
        .unwrap();
        let jxl = export(
            &source,
            None,
            &edits,
            &[1],
            150.0,
            Format::JpegXl,
            &dir.join("p.jxl"),
        )
        .unwrap();
        let bytes = std::fs::read(&jxl[0]).unwrap();
        assert_eq!(&bytes[..2], [0xff, 0x0a], "a JPEG XL codestream");
        assert!(bytes.len() < std::fs::read(&png[0]).unwrap().len());
        // Decoded with the reference decoder, where there is one: close to
        // the PNG, the text still black on white.
        let decoded = dir.join("decoded.png");
        let djxl = std::process::Command::new("djxl")
            .arg(&jxl[0])
            .arg(&decoded)
            .output();
        if djxl.is_ok_and(|out| out.status.success()) {
            let (w, h, lossy) = read(&decoded);
            let (pw, ph, exact) = read(&png[0]);
            assert_eq!((w, h), (pw, ph));
            let error: u64 = lossy
                .iter()
                .zip(&exact)
                .map(|(&a, &b)| u64::from(a.abs_diff(b)))
                .sum();
            assert!(
                error as f64 / (exact.len() as f64) < 2.0,
                "mean error {error}"
            );
            assert!(
                lossy.chunks(3).any(|p| p.iter().all(|&c| c < 40)),
                "dark text"
            );
        }
    }
}
