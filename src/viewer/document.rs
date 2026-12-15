//! The open PDF: poppler document, current page and unsaved rotations.

use adw::prelude::*;
use gtk::gio;

use crate::rotation::Rotation;
use crate::worker::Worker;

pub(super) struct OpenDocument {
    pub(super) file: gio::File,
    pub(super) document: poppler::Document,
    pub(super) name: String,
    pub(super) n_pages: i32,
    /// The page on screen. Kept alive so poppler can cache its text layout.
    pub(super) page: poppler::Page,
    /// Extra rotation per page, set with r / l / R / L.
    pub(super) rotations: Vec<Rotation>,
    /// The password the document was opened with (encrypted PDFs only),
    /// kept in memory for saving and reloading.
    pub(super) password: Option<String>,
    /// Renders the page on screen.
    pub(super) view: Worker,
    /// Renders thumbnails and searches, so neither holds up the page.
    pub(super) background: Worker,
}

pub(super) enum LoadError {
    /// The PDF needs a password, or the one given was wrong.
    Encrypted { name: String },
    /// Any other problem, as a message for the user.
    Failed(String),
}

impl OpenDocument {
    pub(super) fn load(file: &gio::File, password: Option<&str>) -> Result<Self, LoadError> {
        let name = file
            .path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| file.uri().to_string());
        let document = poppler::Document::from_gfile(file, password, gio::Cancellable::NONE)
            .map_err(|e| {
                if e.matches(poppler::Error::Encrypted) {
                    LoadError::Encrypted { name: name.clone() }
                } else {
                    LoadError::Failed(format!("Could not open “{name}”: {}", e.message()))
                }
            })?;
        let n_pages = document.n_pages();
        let page = document
            .page(0)
            .ok_or_else(|| LoadError::Failed(format!("“{name}” has no pages")))?;
        let uri = file.uri().to_string();
        let owned_password = password.map(str::to_owned);
        Ok(OpenDocument {
            view: Worker::spawn(uri.clone(), owned_password.clone()),
            background: Worker::spawn(uri, owned_password),
            file: file.clone(),
            document,
            name,
            n_pages,
            page,
            rotations: vec![Rotation::default(); n_pages.max(0) as usize],
            password: password.map(str::to_owned),
        })
    }

    /// Unsaved changes, as `(page index, degrees clockwise)`.
    pub(super) fn changes(&self) -> Vec<(usize, u16)> {
        self.rotations
            .iter()
            .enumerate()
            .filter(|(_, r)| r.degrees() != 0)
            .map(|(i, r)| (i, r.degrees()))
            .collect()
    }

    pub(super) fn is_edited(&self) -> bool {
        self.rotations.iter().any(|r| r.degrees() != 0)
    }

    pub(super) fn rotation(&self) -> Rotation {
        self.rotations
            .get(self.page.index() as usize)
            .copied()
            .unwrap_or_default()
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
