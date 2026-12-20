//! The document model behind an open PDF: the poppler document, page order,
//! rotations, redactions and undo history. `files.rs` builds one on open and
//! on reload after saving; `navigation.rs` and `redact.rs` mutate it as the
//! user turns, reorders or redacts pages; `save.rs` reads `edits()` to write
//! the changes back out.

use adw::prelude::*;
use gtk::{gio, glib};

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::forms;
use crate::highlight::Highlight;
use crate::links::{self, Link};
use crate::markup::Markup;
use crate::ocr;
use crate::page::{PageRef, poppler_page};
use crate::redact::Redaction;
use crate::rotation::Rotation;
use crate::save::{Edits, Import};
use crate::worker::Worker;

/// An open PDF and everything about it that has not been saved yet: its
/// imports, page order, rotations, redactions and undo history.
pub(super) struct OpenDocument {
    /// The PDF shown: for an image, the PDF made of it (see `image`).
    pub(super) file: gio::File,
    /// The image this document was made of, if it was one.
    pub(super) image: Option<Converted>,
    pub(super) document: poppler::Document,
    /// Files whose pages were imported into the document: file 1, 2, … in
    /// `PageRef`s.
    pub(super) imports: Vec<Imported>,
    pub(super) name: String,
    /// The pages shown, in order: deleted and moved pages until saved.
    pub(super) pages: PageOrder,
    /// The page on screen.
    pub(super) current: PageRef,
    /// `current`, kept alive so poppler can cache its text layout.
    pub(super) page: poppler::Page,
    /// Extra rotation of pages, set with r / l / R / L; unrotated pages are
    /// left out.
    pub(super) rotations: HashMap<PageRef, Rotation>,
    /// Areas to redact on saving, in the order they were drawn.
    pub(super) redactions: Vec<(PageRef, Redaction)>,
    /// Text highlighted in yellow, permanently, on saving.
    pub(super) highlights: Vec<(PageRef, Highlight)>,
    /// Rectangles marked with a colored border, permanently, on saving.
    pub(super) markups: Vec<(PageRef, Markup)>,
    /// Text recognized on pages, laid over them on saving.
    /// The last entry for a page counts: recognizing it again (replacing
    /// its text) adds one.
    ocr: Vec<(PageRef, ocr::Recognized)>,
    /// Form fields filled in, in order: `(page of the own file, field id,
    /// value)`; the last for a field counts.
    fields: Vec<(i32, i32, forms::Value)>,
    /// What the fields filled in held before.
    field_originals: HashMap<(i32, i32), forms::Value>,
    /// That text as it will be saved, on blank pages of its own, with the
    /// index of each page's: what is selected and searched on those pages
    /// until then.
    twin: Option<(poppler::Document, Vec<(PageRef, i32)>)>,
    /// What undo takes back, the last change last.
    history: Vec<Change>,
    /// The password the document was opened with (encrypted PDFs only),
    /// kept in memory for saving and reloading.
    pub(super) password: Option<String>,
    /// Whether the document has a table of contents.
    pub(super) has_outline: bool,
    /// The page facing `current` in two-page view, kept to lay out and
    /// draw it without loading it again.
    facing: RefCell<Option<(PageRef, poppler::Page)>>,
    /// The links of `current`, read when first asked for.
    links: RefCell<Option<(PageRef, Vec<Link>)>>,
    /// Where links were followed from, the latest last: the page and how
    /// far it was scrolled down, for going back.
    pub(super) back: Vec<(PageRef, f64)>,
    /// Renders the page on screen.
    pub(super) view: Worker,
    /// Renders thumbnails and searches, so neither holds up the page.
    pub(super) background: Worker,
}

/// A change undo can take back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    /// Pages deleted, moved or inserted (`PageOrder` has the details).
    Pages,
    /// The last of `redactions` added.
    Redaction,
    /// The last of `highlights` added.
    Highlight,
    /// The last of `markups` added.
    Markup,
    /// The last this many of `ocr` added: one recognition.
    Ocr(usize),
    /// The last of `fields` filled in.
    Field,
}

/// A file pages were inserted from.
pub(super) struct Imported {
    pub(super) document: poppler::Document,
    /// What `document` was opened from, to copy the pages from on saving.
    pub(super) source: Import,
}

pub(super) enum LoadError {
    /// The PDF needs a password, or the one given was wrong.
    Encrypted { name: String },
    /// Any other problem, as a message for the user.
    Failed(String),
}

/// The name of `file` to show the user.
pub(super) fn display_name(file: &gio::File) -> String {
    file.path()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| file.uri().to_string())
}

/// Open `file` with poppler; it must have at least one page.
pub(super) fn load_pdf(
    file: &gio::File,
    password: Option<&str>,
) -> Result<poppler::Document, LoadError> {
    let opened = poppler::Document::from_gfile(file, password, gio::Cancellable::NONE);
    checked(&display_name(file), opened)
}

/// Read all of `file` into memory.
pub(super) fn read_pdf(file: &gio::File) -> Result<Arc<[u8]>, String> {
    let (bytes, _) = file
        .load_contents(gio::Cancellable::NONE)
        .map_err(|e| format!("Could not read “{}”: {}", display_name(file), e.message()))?;
    Ok(Arc::from(bytes.as_slice()))
}

/// Open the PDF `bytes`, of the file `name`, with poppler; it must have at
/// least one page.
pub(super) fn load_pdf_bytes(
    name: &str,
    bytes: &Arc<[u8]>,
    password: Option<&str>,
) -> Result<poppler::Document, LoadError> {
    let bytes = glib::Bytes::from_owned(bytes.clone());
    checked(name, poppler::Document::from_bytes(&bytes, password))
}

/// `opened`, the document `name`, if it has pages.
fn checked(
    name: &str,
    opened: Result<poppler::Document, glib::Error>,
) -> Result<poppler::Document, LoadError> {
    let document = opened.map_err(|e| {
        if e.matches(poppler::Error::Encrypted) {
            LoadError::Encrypted {
                name: name.to_owned(),
            }
        } else {
            LoadError::Failed(format!("Could not open “{name}”: {}", e.message()))
        }
    })?;
    if document.n_pages() < 1 {
        return Err(LoadError::Failed(format!("“{name}” has no pages")));
    }
    Ok(document)
}

/// An image opened as a document: the image, and the PDF of it shown,
/// a temporary file removed with the document.
pub(super) struct Converted {
    pub(super) image: gio::File,
    /// Its width and height in pixels, as shown.
    pub(super) size: (i32, i32),
    pdf: std::path::PathBuf,
}

impl Drop for Converted {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.pdf);
    }
}

/// Whether `file` is an image, by its first bytes and its name.
pub(super) fn is_image_file(file: &gio::File) -> bool {
    use std::io::Read;
    let Some(path) = file.path() else {
        return false;
    };
    let mut start = Vec::with_capacity(4096);
    let read = std::fs::File::open(&path).and_then(|f| f.take(4096).read_to_end(&mut start));
    read.is_ok() && crate::image::is_image(&display_name(file), &start)
}

/// A new, empty, private file for a PDF made of an image.
fn temporary_pdf() -> Result<(std::path::PathBuf, std::fs::File), String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = glib::user_runtime_dir().join("makula");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("image-{}-{n}.pdf", std::process::id()));
        match std::fs::File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
}

impl OpenDocument {
    /// Open the image `file` as a document: a PDF of one page showing it.
    pub(super) fn load_image(file: &gio::File) -> Result<Self, String> {
        use std::io::Write;
        let name = display_name(file);
        let bytes = read_pdf(file)?;
        let (pdf, size) =
            crate::image::convert(&name, &bytes).map_err(|e| format!("“{name}”: {e}"))?;
        let (path, mut out) = temporary_pdf()?;
        let converted = Converted {
            image: file.clone(),
            size,
            pdf: path.clone(),
        };
        out.write_all(&pdf).map_err(|e| e.to_string())?;
        drop(out);
        let mut doc = match Self::load(&gio::File::for_path(&path), None) {
            Ok(doc) => doc,
            Err(LoadError::Failed(message)) => return Err(message),
            Err(LoadError::Encrypted { .. }) => return Err(format!("Could not open “{name}”")),
        };
        doc.name = name;
        doc.image = Some(converted);
        Ok(doc)
    }

