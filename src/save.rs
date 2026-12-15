//! Writing changes back into the PDF file, or into a new one (Save As).
//!
//! Rotations and a new page order are appended as an *incremental update*
//! where possible: the
//! original bytes are kept as they are and only the modified page objects are
//! added at the end. Deleting pages, and Save As with a change of encryption,
//! rewrite the whole file instead, so deleted pages are really gone and not
//! just hidden behind an update. Either way the result is written to a temporary file next to
//! the target, which then atomically replaces it, so a failed save never
//! leaves a broken PDF behind.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{
    Dictionary, Document, EncryptionState, EncryptionVersion, IncrementalDocument, LoadOptions,
    Object, ObjectId,
};

/// Unsaved changes to a document. Page indices count from 0 and refer to
/// the file as it is on disk.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edits {
    /// `(page index, degrees clockwise)`; pages with 0° are skipped.
    pub rotations: Vec<(usize, u16)>,
    /// Pages to remove.
    pub deleted: Vec<usize>,
    /// The new order of the pages that are kept, if it changed.
    pub order: Option<Vec<usize>>,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.deleted.is_empty()
            && self.order.is_none()
            && self.rotations.iter().all(|(_, d)| d % 360 == 0)
    }
}

/// Page attributes that pages inherit from the page tree (PDF 32000, 7.7.3.4).
const INHERITABLE: [&str; 4] = ["Resources", "MediaBox", "CropBox", "Rotate"];

/// Attribute `key` of a page, following inheritance from the page tree.
fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &str) -> Option<&'a Object> {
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
fn inherited_rotation(doc: &Document, page: ObjectId) -> i64 {
    inherited(doc, page, "Rotate")
        .and_then(|rotate| doc.dereference(rotate).ok())
        .and_then(|(_, o)| o.as_i64().ok())
        .unwrap_or(0)
}

fn temp_path(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.makula-{}.tmp", std::process::id()))
}

/// Write `edits` into the PDF at `path`.
///
/// `password` is needed for encrypted PDFs; they stay encrypted with it.
/// Returns an error message suitable for the user.
pub fn save(path: &Path, edits: &Edits, password: Option<&str>) -> Result<(), String> {
    let (path, permissions) = writable_target(path)?;
    let permissions = permissions.ok_or("The file no longer exists")?;
    let bytes = fs::read(&path).map_err(|e| e.to_string())?;
    let previous = load(&bytes, password)?;
    let bytes = if edits.deleted.is_empty() {
        // The appended changes are encrypted like the rest of the file.
        incremental(bytes, previous, edits)?
    } else if previous.was_encrypted() {
        // Rewritten, the file needs its encryption anew. Without a password
        // (an owner-only protected file) that would drop its protection.
        let password = password
            .filter(|p| !p.is_empty())
            .ok_or("Pages of this protected file can only be deleted in a copy (Save As)")?;
        rewrite(previous, edits, Some(password))?
    } else {
        rewrite(previous, edits, None)?
    };
    write_atomically(&path, &bytes, Some(permissions))
}

/// Save the PDF at `source` with its unsaved `edits` as `target`.
///
/// `password` opens `source` if it is encrypted. With `encrypt` the new file
/// is encrypted with AES-256 and needs that password to be opened; without,
/// it is not encrypted. An existing `target` is replaced (keeping its
/// permissions); `target` may also be `source` itself.
pub fn save_as(
    source: &Path,
    password: Option<&str>,
    edits: &Edits,
    target: &Path,
    encrypt: Option<&str>,
) -> Result<(), String> {
    if encrypt.is_some_and(str::is_empty) {
        return Err("The password must not be empty".into());
    }
    let (target, permissions) = writable_target(target)?;
    let bytes = fs::read(source).map_err(|e| e.to_string())?;
    let document = load(&bytes, password)?;

    let bytes = if encrypt.is_none() && !document.was_encrypted() && edits.deleted.is_empty() {
        // Plain to plain: keep the original bytes, as Save does.
        if edits.is_empty() {
            bytes
        } else {
            incremental(bytes, document, edits)?
        }
    } else {
        rewrite(document, edits, encrypt)?
    };
    write_atomically(&target, &bytes, permissions)
}

