//! The links on a page and where they lead, read from Poppler: kept apart
//! from the widgets so they can be tested without a display.

use std::ffi::CStr;

use gtk::glib::translate::ToGlibPtr;
use poppler::ffi;

/// Where a link leads.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// A page of the same file (0-based), and how far down it the link
    /// points, in points from the top, if it says.
    Page { index: i32, top: Option<f64> },
    /// A step through the pages shown: a PDF's named actions.
    Step(Step),
    /// A web page, mail address or other URI.
    Uri(String),
    /// Something Makula does not follow, described for a message.
    Unsupported(&'static str),
}

/// The named actions a PDF can link to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Next,
    Previous,
    First,
    Last,
}

/// A link: the area it covers, in page points from the top left (as the
/// selection uses them), and where it leads.
#[derive(Debug, Clone, PartialEq)]
pub struct Link {
    pub area: [f64; 4],
    pub target: Target,
}

impl Link {
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        let [x1, y1, x2, y2] = self.area;
        (x1..=x2).contains(&x) && (y1..=y2).contains(&y)
    }
}

/// The links of `page`, a page of `document`, the topmost last.
pub fn links(document: &poppler::Document, page: &poppler::Page) -> Vec<Link> {
    let (_, height) = page.size();
    page.link_mapping()
        .iter()
        .filter_map(|mapping| {
            let mapping: *const ffi::PopplerLinkMapping = mapping.to_glib_none().0;
            // SAFETY: the mapping is alive for this call; Poppler fills in
            // its area and, for a link that does anything, its action.
            let (area, action) = unsafe { ((*mapping).area, (*mapping).action) };
            if action.is_null() {
                return None;
            }
            // SAFETY: as above: `action` belongs to the mapping.
            let target = unsafe { action_target(document, action) };
            // Poppler measures from the bottom left, the selection from
            // the top left.
            Some(Link {
                area: [area.x1, height - area.y2, area.x2, height - area.y1],
                target,
            })
        })
        .collect()
}

/// The link at `point`, the topmost if links overlap.
pub fn at(links: &[Link], point: (f64, f64)) -> Option<&Link> {
    links.iter().rev().find(|link| link.contains(point))
}

/// A string Poppler owns, if set.
///
/// # Safety
/// `text` is null or a NUL-terminated string alive during the call.
pub(crate) unsafe fn text(text: *const std::ffi::c_char) -> Option<String> {
    // SAFETY: as the caller promises.
    (!text.is_null()).then(|| {
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned()
    })
}

/// Where `action`, a link's or an outline entry's, leads.
///
/// # Safety
/// `action` points to a valid `PopplerAction` of `document`.
pub(crate) unsafe fn action_target(
    document: &poppler::Document,
    action: *const ffi::PopplerAction,
) -> Target {
    // SAFETY: every member of the union starts with its type; the member
    // read below is the one that type names.
    unsafe {
        match (*action).type_ {
            ffi::POPPLER_ACTION_GOTO_DEST => destination(document, (*action).goto_dest.dest),
            ffi::POPPLER_ACTION_URI => match text((*action).uri.uri) {
                Some(uri) => Target::Uri(uri),
                None => Target::Unsupported("a link without an address"),
            },
            ffi::POPPLER_ACTION_NAMED => match text((*action).named.named_dest).as_deref() {
                Some("NextPage") => Target::Step(Step::Next),
                Some("PrevPage") => Target::Step(Step::Previous),
                Some("FirstPage") => Target::Step(Step::First),
                Some("LastPage") => Target::Step(Step::Last),
                _ => Target::Unsupported("a viewer command"),
            },
            ffi::POPPLER_ACTION_GOTO_REMOTE => Target::Unsupported("a link to another file"),
            ffi::POPPLER_ACTION_LAUNCH => Target::Unsupported("a link that starts a program"),
            _ => Target::Unsupported("this kind of link"),
        }
    }
}

