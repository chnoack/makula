//! Writing changes back into the PDF file, or into a new one (Save As).
//!
//! Rotations and a new page order are appended as an *incremental update*
//! where possible: the
//! original bytes are kept as they are and only the modified page objects are
//! added at the end. Deleting pages, and Save As with a change of encryption,
//! rewrite the whole file instead, so deleted pages are really gone and not
//! just hidden behind an update. So does inserting the pages of other PDFs:
//! they are copied in with everything they use (contents, fonts, images,
//! annotations) and what belongs to them: form fields, layers and, in a
//! tagged document, their tags (see `insert`). Either way the result is written to a temporary file next to
//! the target, which then atomically replaces it, so a failed save never
//! leaves a broken PDF behind.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{
    Dictionary, Document, EncryptionState, EncryptionVersion, IncrementalDocument, LoadOptions,
    Object, ObjectId,
};

use crate::forms;
use crate::highlight::{self, Highlight};
use crate::markup::{self, Markup};
use crate::ocr;
use crate::page::PageRef;
use crate::redact::{self, Redaction};

mod insert;
use insert::copy_inserted_pages;

/// Unsaved changes to a document. Pages of file 0 are the document's own,
/// as it is on disk; the others come from `imports`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edits {
    /// `(page, degrees clockwise)`; pages with 0° are skipped.
    pub rotations: Vec<(PageRef, u16)>,
    /// Pages of the document's own file to remove, as indices.
    pub deleted: Vec<usize>,
    /// The pages the saved file has, in order, if they are not just the
    /// document's own pages that are kept, in their order.
    pub order: Option<Vec<PageRef>>,
    /// Files pages were inserted from: file 1, 2, … of the `PageRef`s.
    pub imports: Vec<Import>,
    /// Areas to redact, by page: those pages are flattened.
    pub redactions: Vec<(PageRef, Vec<Redaction>)>,
    /// Text to highlight in yellow, by page: appended, never rewriting what
    /// is already there.
    pub highlights: Vec<(PageRef, Vec<Highlight>)>,
    /// Rectangles to mark with a colored border, by page: appended, never
    /// rewriting what is already there.
    pub markups: Vec<(PageRef, Vec<Markup>)>,
    /// Text recognized on pages, by page: laid over them as invisible text,
    /// appended like highlights, without the words under redactions. Where
    /// it replaces their text, that goes first (rewriting the file).
    pub ocr: Vec<(PageRef, ocr::Recognized)>,
    /// Form fields filled in, `(page of the own file, field id, value)`:
    /// written into the file first, by poppler.
    pub fields: Vec<(i32, i32, forms::Value)>,
}

/// What to do when writing would invalidate digital signatures of the
/// document: rewriting the file changes the bytes they sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signatures {
    /// Don't write; fail with `SaveError::Signed`.
    Keep,
    /// Write anyway.
    Invalidate,
}

/// What saving did besides what was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Saved {
    /// Redacted pages turned into images: their text could not be removed
    /// precisely.
    pub flattened: usize,
    /// Pages whose text could not be replaced by the text recognized on
    /// them (it was not just invisible text): kept as they were, without it.
    pub not_replaced: usize,
}

/// Why a file was not written.
#[derive(Debug, Clone, PartialEq)]
pub enum SaveError {
    /// The document is signed, and saving would rewrite it
    /// (`Signatures::Keep`).
    Signed,
    /// Anything else, as a message for the user.
    Failed(String),
}

impl From<String> for SaveError {
    fn from(message: String) -> Self {
        SaveError::Failed(message)
    }
}

impl From<&str> for SaveError {
    fn from(message: &str) -> Self {
        SaveError::Failed(message.to_owned())
    }
}

/// A PDF pages were inserted from, as it was read then: what is saved is
/// what was shown, even if the file changed since.
#[derive(Clone, PartialEq)]
pub struct Import {
    /// The file's name, for messages.
    pub name: String,
    /// The file's bytes as read when its pages were shown, not re-read from
    /// disk on save.
    pub bytes: Arc<[u8]>,
    /// The password it was opened with, if it is encrypted.
    pub password: Option<String>,
}

/// Without the bytes, which could be many.
impl std::fmt::Debug for Import {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Import")
            .field("name", &self.name)
            .field("bytes", &self.bytes.len())
            .field("password", &self.password.as_ref().map(|_| "…"))
            .finish()
    }
}

impl Edits {
    /// Whether there is nothing to save: no need to touch the file at all.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty() && !self.changes_pages()
    }

    /// Whether anything besides form fields changes.
    fn changes_pages(&self) -> bool {
        !(self.deleted.is_empty()
            && self.order.is_none()
            && self.redactions.is_empty()
            && self.highlights.is_empty()
            && self.markups.is_empty()
            && self.ocr.is_empty()
            && self.rotations.iter().all(|(_, d)| d % 360 == 0))
    }

    /// Whether pages of other files are inserted.
    fn inserts(&self) -> bool {
        self.order.iter().flatten().any(|page| page.file != 0)
    }

    /// Whether the file has to be written anew, not just appended to.
    fn rewrites(&self) -> bool {
        !self.deleted.is_empty()
            || self.inserts()
            || !self.redactions.is_empty()
            // Appended, the text replaced would still be in the file.
            || self.ocr.iter().any(|(_, recognized)| recognized.replace)
    }
}

/// Page attributes that pages inherit from the page tree (PDF 32000, 7.7.3.4).
pub(crate) const INHERITABLE: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];

/// Attribute `key` of a page, following inheritance from the page tree.
pub(crate) fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &str) -> Option<&'a Object> {
    let mut id = page;
    // The page tree is shallow; the limit only guards against broken files.
    for _ in 0..64 {
        let dict = doc.get_dictionary(id).ok()?;
        if let Ok(value) = dict.get(key.as_bytes()) {
            return Some(value);
        }
        id = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

/// The PDF's own `/Rotate` of a page, following inheritance from the page tree.
pub(crate) fn inherited_rotation(doc: &Document, page: ObjectId) -> i64 {
    inherited(doc, page, "Rotate")
        .and_then(|rotate| doc.dereference(rotate).ok())
        .and_then(|(_, o)| o.as_i64().ok())
        .unwrap_or(0)
}

/// A path next to `path` to write to before the atomic rename, distinct per
/// process so two instances saving at once don't collide.
pub(crate) fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.makula-{}.tmp", std::process::id()))
}

/// Write `edits` into the PDF at `path`.
///
/// `password` is needed for encrypted PDFs; they stay encrypted with it.
/// Deleting or inserting pages rewrites the file: in a signed one only with
/// `Signatures::Invalidate`.
pub fn save(
    path: &Path,
    edits: &Edits,
    password: Option<&str>,
    signatures: Signatures,
) -> Result<Saved, SaveError> {
    let (path, permissions) = writable_target(path)?;
    let permissions = permissions.ok_or("The file no longer exists")?;
    let bytes = read_filled(&path, password, edits)?;
    let previous = load(&bytes, password)?;
    if edits.rewrites() && signatures == Signatures::Keep && is_signed(&previous) {
        return Err(SaveError::Signed);
    }
    let (bytes, saved) = if !edits.changes_pages() {
        (bytes, Saved::default())
    } else if !edits.rewrites() {
        // The appended changes are encrypted like the rest of the file.
        (incremental(bytes, previous, edits)?, Saved::default())
    } else if previous.was_encrypted() {
        // Rewritten, the file needs its encryption anew. Without a password
        // (an owner-only protected file) that would drop its protection.
        let password = password.filter(|p| !p.is_empty()).ok_or(
            "Pages can only be deleted, inserted or redacted in a copy of this protected file (Save As)",
        )?;
        rewrite(previous, (&bytes, Some(password)), edits, Some(password))?
    } else {
        rewrite(previous, (&bytes, password), edits, None)?
    };
    write_atomically(&path, &bytes, Some(permissions))?;
    Ok(saved)
}

