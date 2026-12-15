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
    /// The pages shown, in order: deleted and moved pages until saved.
    pub(super) pages: PageOrder,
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
            pages: PageOrder::new(n_pages),
            page,
            rotations: vec![Rotation::default(); n_pages.max(0) as usize],
            password: password.map(str::to_owned),
        })
    }

    /// Number of pages shown.
    pub(super) fn n_pages(&self) -> i32 {
        self.pages.len()
    }

    /// Position of the current page among the pages shown.
    pub(super) fn position(&self) -> i32 {
        self.pages.position_of(self.page.index()).unwrap_or(0)
    }

    /// The page shown at `position`.
    pub(super) fn page_at(&self, position: i32) -> Option<poppler::Page> {
        self.document.page(self.pages.get(position)?)
    }

    /// Hide the current page and show the next one (the previous one at
    /// the end). Returns where it was; `None` for the last page left.
    pub(super) fn delete_current(&mut self) -> Option<i32> {
        let position = self.position();
        if !self.pages.delete(position) {
            return None;
        }
        self.page = self.page_at(position.min(self.n_pages() - 1))?;
        Some(position)
    }

    /// Move the page at `from` to `to`, and show it.
    pub(super) fn move_page(&mut self, from: i32, to: i32) -> bool {
        if !self.pages.move_page(from, to) {
            return false;
        }
        if let Some(page) = self.page_at(to) {
            self.page = page;
        }
        true
    }

    /// Undo the last deletion or move, and show the page it was about.
    pub(super) fn undo(&mut self) -> bool {
        let Some(index) = self.pages.undo() else {
            return false;
        };
        if let Some(page) = self.document.page(index) {
            self.page = page;
        }
        true
    }

    /// Unsaved changes, for `save`.
    pub(super) fn edits(&self) -> Edits {
        let deleted = self.pages.deleted(self.document.n_pages());
        Edits {
            rotations: self
                .rotations
                .iter()
                .enumerate()
                .filter(|(i, r)| r.degrees() != 0 && deleted.binary_search(i).is_err())
                .map(|(i, r)| (i, r.degrees()))
                .collect(),
            deleted,
            order: self.pages.order(),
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

/// The pages shown and their order, as indices into the file, with a
/// history to undo deleting and moving them.
#[derive(Debug)]
pub(super) struct PageOrder {
    shown: Vec<i32>,
    /// Earlier versions of `shown`, each with the page that was changed.
    history: Vec<(Vec<i32>, i32)>,
}

impl PageOrder {
    pub(super) fn new(n_pages: i32) -> Self {
        Self {
            shown: (0..n_pages.max(0)).collect(),
            history: Vec::new(),
        }
    }

    pub(super) fn len(&self) -> i32 {
        self.shown.len() as i32
    }

    pub(super) fn as_slice(&self) -> &[i32] {
        &self.shown
    }

    /// The page of the file shown at `position`.
    pub(super) fn get(&self, position: i32) -> Option<i32> {
        self.shown.get(usize::try_from(position).ok()?).copied()
    }

    /// Where page `index` of the file is shown.
    pub(super) fn position_of(&self, index: i32) -> Option<i32> {
        self.shown
            .iter()
            .position(|&i| i == index)
            .map(|p| p as i32)
    }

    /// Hide the page at `position`; never the last one left.
    pub(super) fn delete(&mut self, position: i32) -> bool {
        let Some(index) = self.get(position).filter(|_| self.shown.len() > 1) else {
            return false;
        };
        self.history.push((self.shown.clone(), index));
        self.shown.remove(position as usize);
        true
    }

    /// Move the page at `from` so that it ends up at `to`.
    pub(super) fn move_page(&mut self, from: i32, to: i32) -> bool {
        let (Some(index), Some(_)) = (self.get(from), self.get(to)) else {
            return false;
        };
        if from == to {
            return false;
        }
        self.history.push((self.shown.clone(), index));
        self.shown.remove(from as usize);
        self.shown.insert(to as usize, index);
        true
    }

    pub(super) fn can_undo(&self) -> bool {
        !self.history.is_empty()
    }

    /// Undo the last deletion or move. Returns the page it was about.
    pub(super) fn undo(&mut self) -> Option<i32> {
        let (shown, index) = self.history.pop()?;
        self.shown = shown;
        Some(index)
    }

    /// The pages of a file with `n_pages` pages that are not shown, ascending.
    pub(super) fn deleted(&self, n_pages: i32) -> Vec<usize> {
        let mut shown = vec![false; n_pages.max(0) as usize];
        for &i in &self.shown {
            if let Some(s) = shown.get_mut(i as usize) {
                *s = true;
            }
        }
        (0..shown.len()).filter(|&i| !shown[i]).collect()
    }

    /// The new order of the pages shown, if it differs from the file's.
    pub(super) fn order(&self) -> Option<Vec<usize>> {
        let moved = self.shown.windows(2).any(|w| w[0] > w[1]);
        moved.then(|| self.shown.iter().map(|&i| i as usize).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::PageOrder;

    #[test]
    fn deleting_and_undoing() {
        let mut pages = PageOrder::new(4);
        assert!(pages.delete(1));
        assert!(pages.delete(2));
        assert_eq!(pages.as_slice(), [0, 2]);
        assert_eq!(pages.deleted(4), [1, 3]);
        assert_eq!(pages.order(), None);
        assert_eq!(pages.undo(), Some(3));
        assert_eq!(pages.undo(), Some(1));
        assert_eq!(pages.as_slice(), [0, 1, 2, 3]);
        assert_eq!(pages.undo(), None);
    }

    #[test]
    fn never_deletes_the_last_page() {
        let mut pages = PageOrder::new(2);
        assert!(pages.delete(0));
        assert!(!pages.delete(0));
        assert!(!pages.delete(5));
        assert_eq!(pages.as_slice(), [1]);
    }

    #[test]
    fn moving_and_undoing() {
        let mut pages = PageOrder::new(4);
        assert!(pages.move_page(0, 3));
        assert_eq!(pages.as_slice(), [1, 2, 3, 0]);
        assert_eq!(pages.position_of(0), Some(3));
        assert_eq!(pages.order(), Some(vec![1, 2, 3, 0]));
        assert!(pages.move_page(2, 0));
        assert_eq!(pages.as_slice(), [3, 1, 2, 0]);
        assert!(!pages.move_page(1, 1));
        assert!(!pages.move_page(0, 4));
        assert_eq!(pages.undo(), Some(3));
        assert_eq!(pages.undo(), Some(0));
        assert_eq!(pages.order(), None);
    }

    #[test]
    fn moving_back_is_no_change() {
        let mut pages = PageOrder::new(3);
        pages.move_page(0, 2);
        pages.move_page(2, 0);
        assert_eq!(pages.order(), None);
        assert!(pages.can_undo());
    }

    #[test]
    fn deleted_and_moved_together() {
        let mut pages = PageOrder::new(4);
        pages.delete(0);
        pages.move_page(2, 0);
        assert_eq!(pages.as_slice(), [3, 1, 2]);
        assert_eq!(pages.deleted(4), [0]);
        assert_eq!(pages.order(), Some(vec![3, 1, 2]));
    }
}
