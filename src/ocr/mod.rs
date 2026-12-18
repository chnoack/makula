//! Text recognition (OCR) with Tesseract, for pages without text: their
//! text is recognized (`tesseract`) and laid over them as an invisible
//! text layer on saving (`layer`), so it can be searched, selected and
//! copied.
//!
//! Tesseract is run as a program, not linked: Makula works without it, and
//! only recognition needs it.

pub mod layer;
pub mod tesseract;

use std::path::PathBuf;
use std::sync::Arc;

use gtk::glib;

use crate::page::PageRef;
use crate::redact::Redaction;

/// Pixels per inch pages are rendered at for recognition: what Tesseract
/// reads best.
pub const DPI: f64 = 300.0;

/// A recognized word, in the page coordinates poppler uses (points from
/// the top-left corner of the page as its file shows it).
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    /// `[x1, y1, x2, y2]`.
    pub rect: [f64; 4],
}

/// A line of recognized words, in reading order.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    /// The line's box, `[x1, y1, x2, y2]`: it sets the words' height.
    pub rect: [f64; 4],
    pub words: Vec<Word>,
}

/// A file pages are recognized from.
pub enum Source {
    /// The document's own file, read when recognition starts.
    Path(PathBuf),
    /// An inserted file, as it was read then.
    Bytes(Arc<[u8]>),
}

/// A page to recognize: where it is, and the areas to redact on it, which
/// are painted over before recognition so nothing under them is read.
pub struct Job {
    pub page: PageRef,
    pub redactions: Vec<Redaction>,
}

/// Recognize the text of `jobs` in `languages` (Tesseract's names, such as
/// `deu`). `sources` are the files of their `PageRef`s, by number, each
/// with the password it was opened with. Returns the lines found, by page,
/// in the order of `jobs`.
pub fn recognize(
    sources: Vec<(Source, Option<String>)>,
    jobs: Vec<Job>,
    languages: &[String],
) -> Result<Vec<(PageRef, Vec<Line>)>, String> {
    // Rendered here, one after the other: poppler documents stay on one
    // thread. Tesseract, the slow part, then runs on several.
    let mut opened: Vec<Option<poppler::Document>> = Vec::new();
    let mut images = Vec::with_capacity(jobs.len());
    for job in &jobs {
        let file = job.page.file;
        if opened.len() <= file {
            opened.resize_with(file + 1, || None);
        }
        if opened[file].is_none() {
            let (source, password) = sources.get(file).ok_or("A file to recognize is missing")?;
            let bytes = match source {
                Source::Path(path) => glib::Bytes::from_owned(
                    std::fs::read(path).map_err(|e| format!("Could not read the document: {e}"))?,
                ),
                Source::Bytes(bytes) => glib::Bytes::from(&bytes[..]),
            };
            let document = poppler::Document::from_bytes(&bytes, password.as_deref())
                .map_err(|e| e.message().to_owned())?;
            opened[file] = Some(document);
        }
        let page = opened[file]
            .as_ref()
            .and_then(|d| d.page(job.page.index))
            .ok_or_else(|| format!("Page {} not found", job.page.index + 1))?;
        images.push(page_image(&page, &job.redactions)?);
    }
    let found = tesseract::recognize_all(&images, languages, DPI)?;
    let scale = 72.0 / DPI;
    Ok(jobs
        .iter()
        .zip(found)
        .map(|(job, lines)| {
            (
                job.page,
                lines.into_iter().map(|l| l.scaled(scale)).collect(),
            )
        })
        .collect())
}

/// `page` as Tesseract reads it: a PNG at `DPI`, with `redactions` painted
/// in their fill colors.
fn page_image(page: &poppler::Page, redactions: &[Redaction]) -> Result<Vec<u8>, String> {
    let scale = DPI / 72.0;
    let (width, height, mut pixels) = crate::export::render(page, scale)?;
    for redaction in redactions {
        let [x1, y1, x2, y2] = redaction.rect.map(|v| v * scale);
        let fill = redaction
            .fill
            .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
        let columns = (x1.floor().max(0.0) as usize)..(x2.ceil().min(width as f64) as usize);
        for y in (y1.floor().max(0.0) as usize)..(y2.ceil().min(height as f64) as usize) {
            for x in columns.clone() {
                let at = 3 * (y * width + x);
                pixels[at..at + 3].copy_from_slice(&fill);
            }
        }
    }
    crate::export::png(width, height, pixels)
}