    /// Open `file` with poppler and spawn its rendering workers. `password`
    /// is only needed for an already-known-encrypted file; callers get
    /// `LoadError::Encrypted` back and retry with a password otherwise.
    pub(super) fn load(file: &gio::File, password: Option<&str>) -> Result<Self, LoadError> {
        let name = display_name(file);
        let document = load_pdf(file, password)?;
        let n_pages = document.n_pages();
        let page = document
            .page(0)
            .ok_or_else(|| LoadError::Failed(format!("“{name}” has no pages")))?;
        let uri = file.uri().to_string();
        let owned_password = password.map(str::to_owned);
        let has_outline = crate::outline::has_outline(&document);
        Ok(OpenDocument {
            view: Worker::spawn(uri.clone(), owned_password.clone()),
            background: Worker::spawn(uri, owned_password),
            file: file.clone(),
            image: None,
            document,
            imports: Vec::new(),
            name,
            pages: PageOrder::new(n_pages),
            current: PageRef::own(0),
            page,
            rotations: HashMap::new(),
            redactions: Vec::new(),
            highlights: Vec::new(),
            markups: Vec::new(),
            ocr: Vec::new(),
            fields: Vec::new(),
            field_originals: HashMap::new(),
            twin: None,
            history: Vec::new(),
            has_outline,
            facing: RefCell::default(),
            links: RefCell::default(),
            back: Vec::new(),
            password: password.map(str::to_owned),
        })
    }

    /// Wait until both workers have opened the file: a test must not end,
    /// and its process exit, while one is still inside poppler.
    #[cfg(test)]
    pub(super) fn settle(&self) {
        for worker in [&self.view, &self.background] {
            let pending = worker.find(PageRef::own(0), "");
            while let crate::worker::Poll::Waiting = pending.poll(std::time::Duration::from_secs(5))
            {
            }
        }
    }

    /// Number of pages shown.
    pub(super) fn n_pages(&self) -> i32 {
        self.pages.len()
    }

    /// In two-page view, the page next to the current one, and whether it
    /// is on the left: pages go in pairs, the first and second, the third
    /// and fourth, and so on. A last odd page is alone.
    pub(super) fn facing(&self) -> Option<(PageRef, poppler::Page, bool)> {
        let position = self.position();
        let left = position % 2 == 1;
        let page = self.pages.get(position ^ 1)?;
        let mut cache = self.facing.borrow_mut();
        if cache.as_ref().is_none_or(|(p, _)| *p != page) {
            *cache = Some((page, self.poppler_page(page)?));
        }
        cache.as_ref().map(|(p, page)| (*p, page.clone(), left))
    }

    /// The size of `page` (a poppler page of `page_ref`) as shown, rotated.
    pub(super) fn display_size_of(&self, page_ref: PageRef, page: &poppler::Page) -> (f64, f64) {
        let (w, h) = page.size();
        self.rotation_of(page_ref).size(w, h)
    }

    /// Position of the current page among the pages shown.
    pub(super) fn position(&self) -> i32 {
        self.pages.position_of(self.current).unwrap_or(0)
    }

    /// The link at `point` (unrotated page points) of the current page.
    pub(super) fn link_at(&self, point: (f64, f64)) -> Option<Link> {
        let mut cache = self.links.borrow_mut();
        if cache.as_ref().is_none_or(|(page, _)| *page != self.current) {
            let links = self
                .file(self.current.file)
                .map(|file| links::links(file, &self.page))
                .unwrap_or_default();
            *cache = Some((self.current, links));
        }
        links::at(&cache.as_ref()?.1, point).cloned()
    }

    /// File `file` of the document: 0 is its own, then the imports.
    pub(super) fn file(&self, file: usize) -> Option<&poppler::Document> {
        match file {
            0 => Some(&self.document),
            n => self.imports.get(n - 1).map(|i| &i.document),
        }
    }

    /// The poppler page `page` names, for its size and text: for a page
    /// with text recognized, not yet saved, the page of its text twin, the
    /// same size, with that text.
    pub(super) fn poppler_page(&self, page: PageRef) -> Option<poppler::Page> {
        if let Some((twin, pages)) = &self.twin
            && let Some((_, index)) = pages.iter().find(|(p, _)| *p == page)
        {
            return poppler_page(twin, *index);
        }
        poppler_page(self.file(page.file)?, page.index)
    }

    /// Rebuild the text twin from the text recognized, without the words
    /// under redactions, and hand it to the workers for search.
    fn refresh_twin(&mut self) {
        let mut pages: Vec<((f64, f64), Vec<ocr::Line>)> = Vec::new();
        let mut index = Vec::new();
        for (page, found) in self.latest_ocr() {
            let Some(size) = self
                .file(page.file)
                .and_then(|f| poppler_page(f, page.index))
                .map(|p| p.size())
            else {
                continue;
            };
            let areas: Vec<[f64; 4]> = self.redactions_on(*page).map(|r| r.rect).collect();
            index.push((*page, pages.len() as i32));
            pages.push((size, ocr::layer::without(&found.lines, &areas)));
        }
        let built = if pages.is_empty() {
            None
        } else {
            let pages: Vec<((f64, f64), &[ocr::Line])> = pages
                .iter()
                .map(|(size, lines)| (*size, &lines[..]))
                .collect();
            ocr::layer::text_only(&pages).ok().map(Arc::<[u8]>::from)
        };
        self.twin = built.as_ref().and_then(|bytes| {
            let document =
                poppler::Document::from_bytes(&gtk::glib::Bytes::from(&bytes[..]), None).ok()?;
            Some((document, index.clone()))
        });
        let (bytes, index) = match self.twin {
            Some(_) => (built, index),
            None => (None, Vec::new()),
        };
        self.view.twin(bytes.clone(), index.clone());
        self.background.twin(bytes, index);
        // The page on screen, with its text as it is now.
        self.show(self.current);
    }

    /// Make `page` the current page. `false` if it does not exist.
    pub(super) fn show(&mut self, page: PageRef) -> bool {
        let Some(poppler_page) = self.poppler_page(page) else {
            return false;
        };
        self.current = page;
        self.page = poppler_page;
        // Read again: pages may have changed (recognized text, say).
        self.facing.replace(None);
        true
    }

    /// Make the page shown at `position` the current page.
    pub(super) fn show_position(&mut self, position: i32) -> bool {
        self.pages.get(position).is_some_and(|page| self.show(page))
    }

    /// Hide the pages at `positions` and show the one after the first of
    /// them (the last page, at the end). `false` if that would hide every
    /// page.
    pub(super) fn delete(&mut self, positions: &[i32]) -> bool {
        let Some(&first) = positions.iter().min() else {
            return false;
        };
        if !self.pages.delete(positions) {
            return false;
        }
        self.history.push(Change::Pages);
        self.show_position(first.min(self.n_pages() - 1));
        true
    }

    /// Move the pages at `positions` into the gap before `gap`, keeping their
    /// order, and show the first of them. Returns where they are now.
    pub(super) fn move_pages(&mut self, positions: &[i32], gap: i32) -> Option<i32> {
        let start = self.pages.move_pages(positions, gap)?;
        self.history.push(Change::Pages);
        self.show_position(start);
        Some(start)
    }

