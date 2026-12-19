//! Naming a page of a document that may be made of several files.

use std::fmt;
use std::str::FromStr;

/// Page `index` of `document`, if it has one: asked for a page it does not
/// have, poppler complains on the terminal before it returns none.
pub fn poppler_page(document: &poppler::Document, index: i32) -> Option<poppler::Page> {
    (0..document.n_pages())
        .contains(&index)
        .then(|| document.page(index))
        .flatten()
}

/// A page of one of the files that make up a document: file 0 is the
/// document's own file, the others were imported into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PageRef {
    /// Which file the page is in: 0 for the document's own file, otherwise
    /// a 1-based index into `OpenDocument::imports`.
    pub file: usize,
    /// The page's index in its file, from 0.
    pub index: i32,
}

impl PageRef {
    /// Page `index` of the document's own file.
    pub fn own(index: i32) -> Self {
        Self { file: 0, index }
    }
}

/// `file:index`, as stored in the thumbnail list.
impl fmt::Display for PageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.file, self.index)
    }
}

/// Parses the `file:index` format written by `Display`.
impl FromStr for PageRef {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, ()> {
        let (file, index) = s.split_once(':').ok_or(())?;
        Ok(Self {
            file: file.parse().map_err(|_| ())?,
            index: index.parse().map_err(|_| ())?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_text() {
        let page = PageRef { file: 2, index: 17 };
        assert_eq!(page.to_string().parse(), Ok(page));
        assert_eq!("x:1".parse::<PageRef>(), Err(()));
        assert_eq!("3".parse::<PageRef>(), Err(()));
    }

    #[test]
    fn orders_by_file_then_page() {
        assert!(PageRef::own(9) < PageRef { file: 1, index: 0 });
        assert!(PageRef::own(1) < PageRef::own(2));
    }
}
