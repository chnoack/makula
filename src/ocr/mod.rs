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
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use gtk::glib;

use crate::page::PageRef;
use crate::redact::{PageText, Redaction, page_text};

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

/// The text recognized on a page.
#[derive(Debug, Clone, PartialEq)]
pub struct Recognized {
    pub lines: Vec<Line>,
    /// The text the page has in its file goes: it is replaced.
    pub replace: bool,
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

/// How a recognition goes, shared with whoever waits for it: the pages
/// done so far, and whether to give up.
#[derive(Debug, Default)]
pub struct Progress {
    total: AtomicUsize,
    done: AtomicUsize,
    cancel: AtomicBool,
}

impl Progress {
    /// The pages to recognize, once known; 0 until then.
    pub fn total(&self) -> usize {
        self.total.load(Ordering::Relaxed)
    }

    pub fn set_total(&self, total: usize) {
        self.total.store(total, Ordering::Relaxed);
    }

    /// The pages recognized so far.
    pub fn done(&self) -> usize {
        self.done.load(Ordering::Relaxed)
    }

    /// Give up: the Tesseracts running stop, and `recognize` fails with
    /// `tesseract::CANCELLED`.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

/// Recognize the pages of `jobs` in `languages`, each page from file
/// `job.page.file` of `sources` (0 the document's own, then its imports,
/// each with its password): the lines found on each, in poppler's page
/// coordinates, in the order of `jobs`. Counts the pages done in
/// `progress`, and stops once it is cancelled.
pub fn recognize(
    sources: Vec<(Source, Option<String>)>,
    jobs: Vec<Job>,
    languages: &[String],
    progress: &Progress,
) -> Result<Vec<(PageRef, Vec<Line>)>, String> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(jobs.len().max(1));
    // Pages are rendered here, one after the other (poppler documents stay
    // on one thread), a few ahead of the Tesseracts that read them, each on
    // a thread of its own.
    let (images, queue) = mpsc::sync_channel::<(usize, Vec<u8>)>(workers);
    let queue = Mutex::new(queue);
    let results: Mutex<Vec<Option<Vec<Line>>>> = Mutex::new(vec![None; jobs.len()]);
    let failure: Mutex<Option<String>> = Mutex::new(None);
    let fail = |message: String| {
        if let Ok(mut failure) = failure.lock() {
            failure.get_or_insert(message);
        }
        // Everyone else stops too.
        progress.cancel();
    };
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let next = queue.lock().ok().and_then(|q| q.recv().ok());
                    let Some((i, image)) = next else {
                        break;
                    };
                    match tesseract::recognize(&image, languages, DPI, &progress.cancel) {
                        Ok(lines) => {
                            if let Ok(mut results) = results.lock() {
                                results[i] = Some(lines);
                            }
                            progress.done.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(message) => return fail(message),
                    }
                }
            });
        }
        let mut opened: Vec<Option<poppler::Document>> = Vec::new();
        'pages: for (i, job) in jobs.iter().enumerate() {
            if progress.cancelled() {
                break;
            }
            let mut page = match render_job(&sources, &mut opened, job) {
                Ok(image) => (i, image),
                Err(message) => {
                    fail(message);
                    break;
                }
            };
            // Waiting for a worker, but not for ever: they may all have
            // stopped.
            loop {
                match images.try_send(page) {
                    Ok(()) => break,
                    Err(mpsc::TrySendError::Full(back)) if !progress.cancelled() => {
                        page = back;
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break 'pages,
                }
            }
        }
        // The workers end once the queue is empty.
        drop(images);
    });
    if let Some(message) = failure.into_inner().ok().flatten() {
        return Err(message);
    }
    if progress.cancelled() {
        return Err(tesseract::CANCELLED.into());
    }
    let scale = 72.0 / DPI;
    let results = results.into_inner().map_err(|_| "Recognition failed")?;
    Ok(jobs
        .iter()
        .zip(results)
        .map(|(job, lines)| {
            let lines = lines.unwrap_or_default();
            (
                job.page,
                lines.into_iter().map(|l| l.scaled(scale)).collect(),
            )
        })
        .collect())
}