    /// Insert every page of `document`, opened from `source`, into the gap
    /// before position `gap`, and show the first of them. Returns where they
    /// are now.
    pub(super) fn insert(
        &mut self,
        source: Import,
        document: poppler::Document,
        gap: i32,
    ) -> Option<i32> {
        let number = self.imports.len() + 1;
        let pages: Vec<PageRef> = (0..document.n_pages())
            .map(|index| PageRef {
                file: number,
                index,
            })
            .collect();
        let start = self.pages.insert(&pages, gap)?;
        self.history.push(Change::Pages);
        // The workers number files in the order they open them, like
        // `imports`, and from the same bytes.
        let (bytes, password) = (&source.bytes, &source.password);
        self.view.open(bytes.clone(), password.clone());
        self.background.open(bytes.clone(), password.clone());
        self.imports.push(Imported { document, source });
        self.show_position(start);
        Some(start)
    }

    /// Redact `redaction` on the current page when saving.
    pub(super) fn redact(&mut self, redaction: Redaction) {
        self.redactions.push((self.current, redaction));
        self.history.push(Change::Redaction);
        if self.is_recognized(self.current) {
            self.refresh_twin();
        }
    }

    /// The areas to redact on `page`.
    pub(super) fn redactions_on(&self, page: PageRef) -> impl Iterator<Item = &Redaction> {
        self.redactions
            .iter()
            .filter(move |(p, _)| *p == page)
            .map(|(_, r)| r)
    }

    /// Highlight `highlight` on `page` when saving.
    pub(super) fn highlight(&mut self, page: PageRef, highlight: Highlight) {
        self.highlights.push((page, highlight));
        self.history.push(Change::Highlight);
    }

    /// The highlights on `page`.
    pub(super) fn highlights_on(&self, page: PageRef) -> impl Iterator<Item = &Highlight> {
        self.highlights
            .iter()
            .filter(move |(p, _)| *p == page)
            .map(|(_, h)| h)
    }

    /// Mark `markup` on `page` when saving. Returns its index in
    /// `markups`, to recolor it, retext it or delete it later: right after
    /// drawing it, or any time before the document is saved, by clicking
    /// it again in markup mode.
    pub(super) fn mark_up(&mut self, page: PageRef, markup: Markup) -> usize {
        self.markups.push((page, markup));
        self.history.push(Change::Markup);
        self.markups.len() - 1
    }

    /// Give field `id` on page `index` of the own file `value`: in the
    /// document and its workers at once, in the file when saving.
    pub(super) fn fill_field(&mut self, index: i32, id: i32, value: forms::Value) {
        if !self.field_originals.contains_key(&(index, id)) {
            let Some(original) = self.own_page(index).and_then(|p| forms::value(&p, id)) else {
                return;
            };
            self.field_originals.insert((index, id), original);
        }
        self.apply_field(index, id, &value);
        self.fields.push((index, id, value));
        self.history.push(Change::Field);
    }

    /// The value field `id` on page `index` has now.
    fn field_value(&self, index: i32, id: i32) -> Option<&forms::Value> {
        self.fields
            .iter()
            .rev()
            .find(|(i, f, _)| (*i, *f) == (index, id))
            .map(|(_, _, value)| value)
            .or_else(|| self.field_originals.get(&(index, id)))
    }

    fn apply_field(&self, index: i32, id: i32, value: &forms::Value) {
        if let Some(page) = self.own_page(index) {
            forms::set(&page, id, value);
        }
        self.view.fill_field(index, id, value.clone());
        self.background.fill_field(index, id, value.clone());
    }

    /// Page `index` of the document's own file: where its form fields are.
    pub(super) fn own_page(&self, index: i32) -> Option<poppler::Page> {
        poppler_page(&self.document, index)
    }

    /// Lay the text recognized on pages over them when saving: one change
    /// to undo. Pages where nothing was found are left out.
    pub(super) fn recognized(&mut self, pages: Vec<(PageRef, ocr::Recognized)>) {
        let before = self.ocr.len();
        self.ocr.extend(
            pages
                .into_iter()
                .filter(|(_, found)| !found.lines.is_empty()),
        );
        let added = self.ocr.len() - before;
        if added > 0 {
            self.history.push(Change::Ocr(added));
            self.refresh_twin();
        }
    }

    /// Whether text was recognized on `page`, not yet saved.
    /// How many recognitions of pages there are: it changes with each.
    pub(super) fn recognized_count(&self) -> usize {
        self.ocr.len()
    }

    pub(super) fn is_recognized(&self, page: PageRef) -> bool {
        self.ocr.iter().any(|(p, _)| *p == page)
    }

    /// The text recognized on each page recognized: its latest.
    fn latest_ocr(&self) -> impl Iterator<Item = &(PageRef, ocr::Recognized)> {
        self.ocr
            .iter()
            .enumerate()
            .filter(|(i, (page, _))| !self.ocr[i + 1..].iter().any(|(p, _)| p == page))
            .map(|(_, entry)| entry)
    }

    /// How many of `items` (redactions, highlights, markups) are on pages
    /// still in the document: those on deleted ones are not saved.
    pub(super) fn on_shown_pages<T>(&self, items: &[(PageRef, T)]) -> usize {
        items
            .iter()
            .filter(|(page, _)| self.pages.position_of(*page).is_some())
            .count()
    }

    /// The markups on `page`.
    pub(super) fn markups_on(&self, page: PageRef) -> impl Iterator<Item = &Markup> {
        self.markups
            .iter()
            .filter(move |(p, _)| *p == page)
            .map(|(_, m)| m)
    }

    /// Recolor the markup at `index` (as returned by `mark_up`): while
    /// drawing it, or later, reopened by clicking it in markup mode.
    pub(super) fn recolor_markup(&mut self, index: usize, color: [f64; 3]) {
        if let Some((_, markup)) = self.markups.get_mut(index) {
            markup.color = color;
        }
    }

    /// Put `markup` in place of the one at `index` (as returned by
    /// `mark_up`): a signature drawn anew.
    pub(super) fn replace_markup(&mut self, index: usize, markup: Markup) {
        if let Some((_, placed)) = self.markups.get_mut(index) {
            *placed = markup;
        }
    }

    /// Set the text of the markup at `index` (as returned by `mark_up`),
    /// same as `recolor_markup`.
    pub(super) fn set_markup_text(&mut self, index: usize, text: String) {
        if let Some((_, markup)) = self.markups.get_mut(index) {
            markup.text = text;
        }
    }

    /// The index (as `mark_up` returns) of the topmost markup on `page`
    /// containing `point`, to click an already-drawn one and edit it
    /// instead of starting a new drag; `None` if none does.
    pub(super) fn markup_at(&self, page: PageRef, point: (f64, f64)) -> Option<usize> {
        let (x, y) = point;
        self.markups
            .iter()
            .enumerate()
            .rev()
            .find_map(|(i, (p, m))| {
                let [x1, y1, x2, y2] = m.rect;
                (*p == page && (x1..=x2).contains(&x) && (y1..=y2).contains(&y)).then_some(i)
            })
    }