/// Save the PDF at `source` with its unsaved `edits` as `target`.
///
/// `password` opens `source` if it is encrypted. With `encrypt` the new file
/// is encrypted with AES-256 and needs that password to be opened; without,
/// it is not encrypted. An existing `target` is replaced (keeping its
/// permissions); `target` may also be `source` itself. If that means
/// rewriting a signed PDF, only with `Signatures::Invalidate`: `source`
/// itself keeps its signatures, unless it is `target`.
pub fn save_as(
    source: &Path,
    password: Option<&str>,
    edits: &Edits,
    target: &Path,
    encrypt: Option<&str>,
    signatures: Signatures,
) -> Result<Saved, SaveError> {
    if encrypt.is_some_and(str::is_empty) {
        return Err("The password must not be empty".into());
    }
    let (target, permissions) = writable_target(target)?;
    let bytes = read_filled(source, password, edits)?;
    let document = load(&bytes, password)?;

    let appends = encrypt.is_none() && !document.was_encrypted() && !edits.rewrites();
    if !appends && signatures == Signatures::Keep && is_signed(&document) {
        return Err(SaveError::Signed);
    }
    let (bytes, saved) = if appends {
        // Plain to plain: keep the original bytes, as Save does.
        if !edits.changes_pages() {
            (bytes, Saved::default())
        } else {
            (incremental(bytes, document, edits)?, Saved::default())
        }
    } else {
        rewrite(document, (&bytes, password), edits, encrypt)?
    };
    write_atomically(&target, &bytes, permissions)?;
    Ok(saved)
}

/// The PDF at `source` with its unsaved `edits`, as saving would write it,
/// to render: unencrypted where it is rewritten, else needing `password`
/// as before. Nothing is written.
pub fn edited(source: &Path, password: Option<&str>, edits: &Edits) -> Result<Vec<u8>, String> {
    let bytes = read_filled(source, password, edits)?;
    if !edits.changes_pages() {
        return Ok(bytes);
    }
    let document = load(&bytes, password)?;
    if edits.rewrites() {
        Ok(rewrite(document, (&bytes, password), edits, None)?.0)
    } else {
        incremental(bytes, document, edits)
    }
}

/// The file at `path`, with the form fields of `edits` filled in.
fn read_filled(path: &Path, password: Option<&str>, edits: &Edits) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    forms::fill(bytes, password, &edits.fields)
}

/// Resolve symlinks of an existing `path` and refuse read-only files.
/// Returns the path to write and the permissions to keep, if it exists.
pub(crate) fn writable_target(path: &Path) -> Result<(PathBuf, Option<Permissions>), String> {
    match fs::canonicalize(path) {
        Ok(path) => {
            let permissions = fs::metadata(&path)
                .map_err(|e| e.to_string())?
                .permissions();
            if permissions.readonly() {
                return Err("The file is read-only".into());
            }
            Ok((path, Some(permissions)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((path.to_owned(), None)),
        Err(e) => Err(e.to_string()),
    }
}

/// Parse (and decrypt) a PDF. An empty password also opens files that only
/// have an owner password.
pub(crate) fn load(bytes: &[u8], password: Option<&str>) -> Result<Document, String> {
    let options = LoadOptions::with_password(password.unwrap_or(""));
    Document::load_mem_with_options(bytes, options).map_err(|e| e.to_string())
}

/// Whether the form field (or widget) `field` holds a digital signature:
/// a signature field with a value, both perhaps inherited.
fn is_signature(doc: &Document, field: ObjectId) -> bool {
    let (mut kind, mut value) = (None, None);
    let mut node = Some(field);
    // The field tree is shallow; the limit only guards against broken files.
    for _ in 0..64 {
        let Some(dict) = node.and_then(|id| doc.get_dictionary(id).ok()) else {
            break;
        };
        kind = kind.or_else(|| dict.get(b"FT").and_then(Object::as_name).ok());
        value = value.or_else(|| dict.get(b"V").ok().filter(|v| !matches!(v, Object::Null)));
        node = dict.get(b"Parent").and_then(Object::as_reference).ok();
    }
    kind == Some(b"Sig") && value.is_some()
}

/// Whether `doc` holds digital signatures.
fn is_signed(doc: &Document) -> bool {
    let Some(form) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|f| doc.dereference(f).ok())
        .and_then(|(_, f)| f.as_dict().ok())
    else {
        return false;
    };
    let fields = form
        .get(b"Fields")
        .ok()
        .and_then(|f| doc.dereference(f).ok());
    let mut stack: Vec<ObjectId> = match fields {
        Some((_, Object::Array(fields))) => fields
            .iter()
            .filter_map(|f| f.as_reference().ok())
            .collect(),
        _ => Vec::new(),
    };
    let mut seen = std::collections::BTreeSet::new();
    while let Some(field) = stack.pop() {
        if !seen.insert(field) {
            continue;
        }
        if is_signature(doc, field) {
            return true;
        }
        if let Ok(Object::Array(kids)) = doc
            .get_dictionary(field)
            .and_then(|f| f.get(b"Kids"))
            .and_then(|k| doc.dereference(k).map(|(_, k)| k))
        {
            stack.extend(kids.iter().filter_map(|k| k.as_reference().ok()));
        }
    }
    false
}

/// The page objects of the pages of `doc`, in order.
pub(crate) fn page_ids(doc: &Document) -> Vec<ObjectId> {
    doc.get_pages().into_values().collect()
}

/// The page objects of `PageRef`s: the document's own pages as it was
/// loaded, and the pages copied in from other files.
struct PageIds {
    /// Indexed like the document's own pages as it was loaded, before any
    /// deletion or reordering.
    own: Vec<ObjectId>,
    /// Pages copied in by `copy_inserted_pages`, keyed by the `PageRef` they
    /// were inserted as.
    imported: HashMap<PageRef, ObjectId>,
}

impl PageIds {
    /// The page object a `PageRef` from `Edits` now refers to.
    fn get(&self, page: PageRef) -> Result<ObjectId, String> {
        let id = match page.file {
            0 => usize::try_from(page.index)
                .ok()
                .and_then(|i| self.own.get(i))
                .copied(),
            _ => self.imported.get(&page).copied(),
        };
        id.ok_or_else(|| format!("Page {} not found", page.index + 1))
    }

    /// `edits.order` with page objects.
    fn order(&self, edits: &Edits) -> Result<Option<Vec<ObjectId>>, String> {
        edits
            .order
            .as_ref()
            .map(|order| order.iter().map(|&p| self.get(p)).collect())
            .transpose()
    }

    /// `edits.rotations` with page objects.
    fn rotations(&self, edits: &Edits) -> Result<Vec<(ObjectId, u16)>, String> {
        edits
            .rotations
            .iter()
            .map(|&(p, degrees)| Ok((self.get(p)?, degrees)))
            .collect()
    }
}

/// The page objects and page tree nodes changed by `rotations` (page
/// objects and degrees) and a new page `order`, in their new versions.
///
/// A new order replaces the page tree with one flat list of pages under the
/// root node. Attributes the pages inherited from their old parents are
/// copied into them, so they look the same afterwards.
fn changed_pages(
    doc: &Document,
    rotations: &[(ObjectId, u16)],
    order: Option<&[ObjectId]>,
) -> Result<BTreeMap<ObjectId, Dictionary>, String> {
    let error = |e: lopdf::Error| e.to_string();
    let mut changed: BTreeMap<ObjectId, Dictionary> = BTreeMap::new();
    fn edit<'a>(
        doc: &Document,
        changed: &'a mut BTreeMap<ObjectId, Dictionary>,
        id: ObjectId,
    ) -> Result<&'a mut Dictionary, String> {
        Ok(match changed.entry(id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let dict = doc.get_dictionary(id).map_err(|e| e.to_string())?;
                entry.insert(dict.clone())
            }
        })
    }

    if let Some(order) = order {
        let root = doc
            .catalog()
            .and_then(|catalog| catalog.get(b"Pages"))
            .and_then(Object::as_reference)
            .map_err(error)?;
        for &page in order {
            let own = doc.get_dictionary(page).map_err(error)?;
            let missing: Vec<(&str, Object)> = INHERITABLE
                .iter()
                .filter(|key| !own.has(key.as_bytes()))
                .filter_map(|&key| Some((key, inherited(doc, page, key)?.clone())))
                .collect();
            let dict = edit(doc, &mut changed, page)?;
            for (key, value) in missing {
                dict.set(key, value);
            }
            dict.set("Parent", Object::Reference(root));
        }
        let kids = order.iter().map(|&id| Object::Reference(id)).collect();
        let tree = edit(doc, &mut changed, root)?;
        tree.set("Kids", Object::Array(kids));
        tree.set("Count", Object::Integer(order.len() as i64));
    }

    for &(page, degrees) in rotations.iter().filter(|(_, d)| d % 360 != 0) {
        let rotate = (inherited_rotation(doc, page) + i64::from(degrees)).rem_euclid(360);
        edit(doc, &mut changed, page)?.set("Rotate", Object::Integer(rotate));
    }
    Ok(changed)
}

