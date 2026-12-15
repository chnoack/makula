//! Writing changes back into the PDF file, or into a new one (Save As).
//!
//! Rotations are appended as an *incremental update* where possible: the
//! original bytes are kept as they are and only the modified page objects are
//! added at the end. Deleting pages, and Save As with a change of encryption,
//! rewrite the whole file instead, so deleted pages are really gone and not
//! just hidden behind an update. Either way the result is written to a temporary file next to
//! the target, which then atomically replaces it, so a failed save never
//! leaves a broken PDF behind.

use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{
    Document, EncryptionState, EncryptionVersion, IncrementalDocument, LoadOptions, Object,
    ObjectId,
};

/// Unsaved changes to a document. Page indices count from 0 and refer to
/// the file as it is on disk.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Edits {
    /// `(page index, degrees clockwise)`; pages with 0° are skipped.
    pub rotations: Vec<(usize, u16)>,
    /// Pages to remove.
    pub deleted: Vec<usize>,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.deleted.is_empty() && self.rotations.iter().all(|(_, d)| d % 360 == 0)
    }
}

/// The PDF's own `/Rotate` of a page, following inheritance from the page tree.
fn inherited_rotation(doc: &Document, page: ObjectId) -> i64 {
    let mut id = page;
    // The page tree is shallow; the limit only guards against broken files.
    for _ in 0..64 {
        let Ok(dict) = doc.get_dictionary(id) else {
            return 0;
        };
        if let Ok(rotate) = dict.get(b"Rotate") {
            return doc
                .dereference(rotate)
                .ok()
                .and_then(|(_, o)| o.as_i64().ok())
                .unwrap_or(0);
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => id = parent,
            Err(_) => return 0,
        }
    }
    0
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
        incremental(bytes, previous, &edits.rotations)?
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
            incremental(bytes, document, &edits.rotations)?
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

/// Pages to rotate as `(page object, new /Rotate)`.
fn new_rotations(
    doc: &Document,
    rotations: &[(usize, u16)],
) -> Result<Vec<(ObjectId, i64)>, String> {
    let pages = doc.get_pages();
    rotations
        .iter()
        .filter(|(_, d)| d % 360 != 0)
        .map(|&(index, degrees)| {
            let &id = pages
                .get(&(index as u32 + 1))
                .ok_or_else(|| format!("Page {} not found", index + 1))?;
            let rotate = (inherited_rotation(doc, id) + degrees as i64).rem_euclid(360);
            Ok((id, rotate))
        })
        .collect()
}

/// Append the rotations to `bytes` as an incremental update.
fn incremental(
    bytes: Vec<u8>,
    previous: Document,
    rotations: &[(usize, u16)],
) -> Result<Vec<u8>, String> {
    let changes = new_rotations(&previous, rotations)?;
    let mut doc = IncrementalDocument::create_from(bytes, previous);
    for (id, rotate) in changes {
        doc.opt_clone_object_to_new_document(id)
            .map_err(|e| e.to_string())?;
        doc.new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| e.to_string())?
            .set("Rotate", Object::Integer(rotate));
    }
    let mut out = Vec::new();
    doc.save_to(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// Write the whole (decrypted) document anew, optionally encrypted.
fn rewrite(mut doc: Document, edits: &Edits, encrypt: Option<&str>) -> Result<Vec<u8>, String> {
    for (id, rotate) in new_rotations(&doc, &edits.rotations)? {
        doc.get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| e.to_string())?
            .set("Rotate", Object::Integer(rotate));
    }
    if !edits.deleted.is_empty() {
        let n_pages = doc.get_pages().len();
        if let Some(&page) = edits.deleted.iter().find(|&&i| i >= n_pages) {
            return Err(format!("Page {} not found", page + 1));
        }
        if edits.deleted.len() >= n_pages {
            return Err("A PDF needs at least one page".into());
        }
        let numbers: Vec<u32> = edits.deleted.iter().map(|&i| i as u32 + 1).collect();
        // Removes the pages and every reference to them (outline entries,
        // links), then everything only they used: images, fonts, contents.
        doc.delete_pages(&numbers);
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
            deleted: Vec::new(),
        }
    }

    fn delete(deleted: &[usize]) -> Edits {
        Edits {
            rotations: Vec::new(),
            deleted: deleted.to_vec(),
        }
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
}
