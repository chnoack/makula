//! A document's table of contents (its outline, or bookmarks), read from
//! Poppler: kept apart from the widgets so it can be tested without a
//! display.

use gtk::glib::translate::ToGlibPtr;
use poppler::ffi;

use crate::links::{Target, action_target, text};

/// How deep entries nest, at most: deeper ones are left out.
const MAX_DEPTH: usize = 32;
/// How many entries are read, at most.
const MAX_ENTRIES: usize = 20_000;

/// An entry of the table of contents.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub title: String,
    pub target: Target,
    /// Whether the PDF asks for its children to be shown at first.
    pub open: bool,
    pub children: Vec<Entry>,
}

/// Whether `document` has a table of contents.
pub fn has_outline(document: &poppler::Document) -> bool {
    // SAFETY: the iterator Poppler returns is freed right away.
    unsafe {
        let iter = ffi::poppler_index_iter_new(document.to_glib_none().0);
        if iter.is_null() {
            return false;
        }
        ffi::poppler_index_iter_free(iter);
        true
    }
}

/// The table of contents of `document`; empty if it has none.
pub fn outline(document: &poppler::Document) -> Vec<Entry> {
    let mut budget = MAX_ENTRIES;
    // SAFETY: the iterator is Poppler's, used only here and freed after.
    unsafe {
        let iter = ffi::poppler_index_iter_new(document.to_glib_none().0);
        if iter.is_null() {
            return Vec::new();
        }
        let entries = entries(document, iter, 0, &mut budget);
        ffi::poppler_index_iter_free(iter);
        entries
    }
}

/// The entries from `iter` on, at `depth`, using up `budget`.
///
/// # Safety
/// `iter` is a valid index iterator of `document`.
unsafe fn entries(
    document: &poppler::Document,
    iter: *mut ffi::PopplerIndexIter,
    depth: usize,
    budget: &mut usize,
) -> Vec<Entry> {
    let mut read = Vec::new();
    loop {
        if *budget == 0 {
            break;
        }
        // SAFETY: `iter` is valid (the caller promises); the action and
        // child iterator Poppler returns are ours and freed here.
        unsafe {
            let action = ffi::poppler_index_iter_get_action(iter);
            if !action.is_null() {
                *budget -= 1;
                let title = text((*action).any.title).unwrap_or_default();
                let target = action_target(document, action);
                ffi::poppler_action_free(action);
                let mut children = Vec::new();
                if depth + 1 < MAX_DEPTH {
                    let child = ffi::poppler_index_iter_get_child(iter);
                    if !child.is_null() {
                        children = entries(document, child, depth + 1, budget);
                        ffi::poppler_index_iter_free(child);
                    }
                }
                read.push(Entry {
                    // Titles may hold line breaks; one line reads better.
                    title: title.split_whitespace().collect::<Vec<_>>().join(" "),
                    target,
                    open: ffi::poppler_index_iter_is_open(iter) != 0,
                    children,
                });
            }
            if ffi::poppler_index_iter_next(iter) == 0 {
                break;
            }
        }
    }
    read
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lopdf::{Dictionary, Object, ObjectId, Stream, dictionary};

    /// Three pages, and an outline: "One" (page 1), "Two" (page 2, open,
    /// with "Two A" at 50 points below its top and "Two B", named), and
    /// "Web" (a URI).
    pub(crate) fn document() -> poppler::Document {
        let mut doc = lopdf::Document::with_version("1.7");
        let pages = doc.new_object_id();
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let page_ids: Vec<ObjectId> = (0..3)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages, "Contents" => content,
                    "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
                })
            })
            .collect();
        doc.objects.insert(
            pages,
            dictionary! {
                "Type" => "Pages", "Count" => 3,
                "Kids" => page_ids.iter().map(|&id| id.into()).collect::<Vec<Object>>(),
            }
            .into(),
        );
        let fit = |page: ObjectId| Object::Array(vec![page.into(), "Fit".into()]);
        let outlines = doc.new_object_id();
        let [one, two, web, two_a, two_b] = [(); 5].map(|_| doc.new_object_id());
        let item = |title: &str, parent: ObjectId, extra: Dictionary| {
            let mut item =
                dictionary! { "Title" => Object::string_literal(title), "Parent" => parent };
            item.extend(&extra);
            Object::Dictionary(item)
        };
        let xyz = vec![
            page_ids[1].into(),
            "XYZ".into(),
            0.into(),
            250.into(),
            Object::Null,
        ];
        doc.objects.insert(
            one,
            item(
                "One",
                outlines,
                dictionary! { "Dest" => fit(page_ids[0]), "Next" => two },
            ),
        );
        doc.objects.insert(
            two,
            item(
                "Two\n(second)",
                outlines,
                dictionary! {
                    "Dest" => fit(page_ids[1]), "Prev" => one, "Next" => web,
                    "First" => two_a, "Last" => two_b, "Count" => 2,
                },
            ),
        );
        doc.objects.insert(
            two_a,
            item("Two A", two, dictionary! { "Dest" => xyz, "Next" => two_b }),
        );
        doc.objects.insert(
            two_b,
            item(
                "Two B",
                two,
                dictionary! {
                    "Dest" => Object::string_literal("third"), "Prev" => two_a,
                },
            ),
        );
        doc.objects.insert(web, item("Web", outlines, dictionary! {
            "A" => dictionary! { "S" => "URI", "URI" => Object::string_literal("https://example.org/") },
            "Prev" => two,
        }));
        doc.objects.insert(
            outlines,
            dictionary! { "Type" => "Outlines", "First" => one, "Last" => web, "Count" => 5 }
                .into(),
        );
        let names =
            dictionary! { "Names" => vec![Object::string_literal("third"), fit(page_ids[2])] };
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages, "Outlines" => outlines,
            "Names" => dictionary! { "Dests" => names },
        });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn reads_the_table_of_contents() {
        let doc = document();
        assert!(has_outline(&doc));
        let outline = outline(&doc);
        let titles: Vec<&str> = outline.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["One", "Two (second)", "Web"]);
        assert_eq!(
            outline[0].target,
            Target::Page {
                index: 0,
                top: None
            }
        );
        assert!(outline[0].children.is_empty());
        let two = &outline[1];
        assert!(two.open);
        assert_eq!(
            two.target,
            Target::Page {
                index: 1,
                top: None
            }
        );
        assert_eq!(two.children[0].title, "Two A");
        assert_eq!(
            two.children[0].target,
            Target::Page {
                index: 1,
                top: Some(50.0)
            }
        );
        assert_eq!(
            two.children[1].target,
            Target::Page {
                index: 2,
                top: None
            }
        );
        assert_eq!(
            outline[2].target,
            Target::Uri("https://example.org/".into())
        );
    }

    #[test]
    fn a_document_without_one_has_none() {
        let doc = crate::links::tests::document();
        assert!(!has_outline(&doc));
        assert!(outline(&doc).is_empty());
    }
}