/// View types of a destination (PDF 32000, 12.3.2.2).
const DESTINATION_VIEWS: [&[u8]; 8] = [
    b"XYZ", b"Fit", b"FitH", b"FitV", b"FitR", b"FitB", b"FitBH", b"FitBV",
];

/// Point destinations on the `deleted` pages (bookmarks, links, named
/// destinations) at the nearest page that stays: the next one, or the
/// previous one at the end, showing the whole page. Removing the page from
/// them instead would leave broken entries behind.
fn retarget_destinations(doc: &mut Document, deleted: &[usize]) {
    let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
    let kept = |i: usize| deleted.binary_search(&i).is_err();
    let mut target = BTreeMap::new();
    for (index, &id) in pages.iter().enumerate().filter(|&(i, _)| !kept(i)) {
        let after = (index..pages.len()).find(|&i| kept(i));
        let nearest = after.or_else(|| (0..index).rev().find(|&i| kept(i)));
        if let Some(nearest) = nearest {
            target.insert(id, pages[nearest]);
        }
    }

    fn visit(object: &mut Object, target: &BTreeMap<ObjectId, ObjectId>) {
        match object {
            Object::Array(items) => {
                let page = items.first().and_then(|o| o.as_reference().ok());
                let view = items.get(1).and_then(|o| o.as_name().ok());
                if let (Some(page), Some(view)) = (page, view)
                    && DESTINATION_VIEWS.contains(&view)
                {
                    if let Some(&nearest) = target.get(&page) {
                        *items = vec![Object::Reference(nearest), Object::Name(b"Fit".to_vec())];
                    }
                    return;
                }
                for item in items {
                    visit(item, target);
                }
            }
            Object::Dictionary(dict) => {
                for (_, value) in dict.iter_mut() {
                    visit(value, target);
                }
            }
            Object::Stream(stream) => {
                for (_, value) in stream.dict.iter_mut() {
                    visit(value, target);
                }
            }
            _ => {}
        }
    }
    for object in doc.objects.values_mut() {
        visit(object, &target);
    }
}

