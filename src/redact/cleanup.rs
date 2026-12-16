//! Removing what else of a page could hold what was redacted: annotations
//! over the redactions, the form fields they belong to, and the text the
//! page's tags keep for it.

use std::collections::BTreeSet;

use lopdf::{Dictionary, Document, Object, ObjectId};

use super::overlap;

/// Which of a page's content was redacted.
pub enum Scope<'a> {
    /// All of it: the page's content was replaced.
    Page,
    /// The marked content with these identifiers (`MCID`s).
    Marked(&'a BTreeSet<i64>),
}

/// Remove the annotations of page `id` over `areas` (user space), the
/// form fields left without widgets, and the text of the tags of the
/// content in `scope`. The page's thumbnail and private application data
/// go too: they can show or hold all of the page.
pub fn clean_up(
    doc: &mut Document,
    id: ObjectId,
    areas: &[[f64; 4]],
    scope: Scope,
) -> Result<(), String> {
    let removed = remove_annotations(doc, id, areas)?;
    remove_fields(doc, &removed);
    strip_structure(doc, id, &removed, &scope);
    let page = doc.get_dictionary_mut(id).map_err(|e| e.to_string())?;
    for key in ["Thumb", "PieceInfo"] {
        page.remove(key.as_bytes());
    }
    Ok(())
}

/// Remove the annotations of page `id` over `areas` (user space), and the
/// pop-ups that belong to them. Returns what was removed.
fn remove_annotations(
    doc: &mut Document,
    id: ObjectId,
    areas: &[[f64; 4]],
) -> Result<BTreeSet<ObjectId>, String> {
    let annotations: Vec<Object> = {
        let page = doc.get_dictionary(id).map_err(|e| e.to_string())?;
        match page.get(b"Annots").ok().map(|a| doc.dereference(a)) {
            Some(Ok((_, Object::Array(annotations)))) => annotations.clone(),
            _ => return Ok(BTreeSet::new()),
        }
    };
    let over = |a: &Dictionary| {
        let rect = a.get(b"Rect").ok().and_then(|r| doc.dereference(r).ok());
        let Some((_, Object::Array(rect))) = rect else {
            return false;
        };
        let n: Vec<f64> = rect
            .iter()
            .filter_map(|n| match n {
                Object::Integer(i) => Some(*i as f64),
                Object::Real(r) => Some(*r),
                _ => None,
            })
            .collect();
        let [a, b, c, d] = n[..] else { return false };
        let rect = [a.min(c), b.min(d), a.max(c), b.max(d)];
        areas.iter().any(|&area| overlap(area, rect))
    };

    let mut removed = BTreeSet::new();
    let mut gone = vec![false; annotations.len()];
    for (i, annotation) in annotations.iter().enumerate() {
        if dict_of(doc, annotation).is_some_and(over) {
            gone[i] = true;
            if let Ok(id) = annotation.as_reference() {
                removed.insert(id);
            }
        }
    }
    // Their pop-ups, which show their text.
    for (i, annotation) in annotations.iter().enumerate() {
        let Some(a) = dict_of(doc, annotation) else {
            continue;
        };
        let parent = a.get(b"Parent").and_then(Object::as_reference).ok();
        if a.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Popup")
            && parent.is_some_and(|p| removed.contains(&p))
        {
            gone[i] = true;
            if let Ok(id) = annotation.as_reference() {
                removed.insert(id);
            }
        }
    }
    let kept: Vec<Object> = annotations
        .into_iter()
        .zip(gone)
        .filter(|(_, gone)| !gone)
        .map(|(a, _)| a)
        .collect();
    // Replies must not keep a removed annotation alive.
    for annotation in kept.iter().filter_map(|a| a.as_reference().ok()) {
        if let Ok(a) = doc.get_dictionary_mut(annotation) {
            let reply_to = a.get(b"IRT").and_then(Object::as_reference).ok();
            if reply_to.is_some_and(|r| removed.contains(&r)) {
                a.remove(b"IRT");
            }
        }
    }
    doc.get_dictionary_mut(id)
        .map_err(|e| e.to_string())?
        .set("Annots", kept);
    Ok(removed)
}

/// `object` as a dictionary, following a reference.
fn dict_of<'a>(doc: &'a Document, object: &'a Object) -> Option<&'a Dictionary> {
    doc.dereference(object).ok()?.1.as_dict().ok()
}

/// Take the `removed` widgets out of the form, and the fields left without
/// any: their values could hold what was redacted.
fn remove_fields(doc: &mut Document, removed: &BTreeSet<ObjectId>) {
    if removed.is_empty() {
        return;
    }
    let Some(form) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .and_then(|f| f.as_reference().ok())
    else {
        // A form inline in the catalog.
        if let Ok(catalog) = doc.catalog().cloned()
            && let Ok(Object::Dictionary(mut form)) = catalog.get(b"AcroForm").cloned()
        {
            if let Ok(Object::Array(fields)) = form.get(b"Fields").cloned() {
                form.set("Fields", prune_fields(doc, fields, removed, 0));
            }
            if let Ok(catalog) = doc.catalog_mut() {
                catalog.set("AcroForm", form);
            }
        }
        return;
    };
    if let Ok(Object::Array(fields)) = doc
        .get_dictionary(form)
        .and_then(|f| f.get(b"Fields"))
        .cloned()
    {
        let fields = prune_fields(doc, fields, removed, 0);
        if let Ok(form) = doc.get_dictionary_mut(form) {
            form.set("Fields", fields);
        }
    }
}

