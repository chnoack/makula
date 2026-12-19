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

/// Draw `page` onto `cr` as it looks on screen, but without its
/// annotations: each is hidden while drawing, then shown again. (Poppler
/// 25.02 can leave them out itself, but older ones cannot, and drawing the
/// page as printed would keep form fields and swap screen-only content for
/// print-only content.)
pub fn render_without_annotations(page: &poppler::Page, cr: &gtk::cairo::Context) {
    use gtk::glib::translate::{ToGlibPtr, from_glib_none};
    use poppler::prelude::AnnotExt;

    let shown: Vec<(poppler::Annot, poppler::AnnotFlag)> = page
        .annot_mapping()
        .iter()
        .filter_map(|mapping| {
            let mapping: *const poppler::ffi::PopplerAnnotMapping = mapping.to_glib_none().0;
            // SAFETY: the mapping is alive and owns a reference to its
            // annotation; `from_glib_none` takes another for our own.
            let annot: Option<poppler::Annot> = unsafe { from_glib_none((*mapping).annot) };
            let annot = annot?;
            let flags = annot.flags();
            (!flags.contains(poppler::AnnotFlag::HIDDEN)).then_some((annot, flags))
        })
        .collect();
    for (annot, flags) in &shown {
        annot.set_flags(*flags | poppler::AnnotFlag::HIDDEN);
    }
    page.render(cr);
    for (annot, flags) in &shown {
        annot.set_flags(*flags);
    }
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

    /// A white 100 × 100 page with a square annotation painted black.
    fn page_with_annotation() -> poppler::Document {
        use lopdf::{Object, Stream, dictionary};
        let mut doc = lopdf::Document::with_version("1.7");
        let look = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 40.into(), 40.into()] },
            b"0 g 0 0 40 40 re f".to_vec(),
        ));
        let square = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Square", "F" => 4,
            "Rect" => vec![30.into(), 30.into(), 70.into(), 70.into()],
            "AP" => dictionary! { "N" => look },
        });
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages, "Contents" => content,
            "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
            "Annots" => vec![Object::Reference(square)],
        });
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![page.into()], "Count" => 1 }.into(),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None).unwrap()
    }

    /// The middle pixel of a 100 × 100 page drawn by `draw`, as 0xRRGGBB.
    fn middle(draw: impl Fn(&gtk::cairo::Context)) -> u32 {
        use gtk::cairo;
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 100, 100).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().unwrap();
            draw(&cr);
        }
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let i = 50 * stride + 50 * 4;
        u32::from_ne_bytes(data[i..i + 4].try_into().unwrap()) & 0xff_ffff
    }

    #[test]
    fn draws_without_annotations_and_keeps_them() {
        let doc = page_with_annotation();
        let page = doc.page(0).unwrap();
        assert_eq!(middle(|cr| page.render(cr)), 0x000000);
        assert_eq!(middle(|cr| render_without_annotations(&page, cr)), 0xffffff);
        // Shown again afterwards.
        assert_eq!(middle(|cr| page.render(cr)), 0x000000);
    }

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