/// Append rotations and a new page order (not deletions or inserted pages)
/// to `bytes` as an incremental update.
fn incremental(bytes: Vec<u8>, previous: Document, edits: &Edits) -> Result<Vec<u8>, String> {
    debug_assert!(!edits.rewrites());
    let ids = PageIds {
        own: page_ids(&previous),
        imported: HashMap::new(),
    };
    let (order, rotations) = (ids.order(edits)?, ids.rotations(edits)?);
    let changed = changed_pages(&previous, &rotations, order.as_deref())?;
    let mut doc = IncrementalDocument::create_from(bytes, previous);
    for (id, dict) in changed {
        doc.new_document.set_object(id, Object::Dictionary(dict));
    }
    apply_highlights_incrementally(&mut doc, &ids, edits)?;
    apply_markups_incrementally(&mut doc, &ids, edits)?;
    apply_ocr_incrementally(&mut doc, &ids, edits)?;
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Append `edits.highlights` to `doc` as incremental updates: new content
/// streams and `ExtGState`s, nothing existing touched. Geometry is read from
/// the file as it was before this save, cloned so it can be read while `doc`
/// is written to.
fn apply_highlights_incrementally(
    doc: &mut IncrementalDocument,
    ids: &PageIds,
    edits: &Edits,
) -> Result<(), String> {
    if edits.highlights.is_empty() {
        return Ok(());
    }
    let geometry = doc.get_prev_documents().clone();
    for (page, highlights) in &edits.highlights {
        let id = ids.get(*page)?;
        let size = highlight::page_size(&geometry, id);
        highlight::apply_incremental(doc, &geometry, id, size, highlights)?;
    }
    Ok(())
}

/// Append `edits.markups` to `doc` as incremental updates: new content
/// streams and `ExtGState`s, nothing existing touched. Geometry is read from
/// the file as it was before this save, cloned so it can be read while `doc`
/// is written to.
fn apply_markups_incrementally(
    doc: &mut IncrementalDocument,
    ids: &PageIds,
    edits: &Edits,
) -> Result<(), String> {
    if edits.markups.is_empty() {
        return Ok(());
    }
    let geometry = doc.get_prev_documents().clone();
    for (page, markups) in &edits.markups {
        let id = ids.get(*page)?;
        let size = markup::page_size(&geometry, id);
        markup::apply_incremental(doc, &geometry, id, size, markups)?;
    }
    Ok(())
}

/// Append `edits.ocr` to `doc` as incremental updates, like highlights.
fn apply_ocr_incrementally(
    doc: &mut IncrementalDocument,
    ids: &PageIds,
    edits: &Edits,
) -> Result<(), String> {
    if edits.ocr.is_empty() {
        return Ok(());
    }
    let geometry = doc.get_prev_documents().clone();
    for (page, found) in &edits.ocr {
        let id = ids.get(*page)?;
        let size = highlight::page_size(&geometry, id);
        let lines = recognized(edits, *page, &found.lines);
        ocr::layer::apply_incremental(doc, &geometry, id, size, &lines)?;
    }
    Ok(())
}

/// The `lines` recognized on `page`, without the words under the page's
/// redactions in `edits`.
fn recognized(edits: &Edits, page: PageRef, lines: &[ocr::Line]) -> Vec<ocr::Line> {
    let areas: Vec<[f64; 4]> = redactions_on(edits, page).iter().map(|r| r.rect).collect();
    ocr::layer::without(lines, &areas)
}

/// The redactions `edits` makes on `page`.
fn redactions_on(edits: &Edits, page: PageRef) -> Vec<Redaction> {
    edits
        .redactions
        .iter()
        .filter(|(p, _)| *p == page)
        .flat_map(|(_, redactions)| redactions.iter().copied())
        .collect()
}

/// Write the whole (decrypted) document anew, optionally encrypted.
/// `original` is the file `doc` was loaded from, with its password, to
/// render pages to redact.
fn rewrite(
    mut doc: Document,
    original: (&[u8], Option<&str>),
    edits: &Edits,
    encrypt: Option<&str>,
) -> Result<(Vec<u8>, Saved), String> {
    // Page indices refer to the document as loaded: resolve them first.
    let own = page_ids(&doc);
    if !edits.deleted.is_empty() {
        let n_pages = doc.get_pages().len();
        if let Some(&page) = edits.deleted.iter().find(|&&i| i >= n_pages) {
            return Err(format!("Page {} not found", page + 1));
        }
        if edits.deleted.len() >= n_pages {
            return Err("A PDF needs at least one page".into());
        }
        retarget_destinations(&mut doc, &edits.deleted);
        let numbers: Vec<u32> = edits.deleted.iter().map(|&i| i as u32 + 1).collect();
        // Removes the pages and every other reference to them.
        doc.delete_pages(&numbers);
    }
    let imported = copy_inserted_pages(&mut doc, edits)?;
    let ids = PageIds { own, imported };
    let mut originals = Originals {
        original,
        imports: &edits.imports,
        files: HashMap::new(),
    };
    let flattened = redact_pages(&mut doc, &ids, &mut originals, edits)?;
    let not_replaced = replace_text(&mut doc, &ids, &mut originals, edits)?;
    // Highlights overlay whatever a page's content now is (flattened or
    // not), before its rotation (read below) changes.
    for (page, highlights) in &edits.highlights {
        let id = ids.get(*page)?;
        let size = highlight::page_size(&doc, id);
        highlight::apply_rewrite(&mut doc, id, size, highlights)?;
    }
    for (page, markups) in &edits.markups {
        let id = ids.get(*page)?;
        let size = markup::page_size(&doc, id);
        markup::apply_rewrite(&mut doc, id, size, markups)?;
    }
    // Recognized text goes on last, after redaction, without what it hid.
    for (page, found) in edits.ocr.iter().filter(|(p, _)| !not_replaced.contains(p)) {
        let id = ids.get(*page)?;
        let size = highlight::page_size(&doc, id);
        let lines = recognized(edits, *page, &found.lines);
        ocr::layer::apply_rewrite(&mut doc, id, size, &lines)?;
    }
    // Rotations add to the page's own: after flattening, which keeps it.
    let (order, rotations) = (ids.order(edits)?, ids.rotations(edits)?);
    for (id, dict) in changed_pages(&doc, &rotations, order.as_deref())? {
        doc.objects.insert(id, Object::Dictionary(dict));
    }
    if !edits.deleted.is_empty()
        || order.is_some()
        || !edits.redactions.is_empty()
        // The text replaced must not stay in the file.
        || edits.ocr.iter().any(|(_, found)| found.replace)
    {
        // Drop what only deleted pages (or old page tree nodes) used:
        // images, fonts, contents.
        doc.prune_objects();
    }
    if let Some(password) = encrypt {
        // Encrypted files must have a file identifier.
        if doc.trailer.get(b"ID").is_err() {
            let id = random::<16>()?.to_vec();
            doc.trailer.set(
                "ID",
                Object::Array(vec![
                    Object::String(id.clone(), lopdf::StringFormat::Hexadecimal),
                    Object::String(id, lopdf::StringFormat::Hexadecimal),
                ]),
            );
        }
        let state = aes256(password)?;
        doc.encrypt(&state).map_err(|e| e.to_string())?;
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok((
        out,
        Saved {
            flattened,
            not_replaced: not_replaced.len(),
        },
    ))
}

/// The pages as their files have them, opened with poppler to render and
/// check them: the document's own file (with its password) and the
/// inserted ones.
struct Originals<'a> {
    original: (&'a [u8], Option<&'a str>),
    imports: &'a [Import],
    files: HashMap<usize, poppler::Document>,
}

impl Originals<'_> {
    fn page(&mut self, page: PageRef) -> Result<poppler::Page, String> {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.files.entry(page.file) {
            let (bytes, password) = match page.file {
                0 => (gtk::glib::Bytes::from(self.original.0), self.original.1),
                n => {
                    let import = self
                        .imports
                        .get(n - 1)
                        .ok_or("An inserted file is missing")?;
                    let bytes = gtk::glib::Bytes::from_owned(import.bytes.clone());
                    (bytes, import.password.as_deref())
                }
            };
            let file = poppler::Document::from_bytes(&bytes, password)
                .map_err(|e| format!("Could not render a page: {}", e.message()))?;
            entry.insert(file);
        }
        crate::page::poppler_page(&self.files[&page.file], page.index)
            .ok_or_else(|| format!("Page {} not found", page.index + 1))
    }
}

/// Redact the pages `edits` redacts: remove the text under the
/// redactions, check the result, and flatten the pages where that fails,
/// rendering them from the files they come from. Returns how many pages
/// were flattened.
fn redact_pages(
    doc: &mut Document,
    ids: &PageIds,
    originals: &mut Originals,
    edits: &Edits,
) -> Result<usize, String> {
    let mut flattened = 0;
    let mut edited = Vec::new();
    for (page, redactions) in &edits.redactions {
        let id = ids.get(*page)?;
        let original = originals.page(*page)?;
        match redact::redact_in_place(doc, id, original.size(), redactions) {
            Ok(in_place) => edited.push((id, original, redactions, in_place)),
            Err(_) => {
                redact::flatten_page(doc, id, &original, redactions)?;
                flattened += 1;
            }
        }
    }
    if edited.is_empty() {
        return Ok(flattened);
    }
    // Check the edited pages as poppler sees them, each followed by its
    // control, in a document of their own.
    let pages: Vec<(ObjectId, &[u8])> = edited
        .iter()
        .map(|(id, _, _, in_place)| (*id, &in_place.control[..]))
        .collect();
    let check = only_pages(doc, &pages)?;
    for (i, (id, original, redactions, in_place)) in edited.iter().enumerate() {
        let (id, i) = (*id, 2 * i as i32);
        let passed = match (check.page(i), check.page(i + 1)) {
            (Some(page), Some(control)) => {
                let removed = &in_place.removed;
                redact::verify(&page, &control, original, redactions, removed).is_ok()
            }
            _ => false,
        };
        if !passed {
            redact::flatten_page(doc, id, original, redactions)?;
            flattened += 1;
        }
    }
    Ok(flattened)
}