/// `fields` without the `removed` widgets and the fields left empty.
fn prune_fields(
    doc: &mut Document,
    fields: Vec<Object>,
    removed: &BTreeSet<ObjectId>,
    depth: usize,
) -> Vec<Object> {
    let mut kept = Vec::new();
    for field in fields {
        let Ok(id) = field.as_reference() else {
            kept.push(field);
            continue;
        };
        if removed.contains(&id) {
            continue;
        }
        let kids = doc.get_dictionary(id).and_then(|f| f.get(b"Kids")).cloned();
        // The field tree is shallow; the limit only guards against broken files.
        if let (Ok(Object::Array(kids)), true) = (kids, depth < 32) {
            let had = !kids.is_empty();
            let kids = prune_fields(doc, kids, removed, depth + 1);
            if had && kids.is_empty() {
                continue;
            }
            if let Ok(f) = doc.get_dictionary_mut(id) {
                f.set("Kids", kids);
            }
        }
        kept.push(field);
    }
    kept
}

/// In the structure tree, drop what points at the `removed` annotations,
/// and the alternative, actual and expanded text of the elements with
/// content of page `id` in `scope` (and of the elements around them, whose
/// text includes theirs). With `Scope::Page`, what points at the page's
/// content goes too: it was replaced.
fn strip_structure(doc: &mut Document, id: ObjectId, removed: &BTreeSet<ObjectId>, scope: &Scope) {
    let Some(root) = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"StructTreeRoot").ok())
        .and_then(|r| r.as_reference().ok())
    else {
        return;
    };
    // Elements with redacted content, and the ones above them.
    let content = Content {
        page: id,
        removed,
        scope,
    };
    let mut touched: BTreeSet<ObjectId> = BTreeSet::new();
    let mut stack: Vec<(ObjectId, Option<ObjectId>, Vec<ObjectId>)> =
        vec![(root, None, Vec::new())];
    let mut seen = BTreeSet::new();
    while let Some((element, page, ancestors)) = stack.pop() {
        if !seen.insert(element) {
            continue; // a broken, cyclic tree
        }
        let Ok(dict) = doc.get_dictionary(element) else {
            continue;
        };
        let page = dict.get(b"Pg").and_then(Object::as_reference).ok().or(page);
        let kids: Vec<Object> = match dict.get(b"K") {
            Ok(Object::Array(kids)) => kids.clone(),
            Ok(kid) => vec![kid.clone()],
            Err(_) => Vec::new(),
        };
        let mut here = false;
        for kid in &kids {
            match content.kid(doc, kid, page) {
                Some(Kid::Element(kid)) => {
                    let mut path = ancestors.clone();
                    path.push(element);
                    stack.push((kid, page, path));
                }
                Some(Kid::Redacted { .. }) => here = true,
                None => {}
            }
        }
        if here {
            touched.insert(element);
            touched.extend(&ancestors);
        }
    }
    touched.remove(&root);

    for element in touched {
        let Ok(dict) = doc.get_dictionary(element) else {
            continue;
        };
        let page = dict.get(b"Pg").and_then(Object::as_reference).ok();
        let kept = dict.get(b"K").ok().cloned().map(|kids| {
            let kids = match kids {
                Object::Array(kids) => kids,
                kid => vec![kid],
            };
            kids.into_iter()
                .filter(|kid| {
                    !matches!(
                        content.kid(doc, kid, page),
                        Some(Kid::Redacted { gone: true })
                    )
                })
                .collect::<Vec<_>>()
        });
        if let Ok(dict) = doc.get_dictionary_mut(element) {
            for key in ["Alt", "ActualText", "E"] {
                dict.remove(key.as_bytes());
            }
            if let Some(kept) = kept {
                dict.set("K", kept);
            }
        }
    }
}

/// What redaction did to one page's content, as the structure tree sees it.
struct Content<'a> {
    /// The page the content belongs to; tags for other pages are left alone.
    page: ObjectId,
    /// Annotations removed.
    removed: &'a BTreeSet<ObjectId>,
    /// What of the page's content was redacted.
    scope: &'a Scope<'a>,
}

/// A kid of a structure element.
enum Kid {
    /// Another element.
    Element(ObjectId),
    /// Content (or an annotation) redaction touched; `gone` if it is no
    /// longer there to point at.
    Redacted { gone: bool },
}

impl Content<'_> {
    /// What `kid` of an element on `page` is; `None` for content left alone.
    fn kid(&self, doc: &Document, kid: &Object, page: Option<ObjectId>) -> Option<Kid> {
        let dict = match kid {
            Object::Integer(mcid) => return self.marked(page, *mcid, false),
            Object::Reference(id) => match doc.get_dictionary(*id) {
                Ok(dict) if dict.has_type(b"MCR") || dict.has_type(b"OBJR") => dict,
                Ok(_) => return Some(Kid::Element(*id)),
                Err(_) => return None,
            },
            Object::Dictionary(dict) => dict,
            _ => return None,
        };
        if dict.has_type(b"OBJR") {
            let object = dict.get(b"Obj").and_then(Object::as_reference).ok()?;
            return self
                .removed
                .contains(&object)
                .then_some(Kid::Redacted { gone: true });
        }
        let page = dict.get(b"Pg").and_then(Object::as_reference).ok().or(page);
        let mcid = dict.get(b"MCID").and_then(Object::as_i64).ok()?;
        self.marked(page, mcid, dict.has(b"Stm"))
    }

    /// Marked content `mcid` on `page`, in a form XObject if `in_form`.
    fn marked(&self, page: Option<ObjectId>, mcid: i64, in_form: bool) -> Option<Kid> {
        if page != Some(self.page) {
            return None;
        }
        match self.scope {
            Scope::Page => Some(Kid::Redacted { gone: true }),
            // Text is removed from the page's own content only.
            Scope::Marked(marked) => {
                (!in_form && marked.contains(&mcid)).then_some(Kid::Redacted { gone: false })
            }
        }
    }
}