impl Line {
    /// The line with its boxes scaled by `scale` (pixels → points).
    fn scaled(self, scale: f64) -> Line {
        Line {
            rect: self.rect.map(|v| v * scale),
            words: self
                .words
                .into_iter()
                .map(|w| Word {
                    text: w.text,
                    rect: w.rect.map(|v| v * scale),
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use gtk::{cairo, glib};

    use super::*;
    use crate::save::{self, Edits, Signatures};

    fn tesseract_with(languages: &[&str]) -> bool {
        tesseract::languages()
            .is_ok_and(|have| languages.iter().all(|l| have.iter().any(|h| h == l)))
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("makula-ocr-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A PDF whose one page (A5, 420 × 595 points) is only a picture of
    /// `lines` of text, as a scan is.
    fn scan(dir: &Path, lines: &[&str]) -> PathBuf {
        let (w, h) = (420.0, 595.0);
        let scale = 300.0 / 72.0;
        let image = cairo::ImageSurface::create(
            cairo::Format::Rgb24,
            (w * scale) as i32,
            (h * scale) as i32,
        )
        .unwrap();
        {
            let cr = cairo::Context::new(&image).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().unwrap();
            cr.scale(scale, scale);
            cr.set_source_rgb(0.0, 0.0, 0.0);
            cr.select_font_face(
                "DejaVu Serif",
                cairo::FontSlant::Normal,
                cairo::FontWeight::Normal,
            );
            cr.set_font_size(16.0);
            for (i, line) in lines.iter().enumerate() {
                cr.move_to(40.0, 80.0 + 30.0 * i as f64);
                cr.show_text(line).unwrap();
            }
        }
        let path = dir.join("scan.pdf");
        let pdf = cairo::PdfSurface::new(w, h, &path).unwrap();
        let cr = cairo::Context::new(&pdf).unwrap();
        cr.scale(1.0 / scale, 1.0 / scale);
        cr.set_source_surface(&image, 0.0, 0.0).unwrap();
        cr.paint().unwrap();
        cr.show_page().unwrap();
        drop(cr);
        pdf.finish();
        path
    }

    fn text_of(path: &Path) -> String {
        let file = poppler::Document::from_file(&glib::filename_to_uri(path, None).unwrap(), None)
            .unwrap();
        file.page(0)
            .unwrap()
            .text()
            .map(|t| t.to_string())
            .unwrap_or_default()
    }

    fn recognize_scan(path: &Path, redactions: Vec<Redaction>) -> Vec<Line> {
        let jobs = vec![Job {
            page: PageRef::own(0),
            redactions,
        }];
        let languages = ["deu".to_owned(), "eng".to_owned()];
        let mut found = recognize(
            vec![(Source::Path(path.to_owned()), None)],
            jobs,
            &languages,
        )
        .unwrap();
        found.remove(0).1
    }

    fn words(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .flat_map(|l| l.words.iter().map(|w| w.text.clone()))
            .collect()
    }

    fn word<'a>(lines: &'a [Line], text: &str) -> &'a Word {
        lines
            .iter()
            .flat_map(|l| &l.words)
            .find(|w| w.text == text)
            .unwrap_or_else(|| panic!("{text} not in {:?}", words(lines)))
    }

    #[test]
    fn a_scan_is_recognized_and_saved_with_its_text() {
        if !tesseract_with(&["deu", "eng"]) {
            eprintln!("skipped: no Tesseract with German and English");
            return;
        }
        let dir = folder("saved");
        let source = scan(
            &dir,
            &[
                "Die Größe der Übermaßtoleranz",
                "is written in English too.",
            ],
        );
        assert_eq!(text_of(&source).trim(), "", "a scan has no text");

        let lines = recognize_scan(&source, Vec::new());
        let found = words(&lines);
        for expected in ["Größe", "Übermaßtoleranz", "English"] {
            assert!(
                found.iter().any(|w| w == expected),
                "{expected} not in {found:?}"
            );
        }
        // Where it is: "Größe" on the first line, 80 points down.
        let [_, y1, _, y2] = word(&lines, "Größe").rect;
        assert!(y1 < 80.0 && y2 > 76.0, "{y1}..{y2}");

        // Saved, the text is there; the page looks the same.
        let target = dir.join("saved.pdf");
        let edits = Edits {
            ocr: vec![(PageRef::own(0), lines)],
            ..Edits::default()
        };
        save::save_as(&source, None, &edits, &target, None, Signatures::Keep).unwrap();
        let text = text_of(&target);
        assert!(
            text.contains("Größe") && text.contains("English"),
            "{text:?}"
        );
    }

    #[test]
    fn nothing_redacted_is_recognized_or_saved() {
        if !tesseract_with(&["deu", "eng"]) {
            eprintln!("skipped: no Tesseract with German and English");
            return;
        }
        let dir = folder("redacted");
        let source = scan(&dir, &["public secret words", "hidden line here"]);
        let lines = recognize_scan(&source, Vec::new());
        let secret = word(&lines, "secret").rect;
        let white = [1.0; 3];

        // Redacted before recognition: never read.
        let before = recognize_scan(
            &source,
            vec![Redaction {
                rect: secret,
                fill: white,
            }],
        );
        let found = words(&before);
        assert!(!found.iter().any(|w| w.contains("secret")), "{found:?}");
        assert!(found.iter().any(|w| w == "public"), "{found:?}");

        // Redacted after: left out of what is saved.
        let hidden = word(&lines, "hidden").rect;
        let target = dir.join("saved.pdf");
        let edits = Edits {
            redactions: vec![(
                PageRef::own(0),
                vec![Redaction {
                    rect: hidden,
                    fill: white,
                }],
            )],
            ocr: vec![(PageRef::own(0), lines.clone())],
            ..Edits::default()
        };
        save::save_as(&source, None, &edits, &target, None, Signatures::Keep).unwrap();
        let text = text_of(&target);
        assert!(
            !text.contains("hidden") && text.contains("secret"),
            "{text:?}"
        );

        // Redacted once saved: gone too. (The scan under it makes the page
        // an image, its recognized text with it.)
        let again = dir.join("again.pdf");
        let edits = Edits {
            redactions: vec![(
                PageRef::own(0),
                vec![Redaction {
                    rect: secret,
                    fill: white,
                }],
            )],
            ..Edits::default()
        };
        save::save_as(&target, None, &edits, &again, None, Signatures::Keep).unwrap();
        assert!(!text_of(&again).contains("secret"));
    }
}