    /// Delete the markup at `index` outright, not only if it is the last
    /// added, along with its matching `history` entry: `Change::Markup`
    /// entries are pushed in the same order as `markups`, so the
    /// `index`-th one (from the start) is this markup's — removing it
    /// keeps the two in step, so a later, unrelated Undo still only takes
    /// back the most recent remaining change, not one that no longer
    /// exists.
    pub(super) fn delete_markup(&mut self, index: usize) -> Option<PageRef> {
        if index >= self.markups.len() {
            return None;
        }
        let (page, _) = self.markups.remove(index);
        if let Some(pos) = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, c)| **c == Change::Markup)
            .nth(index)
            .map(|(pos, _)| pos)
        {
            self.history.remove(pos);
        }
        Some(page)
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// Undo the last deletion, move, insertion, redaction, highlight or
    /// markup, and show the page it was about.
    pub(super) fn undo(&mut self) -> bool {
        let change = self.history.pop();
        let page = match change {
            Some(Change::Pages) => self.pages.undo(),
            Some(Change::Redaction) => self.redactions.pop().map(|(page, _)| page),
            Some(Change::Highlight) => self.highlights.pop().map(|(page, _)| page),
            Some(Change::Markup) => self.markups.pop().map(|(page, _)| page),
            Some(Change::Ocr(count)) => {
                let first = self.ocr.len().saturating_sub(count);
                self.ocr.drain(first..).next().map(|(page, _)| page)
            }
            Some(Change::Field) => self.fields.pop().map(|(index, id, _)| {
                if let Some(value) = self.field_value(index, id).cloned() {
                    self.apply_field(index, id, &value);
                }
                PageRef::own(index)
            }),
            None => None,
        };
        let Some(page) = page else {
            return false;
        };
        if matches!(change, Some(Change::Ocr(_)))
            || (change == Some(Change::Redaction) && self.is_recognized(page))
        {
            self.refresh_twin();
        }
        self.show(page);
        true
    }

    /// Unsaved changes, for `save`.
    pub(super) fn edits(&self) -> Edits {
        let shown: HashSet<PageRef> = self.pages.as_slice().iter().copied().collect();
        let mut rotations: Vec<(PageRef, u16)> = self
            .rotations
            .iter()
            .filter(|(page, r)| r.degrees() != 0 && shown.contains(page))
            .map(|(&page, r)| (page, r.degrees()))
            .collect();
        rotations.sort_unstable();
        // By page, in page order; deleted pages need none.
        let mut redactions: Vec<(PageRef, Vec<Redaction>)> = Vec::new();
        for &page in self.pages.as_slice() {
            let on_page: Vec<Redaction> = self.redactions_on(page).copied().collect();
            if !on_page.is_empty() {
                redactions.push((page, on_page));
            }
        }
        let mut highlights: Vec<(PageRef, Vec<Highlight>)> = Vec::new();
        for &page in self.pages.as_slice() {
            let on_page: Vec<Highlight> = self.highlights_on(page).cloned().collect();
            if !on_page.is_empty() {
                highlights.push((page, on_page));
            }
        }
        let mut markups: Vec<(PageRef, Vec<Markup>)> = Vec::new();
        for &page in self.pages.as_slice() {
            let on_page: Vec<Markup> = self.markups_on(page).cloned().collect();
            if !on_page.is_empty() {
                markups.push((page, on_page));
            }
        }
        let mut fields: Vec<(i32, i32, forms::Value)> = self
            .field_originals
            .iter()
            .filter_map(|(&(index, id), original)| {
                let value = self.field_value(index, id)?;
                (value != original).then(|| (index, id, value.clone()))
            })
            .collect();
        fields.sort_by_key(|&(index, id, _)| (index, id));
        Edits {
            rotations,
            deleted: self.pages.deleted(self.document.n_pages()),
            order: self.pages.order(),
            imports: self.imports.iter().map(|i| i.source.clone()).collect(),
            redactions,
            highlights,
            markups,
            ocr: self
                .pages
                .as_slice()
                .iter()
                .filter_map(|&page| self.ocr.iter().rev().find(|(p, _)| *p == page).cloned())
                .collect(),
            // The last value of each field, unless it is what it was.
            fields,
        }
    }

    pub(super) fn is_edited(&self) -> bool {
        !self.edits().is_empty()
    }

    /// Facts about this document for the info dialog: its name, location,
    /// size on disk, and page count and whether it is encrypted or signed,
    /// or, for an image, its size in pixels.
    /// Reads the file anew (cheaply: `lopdf`'s metadata-only loader) since
    /// encryption is not something poppler reports once a file is open.
    pub(super) fn info(&self) -> crate::dialogs::DocumentInfo {
        // An image's own file, not the PDF made of it.
        let file = self.image.as_ref().map_or(&self.file, |c| &c.image);
        let path = file.path();
        let size = path
            .as_deref()
            .and_then(|p| std::fs::metadata(p).ok())
            .map(|m| m.len());
        let display_path = path
            .as_deref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| file.uri().to_string());
        let kind = match &self.image {
            Some(converted) => crate::dialogs::DocumentKind::Image {
                width: converted.size.0,
                height: converted.size.1,
            },
            None => crate::dialogs::DocumentKind::Pdf {
                pages: self.n_pages(),
                encrypted: path
                    .as_deref()
                    .and_then(|p| match self.password.as_deref() {
                        Some(password) => {
                            lopdf::Document::load_metadata_with_password(p, password).ok()
                        }
                        None => lopdf::Document::load_metadata(p).ok(),
                    })
                    .is_some_and(|metadata| metadata.encrypted),
                signed: self.document.n_signatures() > 0,
            },
        };
        crate::dialogs::DocumentInfo {
            path: display_path,
            size,
            kind,
        }
    }

    /// Rotation of the current page.
    pub(super) fn rotation(&self) -> Rotation {
        self.rotation_of(self.current)
    }

    pub(super) fn rotation_of(&self, page: PageRef) -> Rotation {
        self.rotations.get(&page).copied().unwrap_or_default()
    }

    /// Turn `page` by 90°.
    pub(super) fn turn(&mut self, page: PageRef, clockwise: bool) {
        let turned = self.rotation_of(page).turned(clockwise);
        if turned.degrees() == 0 {
            self.rotations.remove(&page);
        } else {
            self.rotations.insert(page, turned);
        }
    }

    /// Size of the current page on screen (rotated), in PDF points.
    pub(super) fn display_size(&self) -> (f64, f64) {
        let (w, h) = self.page.size();
        self.rotation().size(w, h)
    }

    /// Rotated (on-screen) point → unrotated page point.
    pub(super) fn to_page(&self, (rx, ry): (f64, f64)) -> (f64, f64) {
        let (w, h) = self.page.size();
        self.rotation().to_page(rx, ry, w, h)
    }
}

/// The pages shown and their order, as pages of the files, with a
/// history to undo deleting and moving them.
#[derive(Debug)]
pub(super) struct PageOrder {
    shown: Vec<PageRef>,
    /// Earlier versions of `shown`, each with the page that was changed.
    history: Vec<(Vec<PageRef>, PageRef)>,
}