/// Remove the text that recognized text replaces, from the pages it was
/// recognized on (after their redaction): their invisible text (what an
/// earlier recognition left on a scan), in place and checked like
/// redaction. A page is never made an image for it: one whose text cannot
/// be removed so (visible text, say) stays as it was, without the new text.
/// Returns those pages.
fn replace_text(
    doc: &mut Document,
    ids: &PageIds,
    originals: &mut Originals,
    edits: &Edits,
) -> Result<HashSet<PageRef>, String> {
    let mut kept = HashSet::new();
    let mut stripped = Vec::new();
    for (page, _) in edits.ocr.iter().filter(|(_, found)| found.replace) {
        let id = ids.get(*page)?;
        let original = originals.page(*page)?;
        let before = doc
            .get_dictionary(id)
            .map_err(|e| e.to_string())?
            .get(b"Contents")
            .ok()
            .cloned();
        match redact::strip_invisible_text(doc, id, original.size()) {
            Ok(in_place) => stripped.push((*page, id, before, original, in_place)),
            Err(_) => {
                kept.insert(*page);
            }
        }
    }
    if stripped.is_empty() {
        return Ok(kept);
    }
    let pages: Vec<(ObjectId, &[u8])> = stripped
        .iter()
        .map(|(_, id, _, _, in_place)| (*id, &in_place.control[..]))
        .collect();
    let check = only_pages(doc, &pages)?;
    for (i, (page, id, before, original, in_place)) in stripped.into_iter().enumerate() {
        let i = 2 * i as i32;
        let redactions = redactions_on(edits, page);
        // No text left, and the page looks as it did.
        let passed = match (check.page(i), check.page(i + 1)) {
            (Some(edited), Some(control)) => {
                edited.text().is_none_or(|t| t.trim().is_empty())
                    && redact::verify(&edited, &control, &original, &redactions, &in_place.removed)
                        .is_ok()
            }
            _ => false,
        };
        if !passed {
            // Back as it was.
            let dict = doc.get_dictionary_mut(id).map_err(|e| e.to_string())?;
            match before {
                Some(contents) => dict.set("Contents", contents),
                None => {
                    dict.remove(b"Contents");
                }
            }
            kept.insert(page);
        }
    }
    Ok(kept)
}

/// `doc` with only `pages`, each followed by a copy of it with other
/// content, opened with poppler.
fn only_pages(doc: &Document, pages: &[(ObjectId, &[u8])]) -> Result<poppler::Document, String> {
    let mut copy = doc.clone();
    let tree = copy
        .catalog()
        .and_then(|c| c.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|e| e.to_string())?;
    let mut kids = Vec::new();
    for &(page, other) in pages {
        // What the page inherits from where it is in the tree, it keeps.
        let inherited: Vec<(&str, Object)> = INHERITABLE
            .iter()
            .filter_map(|&key| Some((key, inherited(&copy, page, key)?.clone())))
            .collect();
        let dict = copy.get_dictionary_mut(page).map_err(|e| e.to_string())?;
        for (key, value) in inherited {
            dict.set(key, value);
        }
        dict.set("Parent", tree);
        let mut twin = dict.clone();
        let content = copy.add_object(lopdf::Stream::new(Dictionary::new(), other.to_vec()));
        twin.set("Contents", content);
        kids.push(Object::from(page));
        kids.push(copy.add_object(twin).into());
    }
    let root = copy.get_dictionary_mut(tree).map_err(|e| e.to_string())?;
    root.set("Count", kids.len() as i64);
    root.set("Kids", kids);
    copy.trailer.remove(b"Encrypt");
    let mut bytes = Vec::new();
    copy.save_to(&mut bytes).map_err(|e| e.to_string())?;
    poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None)
        .map_err(|e| e.message().to_owned())
}

/// AES-256 (PDF 2.0, also read by every current viewer) with a random file
/// key. The password opens the file with all permissions.
fn aes256(password: &str) -> Result<EncryptionState, String> {
    let key = random::<32>()?;
    let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
    EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
        file_encryption_key: &key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: password,
        user_password: password,
        permissions: lopdf::Permissions::all(),
    })
    .map_err(|e| e.to_string())
}

/// Cryptographically random bytes for an encryption key or file identifier.
fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("No random numbers for the key: {e}"))?;
    Ok(bytes)
}

