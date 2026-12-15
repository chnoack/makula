//! Writing changes back into the PDF file.
//!
//! Changes are appended as an *incremental update*: the original bytes are
//! kept as they are and only the modified page objects are added at the end.
//! The result is written to a temporary file next to the original, which then
//! atomically replaces it, so a failed save never leaves a broken PDF behind.

use std::fs;
use std::path::{Path, PathBuf};

use lopdf::{Document, IncrementalDocument, LoadOptions, Object, ObjectId};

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

/// Rotate pages of the PDF at `path` in place.
///
/// `rotations` holds `(page index, degrees clockwise)` pairs; pages with
/// 0° are skipped. `password` is needed for encrypted PDFs; the appended
/// changes are encrypted like the rest of the file. Returns an error message
/// suitable for the user.
pub fn save_rotations(
    path: &Path,
    rotations: &[(usize, u16)],
    password: Option<&str>,
) -> Result<(), String> {
    // Write through symlinks instead of replacing them.
    let path = fs::canonicalize(path).map_err(|e| e.to_string())?;
    let metadata = fs::metadata(&path).map_err(|e| e.to_string())?;
    if metadata.permissions().readonly() {
        return Err("The file is read-only".into());
    }

    let bytes = fs::read(&path).map_err(|e| e.to_string())?;
    // An empty password also opens files that only have an owner password.
    let options = LoadOptions::with_password(password.unwrap_or(""));
    let previous = Document::load_mem_with_options(&bytes, options).map_err(|e| e.to_string())?;
    let mut doc = IncrementalDocument::create_from(bytes, previous);
    let pages = doc.get_prev_documents().get_pages();

    for &(index, degrees) in rotations.iter().filter(|(_, d)| *d % 360 != 0) {
        let &id = pages
            .get(&(index as u32 + 1))
            .ok_or_else(|| format!("Page {} not found", index + 1))?;
        let current = inherited_rotation(doc.get_prev_documents(), id);
        let rotate = (current + degrees as i64).rem_euclid(360);
        doc.opt_clone_object_to_new_document(id)
            .map_err(|e| e.to_string())?;
        doc.new_document
            .get_object_mut(id)
            .and_then(Object::as_dict_mut)
            .map_err(|e| e.to_string())?
            .set("Rotate", Object::Integer(rotate));
    }

    let temp = temp_path(&path);
    let result = doc
        .save(&temp)
        .map_err(|e| e.to_string())
        .and_then(|file| file.sync_all().map_err(|e| e.to_string()))
        .and_then(|_| fs::set_permissions(&temp, metadata.permissions()).map_err(|e| e.to_string()))
        .and_then(|_| fs::rename(&temp, &path).map_err(|e| e.to_string()));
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

        save_rotations(&path, &[(0, 90), (2, 270)], None).unwrap();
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
        save_rotations(&path, &[(0, 90)], None).unwrap();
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

        assert!(save_rotations(&path, &[(0, 90)], None).is_err());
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
            assert!(save_rotations(&path, &[(0, 90)], None).is_err());
            assert!(save_rotations(&path, &[(0, 90)], Some("wrong")).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);

            save_rotations(&path, &[(0, 90)], Some("secret")).unwrap();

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
        save_rotations(&path, &[(1, 90)], None).unwrap();
        let doc = poppler_open(&path, None).unwrap();
        assert_eq!(doc.page(1).unwrap().size(), (400.0, 300.0));
        fs::remove_file(&path).unwrap();
        fs::remove_file(&plain).unwrap();
    }

    #[test]
    fn leaves_no_temp_file_behind() {
        let path = sample("temp");
        save_rotations(&path, &[(1, 180)], None).unwrap();
        assert!(!temp_path(&fs::canonicalize(&path).unwrap()).exists());
        fs::remove_file(&path).unwrap();
    }
}