impl PageOrder {
    pub(super) fn new(n_pages: i32) -> Self {
        Self {
            shown: (0..n_pages.max(0)).map(PageRef::own).collect(),
            history: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> i32 {
        self.shown.len() as i32
    }

    pub(super) fn as_slice(&self) -> &[PageRef] {
        &self.shown
    }

    /// The page shown at `position`.
    pub(super) fn get(&self, position: i32) -> Option<PageRef> {
        self.shown.get(usize::try_from(position).ok()?).copied()
    }

    /// Where `page` is shown.
    pub(super) fn position_of(&self, page: PageRef) -> Option<i32> {
        self.shown.iter().position(|&p| p == page).map(|p| p as i32)
    }

    /// Hide the pages at `positions`; never all of them.
    pub(super) fn delete(&mut self, positions: &[i32]) -> bool {
        let positions = self.valid(positions);
        let Some(&first) = positions.first() else {
            return false;
        };
        if positions.len() >= self.shown.len() {
            return false;
        }
        self.history.push((self.shown.clone(), self.shown[first]));
        for &p in positions.iter().rev() {
            self.shown.remove(p);
        }
        true
    }

    /// Move the pages at `positions`, in their order, into the gap before
    /// position `gap` (the length of the list: at the end). Returns where the
    /// first of them is now; `None` if nothing moves.
    pub(super) fn move_pages(&mut self, positions: &[i32], gap: i32) -> Option<i32> {
        let positions = self.valid(positions);
        let gap = (gap.max(0) as usize).min(self.shown.len());
        let moved: Vec<PageRef> = positions.iter().map(|&p| self.shown[p]).collect();
        let first = *moved.first()?;
        let at = gap - positions.iter().filter(|&&p| p < gap).count();
        let mut order: Vec<PageRef> = (0..self.shown.len())
            .filter(|p| positions.binary_search(p).is_err())
            .map(|p| self.shown[p])
            .collect();
        order.splice(at..at, moved);
        if order == self.shown {
            return None;
        }
        self.history
            .push((std::mem::replace(&mut self.shown, order), first));
        Some(at as i32)
    }

    /// Insert `pages` into the gap before position `gap` (the length of the
    /// list: at the end). Returns where the first of them is now; `None` if
    /// there are none.
    pub(super) fn insert(&mut self, pages: &[PageRef], gap: i32) -> Option<i32> {
        if pages.is_empty() {
            return None;
        }
        let at = (gap.max(0) as usize).min(self.shown.len());
        // Undoing shows the page before the gap (after it, at the start).
        let neighbour = self.shown[at.saturating_sub(1)];
        self.history.push((self.shown.clone(), neighbour));
        self.shown.splice(at..at, pages.iter().copied());
        Some(at as i32)
    }

    /// `positions` that exist, sorted, without duplicates.
    fn valid(&self, positions: &[i32]) -> Vec<usize> {
        let mut valid: Vec<usize> = positions
            .iter()
            .filter_map(|&p| usize::try_from(p).ok())
            .filter(|&p| p < self.shown.len())
            .collect();
        valid.sort_unstable();
        valid.dedup();
        valid
    }

    /// Undo the last deletion or move. Returns the page it was about.
    pub(super) fn undo(&mut self) -> Option<PageRef> {
        let (shown, page) = self.history.pop()?;
        self.shown = shown;
        Some(page)
    }

    /// The pages of the document's own file, with `n_pages` pages, that
    /// are not shown, ascending.
    pub(super) fn deleted(&self, n_pages: i32) -> Vec<usize> {
        let mut shown = vec![false; n_pages.max(0) as usize];
        for page in self.own() {
            if let Some(s) = shown.get_mut(page) {
                *s = true;
            }
        }
        (0..shown.len()).filter(|&i| !shown[i]).collect()
    }

    /// The pages shown, if they are not just the document's own pages in
    /// their order (some deleted, perhaps).
    pub(super) fn order(&self) -> Option<Vec<PageRef>> {
        let inserted = self.shown.iter().any(|p| p.file != 0);
        let moved = self.shown.windows(2).any(|w| w[0] > w[1]);
        (inserted || moved).then(|| self.shown.clone())
    }

    /// The document's own pages shown, in order, as indices into its file.
    fn own(&self) -> impl Iterator<Item = usize> + '_ {
        self.shown
            .iter()
            .filter(|p| p.file == 0)
            .map(|p| p.index as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::PageOrder;
    use crate::page::PageRef;

    /// The pages shown, as indices into the document's own file.
    fn shown(pages: &PageOrder) -> Vec<i32> {
        pages.as_slice().iter().map(|p| p.index).collect()
    }

    fn own(index: i32) -> Option<PageRef> {
        Some(PageRef::own(index))
    }

    #[test]
    fn deleting_and_undoing() {
        let mut pages = PageOrder::new(4);
        assert!(pages.delete(&[1]));
        assert!(pages.delete(&[2]));
        assert_eq!(shown(&pages), [0, 2]);
        assert_eq!(pages.deleted(4), [1, 3]);
        assert_eq!(pages.order(), None);
        assert_eq!(pages.undo(), own(3));
        assert_eq!(pages.undo(), own(1));
        assert_eq!(shown(&pages), [0, 1, 2, 3]);
        assert_eq!(pages.undo(), None);
    }

    #[test]
    fn deletes_several_pages_in_one_step() {
        let mut pages = PageOrder::new(5);
        assert!(pages.delete(&[3, 1, 3, 9]));
        assert_eq!(shown(&pages), [0, 2, 4]);
        assert_eq!(pages.undo(), own(1));
        assert_eq!(shown(&pages), [0, 1, 2, 3, 4]);
    }

    #[test]
    fn never_deletes_every_page() {
        let mut pages = PageOrder::new(3);
        assert!(!pages.delete(&[0, 1, 2]));
        assert!(!pages.delete(&[]));
        assert!(!pages.delete(&[5]));
        assert!(pages.delete(&[0, 1]));
        assert!(!pages.delete(&[0]));
        assert_eq!(shown(&pages), [2]);
    }

    #[test]
    fn moving_one_page() {
        let mut pages = PageOrder::new(4);
        // Into the gap after the last page.
        assert_eq!(pages.move_pages(&[0], 4), Some(3));
        assert_eq!(shown(&pages), [1, 2, 3, 0]);
        assert_eq!(pages.position_of(PageRef::own(0)), Some(3));
        assert_eq!(pages.order().as_deref(), Some(pages.as_slice()));
        // Up, into the gap before the first page.
        assert_eq!(pages.move_pages(&[2], 0), Some(0));
        assert_eq!(shown(&pages), [3, 1, 2, 0]);
        // Into the gaps right before or after itself: no move.
        assert_eq!(pages.move_pages(&[1], 1), None);
        assert_eq!(pages.move_pages(&[1], 2), None);
        assert_eq!(pages.undo(), own(3));
        assert_eq!(pages.undo(), own(0));
        assert_eq!(pages.order(), None);
    }

    #[test]
    fn moving_several_pages_keeps_their_order() {
        let mut pages = PageOrder::new(6);
        // Pages 0 and 2 after page 4.
        assert_eq!(pages.move_pages(&[2, 0], 5), Some(3));
        assert_eq!(shown(&pages), [1, 3, 4, 0, 2, 5]);
        // And back to the front, in one step.
        assert_eq!(pages.move_pages(&[3, 4], 0), Some(0));
        assert_eq!(shown(&pages), [0, 2, 1, 3, 4, 5]);
        assert_eq!(pages.undo(), own(0));
        assert_eq!(shown(&pages), [1, 3, 4, 0, 2, 5]);
    }

    #[test]
    fn moving_back_is_no_change() {
        let mut pages = PageOrder::new(3);
        pages.move_pages(&[0], 3);
        pages.move_pages(&[2], 0);
        assert_eq!(pages.order(), None);
        assert!(pages.undo().is_some());
    }

    #[test]
    fn inserting_pages_of_another_file() {
        let mut pages = PageOrder::new(3);
        let imported = [PageRef { file: 1, index: 0 }, PageRef { file: 1, index: 1 }];
        assert_eq!(pages.insert(&[], 1), None);
        assert_eq!(pages.insert(&imported, 1), Some(1));
        assert_eq!(
            pages.as_slice(),
            [
                PageRef::own(0),
                imported[0],
                imported[1],
                PageRef::own(1),
                PageRef::own(2)
            ]
        );
        // The document's own pages are not deleted, but the file changes.
        assert_eq!(pages.deleted(3), Vec::<usize>::new());
        assert_eq!(pages.order().as_deref(), Some(pages.as_slice()));
        // Imported pages move and delete like any other.
        assert_eq!(pages.move_pages(&[2], 5), Some(4));
        assert!(pages.delete(&[1]));
        assert_eq!(shown(&pages), [0, 1, 2, 1]);
        assert_eq!(pages.undo(), Some(imported[0]));
        assert_eq!(pages.undo(), Some(imported[1]));
        assert_eq!(pages.undo(), own(0));
        assert_eq!(shown(&pages), [0, 1, 2]);
        // At the start and past the end.
        assert_eq!(pages.insert(&imported, 0), Some(0));
        assert_eq!(pages.insert(&imported, 99), Some(5));
    }

    #[test]
    fn deleted_and_moved_together() {
        let mut pages = PageOrder::new(4);
        pages.delete(&[0]);
        pages.move_pages(&[2], 0);
        assert_eq!(shown(&pages), [3, 1, 2]);
        assert_eq!(pages.deleted(4), [0]);
        assert_eq!(pages.order().as_deref(), Some(pages.as_slice()));
    }
}

#[cfg(test)]
pub(super) mod insert_tests {
    use std::time::Duration;

    use gtk::gio;

    use super::{OpenDocument, load_pdf_bytes};
    use crate::page::PageRef;
    use crate::save::{self, Import, Signatures};
    use crate::worker::Poll;

    /// A PDF with one page per text, written to a temporary file.
    pub(in crate::viewer) fn pdf(name: &str, texts: &[&str]) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("makula-test-{}-{name}.pdf", std::process::id()));
        let surface = cairo::PdfSurface::new(400.0, 300.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        cr.set_font_size(20.0);
        for text in texts {
            cr.move_to(40.0, 60.0);
            cr.show_text(text).unwrap();
            cr.show_page().unwrap();
        }
        surface.finish();
        path
    }

    #[test]
    fn images_open_as_a_page_of_their_own() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        let image =
            std::env::temp_dir().join(format!("makula-test-{}-scan.png", std::process::id()));
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 300, 200).unwrap();
        pixbuf.fill(0x2040_80FF);
        pixbuf.savev(&image, "png", &[]).unwrap();
        let file = gio::File::for_path(&image);
        assert!(super::is_image_file(&file));
        assert!(!super::is_image_file(&gio::File::for_path(pdf(
            "not-an-image",
            &["text"]
        ))));

        let doc = OpenDocument::load_image(&file).unwrap();
        doc.settle();
        assert_eq!(doc.name, image.file_name().unwrap().to_string_lossy());
        assert_eq!(doc.n_pages(), 1);
        assert!(!doc.is_edited(), "nothing to save yet");
        // Its own file, not the PDF made of it, is what is shown about it.
        let info = doc.info();
        assert_eq!(info.path, image.display().to_string());
        assert!(matches!(
            info.kind,
            crate::dialogs::DocumentKind::Image {
                width: 300,
                height: 200
            }
        ));
        let shown = gio::prelude::FileExt::path(&doc.file).unwrap();
        assert_ne!(shown, image);
        assert!(shown.exists());
        // The image is untouched, the PDF made of it gone with the document.
        let before = std::fs::read(&image).unwrap();
        drop(doc);
        assert!(!shown.exists());
        assert_eq!(std::fs::read(&image).unwrap(), before);

        let broken = image.with_extension("broken.png");
        std::fs::write(&broken, b"\x89PNG\r\n\x1a\n not really").unwrap();
        let message = OpenDocument::load_image(&gio::File::for_path(&broken))
            .err()
            .unwrap();
        assert!(message.contains("broken.png"), "{message}");
    }