/// Write `bytes` to a temporary file next to `path`, then rename it over
/// `path`.
pub(crate) fn write_atomically(
    path: &Path,
    bytes: &[u8],
    permissions: Option<Permissions>,
) -> Result<(), String> {
    let temp = temp_path(path);
    let result = fs::File::create(&temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|_| match permissions {
            Some(permissions) => fs::set_permissions(&temp, permissions),
            None => Ok(()),
        })
        .and_then(|_| fs::rename(&temp, path))
        .map_err(|e| e.to_string());
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A three-page portrait PDF (400 × 300 points) with a text layer.
    fn sample(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("makula-save-{}-{name}.pdf", std::process::id()));
        let surface = cairo::PdfSurface::new(300.0, 400.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        for text in ["one", "two", "three"] {
            cr.move_to(40.0, 60.0);
            cr.show_text(text).unwrap();
            cr.show_page().unwrap();
        }
        surface.finish();
        path
    }

    fn turn(rotations: &[(usize, u16)]) -> Edits {
        Edits {
            rotations: rotations
                .iter()
                .map(|&(i, d)| (PageRef::own(i as i32), d))
                .collect(),
            ..Edits::default()
        }
    }

    fn delete(deleted: &[usize]) -> Edits {
        Edits {
            deleted: deleted.to_vec(),
            ..Edits::default()
        }
    }

    /// `qpdf --check`; passes without qpdf.
    fn qpdf_check(path: &Path) -> bool {
        match std::process::Command::new("qpdf")
            .arg("--check")
            .arg(path)
            .output()
        {
            Ok(out) => out.status.success(),
            Err(_) => true,
        }
    }

    fn own(indices: &[usize]) -> Vec<PageRef> {
        indices.iter().map(|&i| PageRef::own(i as i32)).collect()
    }

    fn reorder(order: &[usize]) -> Edits {
        Edits {
            order: Some(own(order)),
            ..Edits::default()
        }
    }

    /// A PDF whose pages inherit everything from a nested page tree: media
    /// box and rotation from the root, fonts from an intermediate node.
    fn nested_sample(name: &str) -> PathBuf {
        nested_sample_with(name, ["one", "two", "three"])
    }

    /// `nested_sample` with other texts on its pages.
    fn nested_sample_with(name: &str, texts: [&str; 3]) -> PathBuf {
        use lopdf::{Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let root = doc.new_object_id();
        let middle = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for text in texts {
            let content = format!("BT /F1 24 Tf 40 60 Td ({text}) Tj ET");
            let content = doc.add_object(Stream::new(dictionary! {}, content.into_bytes()));
            kids.push(Object::Reference(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => middle, "Contents" => content,
            })));
        }
        doc.objects.insert(
            middle,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Parent" => root, "Kids" => kids, "Count" => 3,
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
            }),
        );
        doc.objects.insert(
            root,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => vec![Object::Reference(middle)], "Count" => 3,
                "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()],
                "Rotate" => 90,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => root });
        doc.trailer.set("Root", catalog);
        let path =
            std::env::temp_dir().join(format!("makula-save-{}-{name}.pdf", std::process::id()));
        doc.save(&path).unwrap();
        path
    }

    fn texts(path: &Path, password: Option<&str>) -> Vec<String> {
        let doc = poppler_open(path, password).unwrap();
        (0..doc.n_pages())
            .map(|i| doc.page(i).unwrap().text().unwrap().trim().to_owned())
            .collect()
    }

    fn rotations(path: &Path) -> Vec<i64> {
        let doc = Document::load(path).unwrap();
        doc.get_pages()
            .values()
            .map(|&id| inherited_rotation(&doc, id))
            .collect()
    }

    fn poppler_sizes(path: &Path) -> Vec<(f64, f64)> {
        let uri = gtk::glib::filename_to_uri(path, None).unwrap();
        let doc = poppler::Document::from_file(&uri, None).unwrap();
        (0..doc.n_pages())
            .map(|i| doc.page(i).unwrap().size())
            .collect()
    }

    #[test]
    fn rotates_pages_in_place() {
        let path = sample("rotate");
        let original = fs::read(&path).unwrap();

        save(&path, &turn(&[(0, 90), (2, 270)]), None, Signatures::Keep).unwrap();
        assert_eq!(rotations(&path), vec![90, 0, 270]);

        // Incremental update: the original bytes are untouched.
        let saved = fs::read(&path).unwrap();
        assert!(saved.starts_with(&original) && saved.len() > original.len());

        // Poppler sees the new orientation, and the text layer survives.
        let sizes = poppler_sizes(&path);
        assert_eq!(sizes[0], (400.0, 300.0));
        assert_eq!(sizes[1], (300.0, 400.0));
        let uri = gtk::glib::filename_to_uri(&path, None).unwrap();
        let doc = poppler::Document::from_file(&uri, None).unwrap();
        assert!(doc.page(2).unwrap().text().unwrap().contains("three"));

        // Saving again adds to the stored rotation.
        save(&path, &turn(&[(0, 90)]), None, Signatures::Keep).unwrap();
        assert_eq!(rotations(&path), vec![180, 0, 270]);

        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn refuses_read_only_files() {
        let path = sample("readonly");
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&path, perms.clone()).unwrap();
        let before = fs::read(&path).unwrap();

        assert!(save(&path, &turn(&[(0, 90)]), None, Signatures::Keep).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);

        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&path, perms).unwrap();
        fs::remove_file(&path).unwrap();
    }

    /// Encrypt `path` with qpdf. Returns `None` (test skipped) without qpdf.
    fn encrypt(path: &Path, user: &str, owner: &str, bits: &str) -> Option<PathBuf> {
        let out = path.with_extension(format!("enc{bits}.pdf"));
        let status = std::process::Command::new("qpdf")
            // RC4 (128 bit) is weak, but common in older PDFs we must open.
            .args(["--allow-weak-crypto", "--encrypt", user, owner, bits, "--"])
            .arg(path)
            .arg(&out)
            .status()
            .ok()?;
        status.success().then_some(out)
    }

    fn poppler_open(path: &Path, password: Option<&str>) -> Result<poppler::Document, String> {
        let uri = gtk::glib::filename_to_uri(path, None).unwrap();
        poppler::Document::from_file(&uri, password).map_err(|e| e.to_string())
    }

    #[test]
    fn rotates_encrypted_pdfs_and_keeps_them_encrypted() {
        let plain = sample("encrypted");
        for bits in ["256", "128"] {
            let Some(path) = encrypt(&plain, "secret", "owner", bits) else {
                eprintln!("qpdf not available, skipping");
                return;
            };
            assert!(poppler_open(&path, None).is_err(), "AES/RC4 {bits}");

            // Without (or with a wrong) password nothing is written.
            let before = fs::read(&path).unwrap();
            assert!(save(&path, &turn(&[(0, 90)]), None, Signatures::Keep).is_err());
            assert!(save(&path, &turn(&[(0, 90)]), Some("wrong"), Signatures::Keep).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);

            save(&path, &turn(&[(0, 90)]), Some("secret"), Signatures::Keep).unwrap();

            // Still encrypted, now rotated, text intact.
            assert!(
                poppler_open(&path, None).is_err(),
                "{bits}: lost encryption"
            );
            let doc = poppler_open(&path, Some("secret")).unwrap();
            assert_eq!(doc.page(0).unwrap().size(), (400.0, 300.0), "{bits}");
            assert!(doc.page(1).unwrap().text().unwrap().contains("two"));
            let check = std::process::Command::new("qpdf")
                .args(["--password=secret", "--check"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(check.status.success(), "{bits}: qpdf --check failed");
            fs::remove_file(&path).unwrap();
        }
        fs::remove_file(&plain).unwrap();
    }

    #[test]
    fn rotates_pdfs_with_only_an_owner_password() {
        let plain = sample("owner-only");
        let Some(path) = encrypt(&plain, "", "owner", "256") else {
            eprintln!("qpdf not available, skipping");
            return;
        };
        save(&path, &turn(&[(1, 90)]), None, Signatures::Keep).unwrap();
        let doc = poppler_open(&path, None).unwrap();
        assert_eq!(doc.page(1).unwrap().size(), (400.0, 300.0));
        fs::remove_file(&path).unwrap();
        fs::remove_file(&plain).unwrap();
    }

    #[test]
    fn save_as_copies_and_rotates_without_touching_the_source() {
        let source = sample("as-source");
        let target = source.with_extension("copy.pdf");
        let original = fs::read(&source).unwrap();

        save_as(&source, None, &turn(&[]), &target, None, Signatures::Keep).unwrap();
        assert_eq!(
            fs::read(&target).unwrap(),
            original,
            "plain copy is byte-identical"
        );

        save_as(
            &source,
            None,
            &turn(&[(2, 90)]),
            &target,
            None,
            Signatures::Keep,
        )
        .unwrap();
        assert_eq!(fs::read(&source).unwrap(), original);
        assert!(
            fs::read(&target).unwrap().starts_with(&original),
            "incremental"
        );
        assert_eq!(rotations(&target), vec![0, 0, 90]);
        fs::remove_file(&target).unwrap();
        fs::remove_file(&source).unwrap();
    }

    #[test]
    fn save_as_encrypts_and_decrypts() {
        let source = sample("as-encrypt");
        let locked = source.with_extension("locked.pdf");
        let open = source.with_extension("open.pdf");

        assert!(
            save_as(
                &source,
                None,
                &turn(&[]),
                &locked,
                Some(""),
                Signatures::Keep
            )
            .is_err()
        );
        assert!(!locked.exists());

        save_as(
            &source,
            None,
            &turn(&[(0, 270)]),
            &locked,
            Some("pässwörd"),
            Signatures::Keep,
        )
        .unwrap();
        assert!(poppler_open(&locked, None).is_err(), "must need a password");
        assert!(poppler_open(&locked, Some("wrong")).is_err());
        let doc = poppler_open(&locked, Some("pässwörd")).unwrap();
        assert_eq!(doc.page(0).unwrap().size(), (400.0, 300.0));
        assert!(doc.page(2).unwrap().text().unwrap().contains("three"));
        if let Ok(out) = std::process::Command::new("qpdf")
            .args(["--password=pässwörd", "--check"])
            .arg(&locked)
            .output()
        {
            // Exit code 3 would mean warnings, e.g. a missing /ID.
            assert_eq!(
                out.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let info = String::from_utf8_lossy(&out.stdout);
            assert!(info.contains("AESv3") || info.contains("R = 6"), "{info}");
        }

        // An encrypted source saved without encryption opens freely.
        save_as(
            &locked,
            Some("pässwörd"),
            &turn(&[(1, 90)]),
            &open,
            None,
            Signatures::Keep,
        )
        .unwrap();
        let doc = poppler_open(&open, None).unwrap();
        assert_eq!(doc.page(0).unwrap().size(), (400.0, 300.0));
        assert_eq!(doc.page(1).unwrap().size(), (400.0, 300.0));
        assert!(doc.page(1).unwrap().text().unwrap().contains("two"));

        // Wrong source password: nothing is written.
        let other = source.with_extension("other.pdf");
        assert!(
            save_as(
                &locked,
                Some("nope"),
                &turn(&[]),
                &other,
                None,
                Signatures::Keep
            )
            .is_err()
        );
        assert!(!other.exists());

        for path in [&source, &locked, &open] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn save_as_can_replace_the_source_itself() {
        let source = sample("as-self");
        save_as(
            &source,
            None,
            &turn(&[(0, 90)]),
            &source,
            Some("x"),
            Signatures::Keep,
        )
        .unwrap();
        assert!(poppler_open(&source, None).is_err());
        assert_eq!(poppler_open(&source, Some("x")).unwrap().n_pages(), 3);
        fs::remove_file(&source).unwrap();
    }

    #[test]
    fn leaves_no_temp_file_behind() {
        let path = sample("temp");
        save(&path, &turn(&[(1, 180)]), None, Signatures::Keep).unwrap();
        assert!(!temp_path(&fs::canonicalize(&path).unwrap()).exists());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn deletes_pages_for_good() {
        let path = sample("delete");
        let mut edits = delete(&[1]);
        edits.rotations = vec![(PageRef::own(2), 90)];
        save(&path, &edits, None, Signatures::Keep).unwrap();
        assert_eq!(texts(&path, None), ["one", "three"]);
        assert_eq!(rotations(&path), vec![0, 90]);
        // Rewritten, not appended to: the page's text is gone from the file.
        let bytes = fs::read(&path).unwrap();
        let doc = Document::load_mem(&bytes).unwrap();
        assert_eq!(doc.get_pages().len(), 2);
        assert_eq!(bytes.windows(9).filter(|w| w == b"startxref").count(), 1);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn refuses_to_delete_every_page() {
        let path = sample("delete-all");
        let before = fs::read(&path).unwrap();
        assert!(save(&path, &delete(&[0, 1, 2]), None, Signatures::Keep).is_err());
        assert!(save(&path, &delete(&[3]), None, Signatures::Keep).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn deleting_keeps_encrypted_files_encrypted() {
        let plain = sample("delete-encrypted");
        let Some(path) = encrypt(&plain, "secret", "owner", "256") else {
            eprintln!("qpdf not available, skipping");
            return;
        };
        save(&path, &delete(&[0]), Some("secret"), Signatures::Keep).unwrap();
        assert!(poppler_open(&path, None).is_err());
        assert_eq!(texts(&path, Some("secret")), ["two", "three"]);

        fs::remove_file(&path).unwrap(); // the next file gets its name

        // Owner-only protection cannot be kept by a rewrite: refuse, and
        // leave it to Save As.
        let Some(owner_only) = encrypt(&plain, "", "owner", "256") else {
            return;
        };
        assert!(save(&owner_only, &delete(&[0]), None, Signatures::Keep).is_err());
        let copy = plain.with_extension("copy.pdf");
        save_as(
            &owner_only,
            None,
            &delete(&[0]),
            &copy,
            None,
            Signatures::Keep,
        )
        .unwrap();
        assert_eq!(texts(&copy, None), ["two", "three"]);
        for path in [&plain, &owner_only, &copy] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn save_as_deletes_pages() {
        let source = sample("as-delete");
        let target = source.with_extension("out.pdf");
        save_as(
            &source,
            None,
            &delete(&[0, 2]),
            &target,
            None,
            Signatures::Keep,
        )
        .unwrap();
        assert_eq!(texts(&target, None), ["two"]);
        assert_eq!(texts(&source, None), ["one", "two", "three"]);
        for path in [&source, &target] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn reorders_pages_in_place() {
        let path = sample("reorder");
        let original = fs::read(&path).unwrap();
        save(&path, &reorder(&[2, 0, 1]), None, Signatures::Keep).unwrap();
        assert_eq!(texts(&path, None), ["three", "one", "two"]);
        // An incremental update: the original bytes are untouched.
        assert!(fs::read(&path).unwrap().starts_with(&original));
        assert!(qpdf_check(&path));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reordered_pages_keep_what_they_inherited() {
        let path = nested_sample("nested");
        assert_eq!(texts(&path, None), ["one", "two", "three"]);
        let mut edits = reorder(&[1, 2, 0]);
        edits.rotations = vec![(PageRef::own(2), 90)];
        save(&path, &edits, None, Signatures::Keep).unwrap();
        assert_eq!(texts(&path, None), ["two", "three", "one"]);
        // Media box and rotation came from the root, fonts from the
        // intermediate node: all still apply, plus the new rotation.
        assert_eq!(rotations(&path), vec![90, 180, 90]);
        // Poppler reports sizes as shown: the 300 × 400 media box, turned.
        assert_eq!(
            poppler_sizes(&path),
            [(400.0, 300.0), (300.0, 400.0), (400.0, 300.0)]
        );
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn reorders_and_deletes_together() {
        let path = nested_sample("reorder-delete");
        let edits = Edits {
            deleted: vec![1],
            order: Some(own(&[2, 0])),
            ..Edits::default()
        };
        save(&path, &edits, None, Signatures::Keep).unwrap();
        assert_eq!(texts(&path, None), ["three", "one"]);
        assert!(qpdf_check(&path));
        let target = path.with_extension("as.pdf");
        save_as(
            &path,
            None,
            &reorder(&[1, 0]),
            &target,
            Some("pw"),
            Signatures::Keep,
        )
        .unwrap();
        assert_eq!(texts(&target, Some("pw")), ["one", "three"]);
        for path in [&path, &target] {
            fs::remove_file(path).unwrap();
        }
    }

    /// The page (as an index) and view of every bookmark, in order.
    fn bookmarks(path: &Path) -> Vec<(String, Option<usize>, Vec<u8>)> {
        let doc = Document::load(path).unwrap();
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        let outlines = doc
            .catalog()
            .unwrap()
            .get(b"Outlines")
            .unwrap()
            .as_reference()
            .unwrap();
        let mut item = doc
            .get_dictionary(outlines)
            .unwrap()
            .get(b"First")
            .ok()
            .cloned();
        let mut found = Vec::new();
        while let Some(Object::Reference(id)) = item {
            let dict = doc.get_dictionary(id).unwrap();
            let title = String::from_utf8_lossy(dict.get(b"Title").unwrap().as_str().unwrap());
            let dest = dict.get(b"Dest").unwrap().as_array().unwrap();
            let page = dest[0]
                .as_reference()
                .ok()
                .and_then(|p| pages.iter().position(|&q| q == p));
            let view = dest
                .get(1)
                .and_then(|v| v.as_name().ok())
                .unwrap_or_default()
                .to_vec();
            found.push((title.into_owned(), page, view));
            item = dict.get(b"Next").ok().cloned();
        }
        found
    }

    #[test]
    fn bookmarks_on_deleted_pages_move_to_the_nearest_page() {
        use lopdf::dictionary;
        let path = nested_sample("bookmarks");
        let mut doc = Document::load(&path).unwrap();
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        let outlines = doc.new_object_id();
        let ids: Vec<ObjectId> = (0..3).map(|_| doc.new_object_id()).collect();
        for (i, &id) in ids.iter().enumerate() {
            let mut item = dictionary! {
                "Title" => Object::string_literal(format!("to {}", i + 1)),
                "Parent" => outlines,
                "Dest" => vec![pages[i].into(), "XYZ".into(), 0.into(), 400.into(), Object::Null],
            };
            if i > 0 {
                item.set("Prev", ids[i - 1]);
            }
            if i < 2 {
                item.set("Next", ids[i + 1]);
            }
            doc.objects.insert(id, Object::Dictionary(item));
        }
        doc.objects.insert(
            outlines,
            Object::Dictionary(dictionary! {
                "Type" => "Outlines", "First" => ids[0], "Last" => ids[2], "Count" => 3,
            }),
        );
        let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_dictionary_mut(catalog)
            .unwrap()
            .set("Outlines", outlines);
        doc.save(&path).unwrap();

        save(&path, &delete(&[1, 2]), None, Signatures::Keep).unwrap();
        // Page 1 keeps its exact view; pages 2 and 3 are gone, and their
        // bookmarks show the whole of the only page left.
        let expected = [
            ("to 1".to_owned(), Some(0), b"XYZ".to_vec()),
            ("to 2".to_owned(), Some(0), b"Fit".to_vec()),
            ("to 3".to_owned(), Some(0), b"Fit".to_vec()),
        ];
        assert_eq!(bookmarks(&path), expected);
        assert!(qpdf_check(&path));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn deleted_pages_retarget_to_the_following_page() {
        let mut doc = Document::load(nested_sample("retarget")).unwrap();
        let pages: Vec<ObjectId> = doc.get_pages().into_values().collect();
        let mut link = Object::Array(vec![pages[1].into(), "Fit".into()]);
        // Not destinations: page tree arrays and other references stay.
        let kids = Object::Array(vec![pages[1].into(), pages[2].into()]);
        doc.objects.insert((900, 0), link.clone());
        doc.objects.insert((901, 0), kids.clone());
        retarget_destinations(&mut doc, &[1]);
        if let Object::Array(items) = &mut link {
            items[0] = pages[2].into();
        }
        assert_eq!(doc.objects[&(900, 0)], link);
        assert_eq!(doc.objects[&(901, 0)], kids);
    }

    /// Edits showing `pages` (file, index), with file 1 from `source`.
    fn insert(pages: &[(usize, i32)], source: &Path, password: Option<&str>) -> Edits {
        Edits {
            order: Some(
                pages
                    .iter()
                    .map(|&(file, index)| PageRef { file, index })
                    .collect(),
            ),
            imports: vec![Import {
                name: "source.pdf".into(),
                bytes: fs::read(source).unwrap().into(),
                password: password.map(str::to_owned),
            }],
            ..Edits::default()
        }
    }

    fn count_type(doc: &Document, kind: &[u8]) -> usize {
        doc.objects
            .values()
            .filter(|o| o.as_dict().is_ok_and(|d| d.has_type(kind)))
            .count()
    }

    #[test]
    fn inserts_pages_of_another_pdf() {
        use lopdf::dictionary;
        let path = sample("insert");
        // Its pages inherit a rotation of 90°, the media box and the font.
        let source = nested_sample_with("insert-source", ["four", "five", "six"]);
        // Links from "four" to "six", and from "five" to "four".
        {
            let mut doc = Document::load(&source).unwrap();
            let pages = page_ids(&doc);
            for (from, to) in [(0, 2), (1, 0)] {
                let link = doc.add_object(dictionary! {
                    "Type" => "Annot", "Subtype" => "Link",
                    "Rect" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "Dest" => vec![Object::Reference(pages[to]), "Fit".into()],
                });
                doc.get_dictionary_mut(pages[from])
                    .unwrap()
                    .set("Annots", vec![Object::Reference(link)]);
            }
            doc.save(&source).unwrap();
        }

        let mut edits = insert(&[(0, 0), (1, 1), (0, 1), (1, 0), (0, 2)], &source, None);
        edits.rotations = vec![(PageRef { file: 1, index: 0 }, 90)];
        save(&path, &edits, None, Signatures::Keep).unwrap();
        assert_eq!(texts(&path, None), ["one", "five", "two", "four", "three"]);
        // "four" turned on top of the 90° it inherited.
        assert_eq!(rotations(&path), vec![0, 90, 0, 180, 0]);
        assert_eq!(poppler_sizes(&path)[1], (400.0, 300.0));
        assert!(qpdf_check(&path));

        let doc = Document::load(&path).unwrap();
        // "six" did not come along, nor the page tree of `source`.
        assert_eq!(count_type(&doc, b"Page"), 5);
        assert_eq!(count_type(&doc, b"Pages"), 1);
        let pages = page_ids(&doc);
        let link_target = |page: ObjectId| {
            let annots = doc.get_dictionary(page).unwrap().get(b"Annots").unwrap();
            let link = annots.as_array().unwrap()[0].as_reference().unwrap();
            let dest = doc.get_dictionary(link).unwrap().get(b"Dest").unwrap();
            dest.as_array().unwrap()[0].clone()
        };
        assert_eq!(link_target(pages[1]), Object::Reference(pages[3]));
        assert_eq!(link_target(pages[3]), Object::Null);

        fs::remove_file(&path).unwrap();
        fs::remove_file(&source).unwrap();
    }

    #[test]
    fn inserts_pages_of_encrypted_pdfs_into_encrypted_ones() {
        let plain = sample("insert-encrypted");
        let plain_source = nested_sample_with("insert-encrypted-source", ["four", "five", "six"]);
        let (Some(path), Some(source)) = (
            encrypt(&plain, "secret", "owner", "256"),
            encrypt(&plain_source, "other", "owner", "256"),
        ) else {
            eprintln!("qpdf not available, skipping");
            return;
        };
        let pages = [(1, 2), (0, 0)];

        // The inserted file needs its own password.
        let before = fs::read(&path).unwrap();
        assert!(
            save(
                &path,
                &insert(&pages, &source, None),
                Some("secret"),
                Signatures::Keep
            )
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        // A file protected by an owner password only must be copied.
        assert!(
            save(
                &path,
                &insert(&pages, &source, Some("other")),
                None,
                Signatures::Keep
            )
            .is_err()
        );

        save(
            &path,
            &insert(&pages, &source, Some("other")),
            Some("secret"),
            Signatures::Keep,
        )
        .unwrap();
        assert!(poppler_open(&path, None).is_err());
        assert_eq!(texts(&path, Some("secret")), ["six", "one"]);

        // Save As can drop the encryption.
        let copy = path.with_extension("copy.pdf");
        let edits = insert(&[(0, 1), (1, 0)], &source, Some("other"));
        save_as(&path, Some("secret"), &edits, &copy, None, Signatures::Keep).unwrap();
        assert_eq!(texts(&copy, None), ["one", "four"]);

        for file in [plain, plain_source, path, source, copy] {
            fs::remove_file(file).unwrap();
        }
    }

    /// Sign the PDF at `path`, as far as `is_signed` can tell.
    fn sign(path: &Path) {
        use lopdf::dictionary;
        let mut doc = Document::load(path).unwrap();
        let page = page_ids(&doc)[0];
        let field = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig", "P" => page,
            "T" => Object::string_literal("signature"),
            "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
            "V" => dictionary! { "Type" => "Sig", "Filter" => "Adobe.PPKLite" },
        });
        doc.get_dictionary_mut(page)
            .unwrap()
            .set("Annots", vec![Object::Reference(field)]);
        let form = doc.add_object(dictionary! { "Fields" => vec![Object::Reference(field)] });
        doc.catalog_mut().unwrap().set("AcroForm", form);
        doc.save(path).unwrap();
    }

    #[test]
    fn asks_before_invalidating_signatures() {
        let path = sample("signed");
        sign(&path);
        let before = fs::read(&path).unwrap();

        // Deleting rewrites the file: not without permission.
        assert_eq!(
            save(&path, &delete(&[1]), None, Signatures::Keep),
            Err(SaveError::Signed)
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        // Save As to a new encryption rewrites the copy.
        let copy = path.with_extension("copy.pdf");
        assert_eq!(
            save_as(&path, None, &turn(&[]), &copy, Some("pw"), Signatures::Keep),
            Err(SaveError::Signed)
        );
        assert!(!copy.exists());

        // Rotating only appends to the file.
        save(&path, &turn(&[(0, 90)]), None, Signatures::Keep).unwrap();
        save(&path, &delete(&[1]), None, Signatures::Invalidate).unwrap();
        assert_eq!(texts(&path, None), ["one", "three"]);
        fs::remove_file(&path).unwrap();
    }
}
