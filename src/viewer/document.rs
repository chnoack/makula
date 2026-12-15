//! The open PDF: poppler document, current page and unsaved edits.

use adw::prelude::*;
use gtk::gio;

use crate::rotation::Rotation;
use crate::save::Edits;
use crate::worker::Worker;

pub(super) struct OpenDocument {
    pub(super) file: gio::File,
    pub(super) document: poppler::Document,
    pub(super) name: String,
    /// The pages shown, in order, as indices into `document`: deleted pages
    /// are left out until the document is saved. Always in ascending order.
    pub(super) pages: Vec<i32>,
    /// Deleted pages, most recent last, for undo.
    pub(super) deleted: Vec<i32>,
    /// The page on screen. Kept alive so poppler can cache its text layout.
    pub(super) page: poppler::Page,
    /// Extra rotation per page of `document`, set with r / l / R / L.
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
            pages: (0..n_pages).collect(),
            deleted: Vec::new(),
            page,
            rotations: vec![Rotation::default(); n_pages.max(0) as usize],
            password: password.map(str::to_owned),
        })
    }

    /// Number of pages shown.
    pub(super) fn n_pages(&self) -> i32 {
        self.pages.len() as i32
    }

    /// Position of the current page among the pages shown.
    pub(super) fn position(&self) -> i32 {
        self.position_of(self.page.index()).unwrap_or(0)
    }

    /// Position of page `index` of `document` among the pages shown.
    pub(super) fn position_of(&self, index: i32) -> Option<i32> {
        self.pages.binary_search(&index).ok().map(|p| p as i32)
    }

    /// The page shown at `position`.
    pub(super) fn page_at(&self, position: i32) -> Option<poppler::Page> {
        let index = *self.pages.get(usize::try_from(position).ok()?)?;
        self.document.page(index)
    }

    /// Hide the current page and show the next one (the previous one at
    /// the end). Returns where it was; `None` for the last page left.
    pub(super) fn delete_current(&mut self) -> Option<i32> {
        if self.pages.len() < 2 {
            return None;
        }
        let position = self.position();
        self.deleted.push(self.pages.remove(position as usize));
        let next = position.min(self.n_pages() - 1);
        self.page = self.page_at(next)?;
        Some(position)
    }

    /// Show the most recently deleted page again, as the current page.
    /// Returns its position.
    pub(super) fn undo_delete(&mut self) -> Option<i32> {
        let index = self.deleted.pop()?;
        let Err(position) = self.pages.binary_search(&index) else {
            return None; // cannot happen: deleted pages are not shown
        };
        self.page = self.document.page(index)?;
        self.pages.insert(position, index);
        Some(position as i32)
    }

    /// Unsaved changes, for `save`.
    pub(super) fn edits(&self) -> Edits {
        let shown = |i: &usize| self.pages.binary_search(&(*i as i32)).is_ok();
        Edits {
            rotations: self
                .rotations
                .iter()
                .enumerate()
                .filter(|(i, r)| r.degrees() != 0 && shown(i))
                .map(|(i, r)| (i, r.degrees()))
                .collect(),
            deleted: (0..self.document.n_pages().max(0) as usize)
                .filter(|i| !shown(i))
                .collect(),
        }
    }

    pub(super) fn is_edited(&self) -> bool {
        !self.edits().is_empty()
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