    #[test]
    fn encrypted_files_open_with_their_password() {
        use super::LoadError;
        let plain = pdf("locked-plain", &["secret page"]);
        let locked = plain.with_extension("locked.pdf");
        let edits = save::Edits::default();
        save::save_as(
            &plain,
            None,
            &edits,
            &locked,
            Some("right"),
            Signatures::Keep,
        )
        .unwrap();
        let file = gio::File::for_path(&locked);
        let name = locked.file_name().unwrap().to_string_lossy().into_owned();

        // Without a password, or with a wrong one: asked for (again).
        for password in [None, Some("wrong"), Some("")] {
            match OpenDocument::load(&file, password) {
                Err(LoadError::Encrypted { name: asked }) => assert_eq!(asked, name),
                Err(LoadError::Failed(message)) => panic!("{password:?}: {message}"),
                Ok(_) => panic!("{password:?} opened it"),
            }
        }
        // With the right one: open and readable, the password kept for
        // saving and for the workers, which find its text.
        let doc = OpenDocument::load(&file, Some("right")).ok().unwrap();
        doc.settle();
        assert_eq!(doc.password.as_deref(), Some("right"));
        assert!(doc.page.text().unwrap().contains("secret page"));
        let pending = doc.background.find(PageRef::own(0), "secret");
        let found = loop {
            if let Poll::Ready(found) = pending.poll(Duration::from_secs(5)) {
                break found;
            }
        };
        assert_eq!(found.len(), 1);

        // Not a PDF at all: said so, not asked for a password.
        let broken = plain.with_extension("broken.pdf");
        std::fs::write(&broken, b"%PDF-1.7 nothing here").unwrap();
        match OpenDocument::load(&gio::File::for_path(&broken), None) {
            Err(LoadError::Failed(message)) => {
                assert!(message.contains("Could not open"), "{message}")
            }
            _ => panic!("a broken file is not encrypted"),
        }
    }

    #[test]
    fn inserted_pages_are_shown_rendered_and_searched() {
        let own = pdf("insert-own", &["alpha", "beta"]);
        let other = pdf("insert-other", &["gamma", "delta", "epsilon"]);
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();
        let bytes = super::read_pdf(&gio::File::for_path(&other)).unwrap();
        let document = load_pdf_bytes("other.pdf", &bytes, None).ok().unwrap();
        // What was read is what counts: the file may go away.
        std::fs::remove_file(&other).unwrap();

        assert!(!doc.is_edited());
        let source = Import {
            name: "other.pdf".into(),
            bytes,
            password: None,
        };
        assert_eq!(doc.insert(source, document, 1), Some(1));
        assert_eq!(doc.n_pages(), 5);
        assert_eq!(doc.current, PageRef { file: 1, index: 0 });
        assert!(doc.page.text().unwrap().contains("gamma"));
        let edits = doc.edits();
        assert_eq!(edits.order.as_deref(), Some(doc.pages.as_slice()));
        assert_eq!(edits.imports[0].name, "other.pdf");
        assert!(edits.deleted.is_empty() && doc.is_edited());

        // The workers number the imported file like the document does.
        let third = doc.pages.get(3).unwrap();
        for worker in [&doc.view, &doc.background] {
            match worker.find(third, "epsilon").poll(Duration::from_secs(10)) {
                Poll::Ready(matches) => assert_eq!(matches.len(), 1),
                _ => panic!("no answer from the worker"),
            }
        }

        // Saving copies them in from memory.
        save::save(&own, &edits, None, Signatures::Keep).unwrap();
        let uri = gtk::glib::filename_to_uri(&own, None).unwrap();
        let saved = poppler::Document::from_file(&uri, None).unwrap();
        assert_eq!(saved.n_pages(), 5);
        assert!(saved.page(3).unwrap().text().unwrap().contains("epsilon"));

        assert!(doc.undo());
        assert_eq!(doc.current, PageRef::own(0));
        assert!(!doc.is_edited());
        let _ = std::fs::remove_file(own);
    }

    /// Where `text` is on `page`, in page points.
    fn find(page: &poppler::Page, text: &str) -> [f64; 4] {
        let (x1, y1, x2, y2) = crate::search::find_on_page(page, text)[0].rects[0];
        [x1 - 1.0, y1 - 1.0, x2 + 1.0, y2 + 1.0]
    }