/// Which of `pages` (in files `sources`, as for `recognize`) have only
/// invisible text, such as an earlier recognition left on a scan, or none:
/// text recognized on them can replace theirs without the page changing.
pub fn replaceable(
    sources: &[(Source, Option<String>)],
    pages: &[PageRef],
) -> Result<Vec<bool>, String> {
    let mut result = Vec::with_capacity(pages.len());
    each_text(sources, pages, |text| {
        result.push(text != PageText::Other);
        true
    })?;
    Ok(result)
}

/// Whether any of `pages` has text that text recognized on it could
/// replace: only invisible text. Stops at the first.
pub fn has_replaceable_text(
    sources: &[(Source, Option<String>)],
    pages: &[PageRef],
) -> Result<bool, String> {
    let mut found = false;
    each_text(sources, pages, |text| {
        found = text == PageText::Invisible;
        !found
    })?;
    Ok(found)
}

/// Call `each` with the text of each of `pages`, in order, while it
/// returns true.
fn each_text(
    sources: &[(Source, Option<String>)],
    pages: &[PageRef],
    mut each: impl FnMut(PageText) -> bool,
) -> Result<(), String> {
    let mut files: Vec<Option<(lopdf::Document, Vec<lopdf::ObjectId>)>> = Vec::new();
    for page in pages {
        let file = page.file;
        if files.len() <= file {
            files.resize_with(file + 1, || None);
        }
        if files[file].is_none() {
            let (source, password) = sources.get(file).ok_or("A file to recognize is missing")?;
            let bytes = match source {
                Source::Path(path) => {
                    std::fs::read(path).map_err(|e| format!("Could not read the document: {e}"))?
                }
                Source::Bytes(bytes) => bytes.to_vec(),
            };
            let doc = crate::save::load(&bytes, password.as_deref())?;
            let ids = crate::save::page_ids(&doc);
            files[file] = Some((doc, ids));
        }
        let text = files[file]
            .as_ref()
            .and_then(|(doc, ids)| Some(page_text(doc, *ids.get(page.index as usize)?)))
            .unwrap_or(PageText::Other);
        if !each(text) {
            break;
        }
    }
    Ok(())
}