/// The page a destination names, looking named destinations up in
/// `document`.
///
/// # Safety
/// `dest` is null or points to a valid `PopplerDest`.
unsafe fn destination(document: &poppler::Document, dest: *const ffi::PopplerDest) -> Target {
    if dest.is_null() {
        return Target::Unsupported("a link without a destination");
    }
    // SAFETY: as the caller promises.
    let dest = unsafe { &*dest };
    if dest.type_ == ffi::POPPLER_DEST_NAMED {
        // SAFETY: a named destination has its name set.
        let Some(name) = (unsafe { text(dest.named_dest) }) else {
            return Target::Unsupported("a link without a destination");
        };
        return match document.find_dest(&name) {
            Some(found) => {
                let found: *const ffi::PopplerDest = found.to_glib_none().0;
                // SAFETY: `found` lives until the end of this arm, and is
                // never named again.
                unsafe { destination(document, found) }
            }
            None => Target::Unsupported("a link to a missing destination"),
        };
    }
    if dest.page_num < 1 {
        return Target::Unsupported("a link without a page");
    }
    let index = dest.page_num - 1;
    // `change_top` is a bit field the binding cannot name: the second bit
    // of the word that starts at `change_left`.
    let change_top = dest.change_left & 0b10 != 0;
    let with_top = matches!(
        dest.type_,
        ffi::POPPLER_DEST_XYZ
            | ffi::POPPLER_DEST_FITH
            | ffi::POPPLER_DEST_FITBH
            | ffi::POPPLER_DEST_FITR
    );
    let top = (with_top && (change_top || dest.type_ != ffi::POPPLER_DEST_XYZ))
        .then(|| crate::page::poppler_page(document, index))
        .flatten()
        .map(|page| (page.size().1 - dest.top).max(0.0));
    Target::Page { index, top }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lopdf::{Object, Stream, dictionary};

    /// Two 200 × 300 pages. Page 1 links to page 2 at 100 points below its
    /// top, to the destination "end" (page 2, whole page), to a web page,
    /// to the next page by name, and to a program; page 2 has no links.
    pub(crate) fn document() -> poppler::Document {
        let mut doc = lopdf::Document::with_version("1.7");
        let pages = doc.new_object_id();
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page = |doc: &mut lopdf::Document, annots: Vec<Object>| {
            doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages, "Contents" => content,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
                "Annots" => annots,
            })
        };
        let second = page(&mut doc, Vec::new());
        let rect = |y: i64| vec![10.into(), y.into(), 60.into(), (y + 20).into()];
        let link = |doc: &mut lopdf::Document, y: i64, key: &str, value: Object| {
            Object::Reference(doc.add_object(dictionary! {
                "Type" => "Annot", "Subtype" => "Link", "Rect" => rect(y), key => value,
            }))
        };
        let xyz = vec![
            second.into(),
            "XYZ".into(),
            0.into(),
            200.into(),
            Object::Null,
        ];
        let annots = vec![
            link(&mut doc, 270, "Dest", xyz.into()),
            link(&mut doc, 240, "Dest", Object::String(b"end".to_vec(), lopdf::StringFormat::Literal)),
            link(&mut doc, 210, "A", dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.org/") }.into()),
            link(&mut doc, 180, "A", dictionary! { "S" => "Named", "N" => "NextPage" }.into()),
            link(&mut doc, 150, "A", dictionary! { "S" => "Launch", "F" => Object::string_literal("x.sh") }.into()),
        ];
        let first = page(&mut doc, annots);
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Kids" => vec![first.into(), second.into()], "Count" => 2 }.into(),
        );
        let fit = vec![second.into(), "Fit".into()];
        let names = dictionary! { "Names" => vec![Object::string_literal("end"), fit.into()] };
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages,
            "Names" => dictionary! { "Dests" => names },
        });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn reads_where_links_lead() {
        let doc = document();
        let links = links(&doc, &doc.page(0).unwrap());
        let target_at = |y_from_top: f64| at(&links, (30.0, y_from_top)).map(|l| l.target.clone());
        // Page 2, 100 points below its top (y = 200 of 300).
        assert_eq!(
            target_at(20.0),
            Some(Target::Page {
                index: 1,
                top: Some(100.0)
            })
        );
        // A named destination: page 2, fitted whole, so no position.
        assert_eq!(
            target_at(50.0),
            Some(Target::Page {
                index: 1,
                top: None
            })
        );
        assert_eq!(
            target_at(80.0),
            Some(Target::Uri("https://example.org/".into()))
        );
        assert_eq!(target_at(110.0), Some(Target::Step(Step::Next)));
        assert!(matches!(target_at(140.0), Some(Target::Unsupported(_))));
        // Between the links, and beside them.
        assert_eq!(target_at(35.0), None);
        assert_eq!(at(&links, (100.0, 20.0)), None);
        assert!(super::links(&doc, &doc.page(1).unwrap()).is_empty());
    }

    #[test]
    fn areas_are_measured_from_the_top() {
        let doc = document();
        let links = links(&doc, &doc.page(0).unwrap());
        // The first link's rectangle is y 270..290 from the bottom of 300.
        assert_eq!(
            links.iter().map(|l| l.area).find(|a| a[1] < 15.0),
            Some([10.0, 10.0, 60.0, 30.0])
        );
    }
}