    #[test]
    fn redactions_are_undone_in_turn_and_saved() {
        use crate::redact::Redaction;

        let own = pdf("redact-own", &["alpha secret", "beta", "gamma"]);
        let other = pdf("redact-other", &["delta hidden"]);
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();
        let bytes = super::read_pdf(&gio::File::for_path(&other)).unwrap();
        let document = load_pdf_bytes("other.pdf", &bytes, None).ok().unwrap();
        let source = Import {
            name: "other.pdf".into(),
            bytes,
            password: None,
        };
        let white = [1.0; 3];

        // Redact on the first page, turned by the user; then on a page
        // that is deleted later, and on an inserted one.
        doc.turn(PageRef::own(0), true);
        let area = find(&doc.page, "secret");
        doc.redact(Redaction {
            rect: area,
            fill: white,
        });
        doc.show(PageRef::own(2));
        let gamma = find(&doc.page, "gamma");
        doc.redact(Redaction {
            rect: gamma,
            fill: white,
        });
        assert!(doc.delete(&[2]));
        assert_eq!(doc.insert(source, document, 1), Some(1));
        let inserted = PageRef { file: 1, index: 0 };
        let hidden = find(&doc.page, "hidden");
        doc.redact(Redaction {
            rect: hidden,
            fill: white,
        });

        let edits = doc.edits();
        // The deleted page's redaction is dropped; the rest are by page,
        // in page order.
        let pages: Vec<PageRef> = edits.redactions.iter().map(|(p, _)| *p).collect();
        assert_eq!(pages, [PageRef::own(0), inserted]);

        // Undo takes back the last change of either kind.
        assert!(doc.undo());
        assert_eq!(doc.redactions.len(), 2);
        assert_eq!(doc.current, inserted);
        assert!(doc.undo()); // the insertion
        assert_eq!(doc.n_pages(), 2);
        assert!(doc.undo()); // the deletion
        assert_eq!(doc.n_pages(), 3);
        assert!(doc.undo()); // the redaction on "gamma"
        assert_eq!(doc.redactions.len(), 1);
        assert_eq!(doc.current, PageRef::own(2));
        assert!(
            doc.is_edited(),
            "the first redaction and the rotation are left"
        );

        // Saving the original edits removes the text under the
        // redactions, and only that.
        let saved = save::save(&own, &edits, None, Signatures::Keep).unwrap();
        // Whether poppler's verify trusts precise removal depends on the
        // platform's font backend (fontconfig vs. CoreText); only Linux is
        // known to always manage it without falling back to flattening.
        if cfg!(target_os = "linux") {
            assert_eq!(saved.flattened, 0, "cairo's text can be removed precisely");
        }
        let uri = gtk::glib::filename_to_uri(&own, None).unwrap();
        let saved = poppler::Document::from_file(&uri, None).unwrap();
        assert_eq!(saved.n_pages(), 3);
        let text = |i: i32| {
            saved
                .page(i)
                .unwrap()
                .text()
                .map(|t| t.to_string())
                .unwrap_or_default()
        };
        if cfg!(target_os = "linux") {
            // Flattened pages (see above) lose their text layer entirely,
            // so these only hold where precise removal is guaranteed.
            assert_eq!(text(0).trim(), "alpha");
            assert_eq!(text(1).trim(), "delta");
        }
        assert!(text(2).contains("beta"), "untouched by any redaction");
        let raw = std::fs::read(&own).unwrap();
        let loaded = lopdf::Document::load_mem(&raw).unwrap();
        // The user's rotation applies on top of the redacted page.
        let first = loaded.get_dictionary(loaded.get_pages()[&1]).unwrap();
        assert_eq!(first.get(b"Rotate").unwrap().as_i64().unwrap(), 90);
        for stream in loaded.objects.values().filter_map(|o| o.as_stream().ok()) {
            let content = stream
                .decompressed_content()
                .unwrap_or_else(|_| stream.content.clone());
            for word in [&b"secret"[..], b"hidden"] {
                assert!(!content.windows(word.len()).any(|w| w == word));
            }
        }
        let _ = std::fs::remove_file(own);
        let _ = std::fs::remove_file(other);
    }

    #[test]
    fn highlights_are_undone_in_turn_and_saved_incrementally() {
        use crate::highlight::Highlight;

        let own = pdf("highlight-own", &["alpha secret", "beta"]);
        let original = std::fs::read(&own).unwrap();
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();

        let area = find(&doc.page, "secret");
        doc.highlight(
            PageRef::own(0),
            Highlight {
                rects: vec![area],
                color: [1.0, 0.93, 0.35],
            },
        );
        doc.show(PageRef::own(1));
        let beta = find(&doc.page, "beta");
        doc.highlight(
            PageRef::own(1),
            Highlight {
                rects: vec![beta],
                color: [1.0, 0.93, 0.35],
            },
        );

        let edits = doc.edits();
        assert_eq!(edits.highlights.len(), 2);

        assert!(doc.undo());
        assert_eq!(doc.highlights.len(), 1);
        assert_eq!(doc.current, PageRef::own(1));
        assert!(doc.is_edited());

        // Saving the original (two-highlight) edits only appends to the file.
        save::save(&own, &edits, None, Signatures::Keep).unwrap();
        let saved_bytes = std::fs::read(&own).unwrap();
        assert!(saved_bytes.starts_with(&original), "incremental update");
        assert!(saved_bytes.len() > original.len());

        let uri = gtk::glib::filename_to_uri(&own, None).unwrap();
        let saved = poppler::Document::from_file(&uri, None).unwrap();
        assert_eq!(saved.n_pages(), 2);
        // The text itself is untouched by highlighting.
        assert_eq!(
            saved.page(0).unwrap().text().unwrap().trim(),
            "alpha secret"
        );
        assert_eq!(saved.page(1).unwrap().text().unwrap().trim(), "beta");

        let loaded = lopdf::Document::load_mem(&saved_bytes).unwrap();
        let blend_modes: usize = loaded
            .objects
            .values()
            .filter_map(|o| o.as_dict().ok())
            .filter(|d| d.get(b"BM").and_then(|bm| bm.as_name()).ok() == Some(b"Multiply"))
            .count();
        assert_eq!(blend_modes, 2, "one graphics state per highlighted page");

        let _ = std::fs::remove_file(own);
    }

    #[test]
    fn markups_are_recolored_undone_in_turn_and_saved_incrementally() {
        use crate::markup::{self, Markup};

        let own = pdf("markup-own", &["alpha secret", "beta"]);
        let original = std::fs::read(&own).unwrap();
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();

        let area = find(&doc.page, "secret");
        let index = doc.mark_up(
            PageRef::own(0),
            Markup {
                rect: area,
                color: markup::DEFAULT_COLOR,
                text: String::new(),
                ink: None,
                turn: Default::default(),
            },
        );
        let blue = [0.15, 0.4, 0.85];
        doc.recolor_markup(index, blue);
        assert_eq!(doc.markups[index].1.color, blue);

        doc.show(PageRef::own(1));
        let beta = find(&doc.page, "beta");
        doc.mark_up(
            PageRef::own(1),
            Markup {
                rect: beta,
                color: markup::DEFAULT_COLOR,
                text: String::new(),
                ink: None,
                turn: Default::default(),
            },
        );
        // No longer the last one added, but still editable by clicking it
        // again in markup mode: not just right after drawing it.
        let green = [0.15, 0.65, 0.25];
        doc.recolor_markup(index, green);
        assert_eq!(doc.markups[index].1.color, green);

        let edits = doc.edits();
        assert_eq!(edits.markups.len(), 2);

        assert!(doc.undo());
        assert_eq!(doc.markups.len(), 1);
        assert_eq!(doc.current, PageRef::own(1));
        assert!(doc.is_edited());

        // Saving the original (two-markup) edits only appends to the file.
        save::save(&own, &edits, None, Signatures::Keep).unwrap();
        let saved_bytes = std::fs::read(&own).unwrap();
        assert!(saved_bytes.starts_with(&original), "incremental update");
        assert!(saved_bytes.len() > original.len());

        let uri = gtk::glib::filename_to_uri(&own, None).unwrap();
        let saved = poppler::Document::from_file(&uri, None).unwrap();
        assert_eq!(saved.n_pages(), 2);
        // The text itself is untouched by marking it up.
        assert_eq!(
            saved.page(0).unwrap().text().unwrap().trim(),
            "alpha secret"
        );
        assert_eq!(saved.page(1).unwrap().text().unwrap().trim(), "beta");

        let loaded = lopdf::Document::load_mem(&saved_bytes).unwrap();
        let markup_gstates: usize = loaded
            .objects
            .values()
            .filter_map(|o| o.as_dict().ok())
            .filter(|d| d.get(b"CA").and_then(|ca| ca.as_float()).ok() == Some(1.0))
            .count();
        assert_eq!(markup_gstates, 2, "one graphics state per marked-up page");

        let _ = std::fs::remove_file(own);
    }