/// The image of `job`'s page to recognize, opening its file in `opened`
/// (by file number) the first time.
fn render_job(
    sources: &[(Source, Option<String>)],
    opened: &mut Vec<Option<poppler::Document>>,
    job: &Job,
) -> Result<Vec<u8>, String> {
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
        .and_then(|d| crate::page::poppler_page(d, job.page.index))
        .ok_or_else(|| format!("Page {} not found", job.page.index + 1))?;
    page_image(&page, &job.redactions)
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
        let progress = Progress::default();
        let sources = vec![(Source::Path(path.to_owned()), None)];
        let mut found = recognize(sources, jobs, &languages, &progress).unwrap();
        assert_eq!(progress.done(), 1);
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

    fn kept(lines: Vec<Line>) -> Recognized {
        Recognized {
            lines,
            replace: false,
        }
    }

    fn one_word(text: &str, rect: [f64; 4]) -> Vec<Line> {
        vec![Line {
            rect,
            words: vec![Word {
                text: text.to_owned(),
                rect,
            }],
        }]
    }

    fn save(source: &Path, target: &Path, ocr: Vec<(PageRef, Recognized)>) -> save::Saved {
        let edits = Edits {
            ocr,
            ..Edits::default()
        };
        save::save_as(source, None, &edits, target, None, Signatures::Keep).unwrap()
    }

    #[test]
    fn only_a_scans_text_is_replaced() {
        let dir = folder("replaced");
        let page = PageRef::own(0);
        let new = |text: &str| {
            let lines = one_word(text, [40.0, 66.0, 140.0, 82.0]);
            (
                page,
                Recognized {
                    lines,
                    replace: true,
                },
            )
        };
        let sources = |path: &Path| vec![(Source::Path(path.to_owned()), None)];

        // A scan recognized before: its text can be replaced.
        let scan = scan(&dir, &["Words in a picture"]);
        let first = dir.join("first.pdf");
        save(
            &scan,
            &first,
            vec![(page, kept(one_word("earlier", [40.0, 66.0, 140.0, 82.0])))],
        );
        assert_eq!(replaceable(&sources(&first), &[page]), Ok(vec![true]));
        // Text to replace, so the dialog offers it; none on a scan without.
        assert_eq!(has_replaceable_text(&sources(&first), &[page]), Ok(true));
        assert_eq!(has_replaceable_text(&sources(&scan), &[page]), Ok(false));
        assert_eq!(replaceable(&sources(&scan), &[page]), Ok(vec![true]));
        let replaced = dir.join("replaced.pdf");
        let saved = save(&first, &replaced, vec![new("anew")]);
        assert_eq!(saved.not_replaced, 0);
        assert_eq!(text_of(&replaced).trim(), "anew");
        // The page itself is untouched, and the old text not just hidden.
        let image = |path: &Path| {
            let file =
                poppler::Document::from_file(&glib::filename_to_uri(path, None).unwrap(), None)
                    .unwrap();
            crate::export::render(&file.page(0).unwrap(), 1.0).unwrap()
        };
        assert!(image(&first) == image(&replaced), "the page changed");
        // "earl" as the layer writes it: code points, in hex.
        let holds_earlier = |path: &Path| {
            let doc = lopdf::Document::load(path).unwrap();
            let old = b"00650061007200";
            doc.objects
                .values()
                .filter_map(|o| o.as_stream().ok())
                .any(|s| {
                    let content = s.get_plain_content().unwrap_or_else(|_| s.content.clone());
                    content
                        .windows(old.len())
                        .any(|w| w.eq_ignore_ascii_case(old))
                })
        };
        assert!(holds_earlier(&first));
        assert!(
            !holds_earlier(&replaced),
            "the old text is still in the file"
        );

        // A page with visible text: neither recognized nor saved over.
        let source = dir.join("text.pdf");
        {
            let pdf = cairo::PdfSurface::new(300.0, 200.0, &source).unwrap();
            let cr = cairo::Context::new(&pdf).unwrap();
            cr.set_font_size(14.0);
            cr.move_to(20.0, 50.0);
            cr.show_text("visible words").unwrap();
            cr.show_page().unwrap();
            drop(cr);
            pdf.finish();
        }
        assert_eq!(replaceable(&sources(&source), &[page]), Ok(vec![false]));
        assert_eq!(has_replaceable_text(&sources(&source), &[page]), Ok(false));
        // In a document of both, the scan counts: its page is the second.
        let both = vec![
            (Source::Path(source.clone()), None),
            (Source::Path(first.clone()), None),
        ];
        let pages = [page, PageRef { file: 1, index: 0 }];
        assert_eq!(has_replaceable_text(&both, &pages), Ok(true));
        let target = dir.join("kept.pdf");
        let saved = save(&source, &target, vec![new("anew")]);
        assert_eq!(saved.not_replaced, 1);
        assert_eq!(text_of(&target).trim(), "visible words");
        assert!(image(&source) == image(&target), "the page changed");
    }

    #[test]
    fn recognition_can_be_cancelled() {
        if !tesseract_with(&["deu", "eng"]) {
            eprintln!("skipped: no Tesseract with German and English");
            return;
        }
        let dir = folder("cancelled");
        let source = scan(&dir, &["Ein Text, der nie zu Ende gelesen wird"]);
        let jobs = || {
            (0..4)
                .map(|_| Job {
                    page: PageRef::own(0),
                    redactions: Vec::new(),
                })
                .collect::<Vec<_>>()
        };
        let languages = ["deu".to_owned(), "eng".to_owned()];
        let sources = || vec![(Source::Path(source.clone()), None)];

        // Cancelled before: nothing runs.
        let progress = Progress::default();
        progress.cancel();
        let result = recognize(sources(), jobs(), &languages, &progress);
        assert_eq!(result, Err(tesseract::CANCELLED.to_owned()));

        // Cancelled while Tesseract runs: it is stopped.
        let progress = Progress::default();
        let start = std::time::Instant::now();
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(300));
                progress.cancel();
            });
            recognize(sources(), jobs(), &languages, &progress)
        });
        assert_eq!(result, Err(tesseract::CANCELLED.to_owned()));
        assert!(start.elapsed().as_secs_f64() < 2.0, "{:?}", start.elapsed());
        assert!(progress.done() < 4);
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
            ocr: vec![(PageRef::own(0), kept(lines))],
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
            ocr: vec![(PageRef::own(0), kept(lines.clone()))],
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