/// Resolve symlinks of an existing `path` and refuse read-only files.
/// Returns the path to write and the permissions to keep, if it exists.
fn writable_target(path: &Path) -> Result<(PathBuf, Option<Permissions>), String> {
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
fn load(bytes: &[u8], password: Option<&str>) -> Result<Document, String> {
    let options = LoadOptions::with_password(password.unwrap_or(""));
    Document::load_mem_with_options(bytes, options).map_err(|e| e.to_string())
}

/// The page objects of the pages `indices`.
fn page_ids(doc: &Document, indices: &[usize]) -> Result<Vec<ObjectId>, String> {
    let pages = doc.get_pages();
    indices
        .iter()
        .map(|&index| {
            pages
                .get(&(index as u32 + 1))
                .copied()
                .ok_or_else(|| format!("Page {} not found", index + 1))
        })
        .collect()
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

/// `edits.rotations` with page objects instead of page indices.
fn rotation_ids(doc: &Document, edits: &Edits) -> Result<Vec<(ObjectId, u16)>, String> {
    let indices: Vec<usize> = edits.rotations.iter().map(|&(i, _)| i).collect();
    let ids = page_ids(doc, &indices)?;
    Ok(ids
        .into_iter()
        .zip(edits.rotations.iter().map(|&(_, d)| d))
        .collect())
}

/// Append rotations and a new page order (not deletions) to `bytes` as an
/// incremental update.
fn incremental(bytes: Vec<u8>, previous: Document, edits: &Edits) -> Result<Vec<u8>, String> {
    debug_assert!(edits.deleted.is_empty());
    let order = edits
        .order
        .as_deref()
        .map(|order| page_ids(&previous, order))
        .transpose()?;
    let rotations = rotation_ids(&previous, edits)?;
    let changed = changed_pages(&previous, &rotations, order.as_deref())?;
    let mut doc = IncrementalDocument::create_from(bytes, previous);
    for (id, dict) in changed {
        doc.new_document.set_object(id, Object::Dictionary(dict));
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Write the whole (decrypted) document anew, optionally encrypted.
fn rewrite(mut doc: Document, edits: &Edits, encrypt: Option<&str>) -> Result<Vec<u8>, String> {
    // Page indices refer to the document as loaded: resolve them first.
    let order = edits
        .order
        .as_deref()
        .map(|order| page_ids(&doc, order))
        .transpose()?;
    let rotations = rotation_ids(&doc, edits)?;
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
    for (id, dict) in changed_pages(&doc, &rotations, order.as_deref())? {
        doc.objects.insert(id, Object::Dictionary(dict));
    }
    if !edits.deleted.is_empty() || order.is_some() {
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
    Ok(out)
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

fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0u8; N];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|e| format!("No random numbers for the key: {e}"))?;
    Ok(bytes)
}

/// Write `bytes` to a temporary file next to `path`, then rename it over
/// `path`.
fn write_atomically(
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
            rotations: rotations.to_vec(),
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

    fn reorder(order: &[usize]) -> Edits {
        Edits {
            order: Some(order.to_vec()),
            ..Edits::default()
        }
    }

    /// A PDF whose pages inherit everything from a nested page tree: media
    /// box and rotation from the root, fonts from an intermediate node.
    fn nested_sample(name: &str) -> PathBuf {
        use lopdf::{Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let root = doc.new_object_id();
        let middle = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let mut kids = Vec::new();
        for text in ["one", "two", "three"] {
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

        save(&path, &turn(&[(0, 90), (2, 270)]), None).unwrap();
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
        save(&path, &turn(&[(0, 90)]), None).unwrap();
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

        assert!(save(&path, &turn(&[(0, 90)]), None).is_err());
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
            assert!(save(&path, &turn(&[(0, 90)]), None).is_err());
            assert!(save(&path, &turn(&[(0, 90)]), Some("wrong")).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);

            save(&path, &turn(&[(0, 90)]), Some("secret")).unwrap();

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
        save(&path, &turn(&[(1, 90)]), None).unwrap();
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

        save_as(&source, None, &turn(&[]), &target, None).unwrap();
        assert_eq!(
            fs::read(&target).unwrap(),
            original,
            "plain copy is byte-identical"
        );

        save_as(&source, None, &turn(&[(2, 90)]), &target, None).unwrap();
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

        assert!(save_as(&source, None, &turn(&[]), &locked, Some("")).is_err());
        assert!(!locked.exists());

        save_as(&source, None, &turn(&[(0, 270)]), &locked, Some("pässwörd")).unwrap();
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
        save_as(&locked, Some("pässwörd"), &turn(&[(1, 90)]), &open, None).unwrap();
        let doc = poppler_open(&open, None).unwrap();
        assert_eq!(doc.page(0).unwrap().size(), (400.0, 300.0));
        assert_eq!(doc.page(1).unwrap().size(), (400.0, 300.0));
        assert!(doc.page(1).unwrap().text().unwrap().contains("two"));

        // Wrong source password: nothing is written.
        let other = source.with_extension("other.pdf");
        assert!(save_as(&locked, Some("nope"), &turn(&[]), &other, None).is_err());
        assert!(!other.exists());

        for path in [&source, &locked, &open] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn save_as_can_replace_the_source_itself() {
        let source = sample("as-self");
        save_as(&source, None, &turn(&[(0, 90)]), &source, Some("x")).unwrap();
        assert!(poppler_open(&source, None).is_err());
        assert_eq!(poppler_open(&source, Some("x")).unwrap().n_pages(), 3);
        fs::remove_file(&source).unwrap();
    }

    #[test]
    fn leaves_no_temp_file_behind() {
        let path = sample("temp");
        save(&path, &turn(&[(1, 180)]), None).unwrap();
        assert!(!temp_path(&fs::canonicalize(&path).unwrap()).exists());
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn deletes_pages_for_good() {
        let path = sample("delete");
        let mut edits = delete(&[1]);
        edits.rotations = vec![(2, 90)];
        save(&path, &edits, None).unwrap();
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
        assert!(save(&path, &delete(&[0, 1, 2]), None).is_err());
        assert!(save(&path, &delete(&[3]), None).is_err());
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
        save(&path, &delete(&[0]), Some("secret")).unwrap();
        assert!(poppler_open(&path, None).is_err());
        assert_eq!(texts(&path, Some("secret")), ["two", "three"]);

        fs::remove_file(&path).unwrap(); // the next file gets its name

        // Owner-only protection cannot be kept by a rewrite: refuse, and
        // leave it to Save As.
        let Some(owner_only) = encrypt(&plain, "", "owner", "256") else {
            return;
        };
        assert!(save(&owner_only, &delete(&[0]), None).is_err());
        let copy = plain.with_extension("copy.pdf");
        save_as(&owner_only, None, &delete(&[0]), &copy, None).unwrap();
        assert_eq!(texts(&copy, None), ["two", "three"]);
        for path in [&plain, &owner_only, &copy] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn save_as_deletes_pages() {
        let source = sample("as-delete");
        let target = source.with_extension("out.pdf");
        save_as(&source, None, &delete(&[0, 2]), &target, None).unwrap();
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
        save(&path, &reorder(&[2, 0, 1]), None).unwrap();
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
        edits.rotations = vec![(2, 90)];
        save(&path, &edits, None).unwrap();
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
            order: Some(vec![2, 0]),
            ..Edits::default()
        };
        save(&path, &edits, None).unwrap();
        assert_eq!(texts(&path, None), ["three", "one"]);
        assert!(qpdf_check(&path));
        let target = path.with_extension("as.pdf");
        save_as(&path, None, &reorder(&[1, 0]), &target, Some("pw")).unwrap();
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

        save(&path, &delete(&[1, 2]), None).unwrap();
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
}