    #[test]
    fn form_fields_are_filled_undone_and_saved() {
        use crate::forms::{self, Value};

        let own = std::env::temp_dir().join(format!("makula-doc-{}-form.pdf", std::process::id()));
        std::fs::write(&own, forms::tests::pdf()).unwrap();
        let original = std::fs::read(&own).unwrap();
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();
        let ids: Vec<i32> = forms::fields(&doc.own_page(0).unwrap())
            .iter()
            .map(|f| f.id)
            .collect();
        let value = |doc: &OpenDocument, id| forms::value(&doc.own_page(0).unwrap(), id);

        doc.fill_field(0, ids[0], Value::Text("first".into()));
        doc.fill_field(0, ids[0], Value::Text("second".into()));
        doc.fill_field(0, ids[1], Value::On(true));
        assert!(doc.is_edited());
        assert_eq!(value(&doc, ids[0]), Some(Value::Text("second".into())));
        // The last value of each field is saved.
        assert_eq!(
            doc.edits().fields,
            [
                (0, ids[0], Value::Text("second".into())),
                (0, ids[1], Value::On(true)),
            ]
        );

        // Undone in turn, back to what they were: then nothing is edited.
        assert!(doc.undo());
        assert_eq!(value(&doc, ids[1]), Some(Value::On(false)));
        assert!(doc.undo());
        assert_eq!(value(&doc, ids[0]), Some(Value::Text("first".into())));
        assert!(doc.undo());
        assert_eq!(value(&doc, ids[0]), Some(Value::Text(String::new())));
        assert!(!doc.is_edited());

        // Filled in again and saved: appended to the file.
        doc.fill_field(0, ids[0], Value::Text("Ada".into()));
        save::save(&own, &doc.edits(), None, Signatures::Keep).unwrap();
        let saved_bytes = std::fs::read(&own).unwrap();
        assert!(saved_bytes.starts_with(&original), "incremental update");
        let saved = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();
        assert_eq!(value(&saved, ids[0]), Some(Value::Text("Ada".into())));
        assert!(!saved.is_edited());
        std::fs::remove_file(&own).ok();
    }

    #[test]
    fn deletes_a_markup_directly_and_keeps_undo_in_step() {
        use crate::markup::{self, Markup};

        let own = pdf("markup-delete", &["alpha", "beta"]);
        let mut doc = OpenDocument::load(&gio::File::for_path(&own), None)
            .ok()
            .unwrap();

        // Literal, clearly separated rectangles: `pdf()` draws every page's
        // text at the same spot, so rectangles from `find()` would overlap
        // across pages and not exercise the per-page filter below.
        let a_rect = [10.0, 10.0, 50.0, 50.0];
        let a = doc.mark_up(
            PageRef::own(0),
            Markup {
                rect: a_rect,
                color: markup::DEFAULT_COLOR,
                text: String::new(),
                ink: None,
                turn: Default::default(),
            },
        );
        doc.show(PageRef::own(1));
        let b_rect = [200.0, 200.0, 240.0, 240.0];
        doc.mark_up(
            PageRef::own(1),
            Markup {
                rect: b_rect,
                color: markup::DEFAULT_COLOR,
                text: String::new(),
                ink: None,
                turn: Default::default(),
            },
        );

        // A point inside `a`'s rectangle finds it; elsewhere on the same
        // page, or the same point on a different page, finds nothing.
        let inside_a = ((a_rect[0] + a_rect[2]) / 2.0, (a_rect[1] + a_rect[3]) / 2.0);
        assert_eq!(doc.markup_at(PageRef::own(0), inside_a), Some(a));
        assert_eq!(doc.markup_at(PageRef::own(0), (0.0, 0.0)), None);
        assert_eq!(doc.markup_at(PageRef::own(1), inside_a), None);

        // Deleting `a` directly (not through undo) removes it outright...
        assert_eq!(doc.delete_markup(a), Some(PageRef::own(0)));
        assert_eq!(doc.markups.len(), 1);

        // ...and keeps `history` in step with `markups`: the one change
        // left is `b`'s, so Undo takes that back, not a stale entry for
        // the `a` that direct deletion already removed.
        assert!(doc.undo());
        assert!(doc.markups.is_empty());
        assert_eq!(doc.current, PageRef::own(1));
        assert!(!doc.can_undo());

        let _ = std::fs::remove_file(own);
    }

    #[test]
    fn recognized_text_is_one_change_to_undo() {
        let path = pdf("ocr-undo", &["one", "two", "three"]);
        let mut doc = OpenDocument::load(&gio::File::for_path(&path), None)
            .ok()
            .unwrap();
        use crate::highlight::Highlight;
        use crate::ocr;
        let line = |text: &str| ocr::Line {
            rect: [10.0, 10.0, 60.0, 20.0],
            words: vec![ocr::Word {
                text: text.to_owned(),
                rect: [10.0, 10.0, 60.0, 20.0],
            }],
        };
        doc.highlight(
            PageRef::own(0),
            Highlight {
                rects: vec![[0.0, 0.0, 5.0, 5.0]],
                color: [1.0; 3],
            },
        );
        // Three pages recognized, one of them without text found.
        let found = |lines: Vec<ocr::Line>| ocr::Recognized {
            lines,
            replace: false,
        };
        doc.recognized(vec![
            (PageRef::own(0), found(vec![line("eins")])),
            (PageRef::own(1), found(Vec::new())),
            (PageRef::own(2), found(vec![line("drei")])),
        ]);
        assert!(doc.is_recognized(PageRef::own(0)) && doc.is_recognized(PageRef::own(2)));
        // Selectable and searchable at once, before saving.
        assert!(
            doc.page.text().unwrap().contains("eins"),
            "{:?}",
            doc.page.text()
        );
        let search = |doc: &OpenDocument, page: PageRef, query: &str| loop {
            if let crate::worker::Poll::Ready(found) = doc
                .background
                .find(page, query)
                .poll(std::time::Duration::from_secs(5))
            {
                break found.len();
            }
        };
        assert_eq!(search(&doc, PageRef::own(2), "drei"), 1);
        assert_eq!(
            search(&doc, PageRef::own(1), "two"),
            1,
            "other pages as they are"
        );
        // Redacted, not selectable any more.
        doc.redact(crate::redact::Redaction {
            rect: [0.0, 0.0, 100.0, 50.0],
            fill: [1.0; 3],
        });
        assert!(
            !doc.page
                .text()
                .map(|t| t.to_string())
                .unwrap_or_default()
                .contains("eins")
        );
        assert!(doc.undo());
        assert!(doc.page.text().unwrap().contains("eins"));
        assert!(
            !doc.is_recognized(PageRef::own(1)),
            "nothing found, nothing kept"
        );
        let edits = doc.edits();
        assert_eq!(edits.ocr.len(), 2);
        assert_eq!(edits.ocr[1].0, PageRef::own(2));
        // Recognized again, replacing: that counts, until undone.
        let again = ocr::Recognized {
            lines: vec![line("zwei")],
            replace: true,
        };
        doc.recognized(vec![(PageRef::own(0), again)]);
        assert!(doc.edits().ocr[0].1.replace);
        assert!(doc.page.text().unwrap().contains("zwei"));
        assert!(!doc.page.text().unwrap().contains("eins"));
        assert!(doc.undo());
        assert!(!doc.edits().ocr[0].1.replace);
        assert!(doc.page.text().unwrap().contains("eins"));
        // Deleted pages need none.
        assert!(doc.delete(&[2]));
        assert_eq!(doc.edits().ocr.len(), 1);
        assert!(doc.undo(), "the deletion");
        // One undo takes back the whole recognition, not the highlight.
        assert!(doc.undo());
        assert!(doc.edits().ocr.is_empty());
        doc.show(PageRef::own(0));
        assert_eq!(doc.page.text().unwrap().trim(), "one");
        assert_eq!(search(&doc, PageRef::own(2), "drei"), 0);
        assert_eq!(doc.edits().highlights.len(), 1);
    }
}
