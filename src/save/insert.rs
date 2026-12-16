//! Copying the pages of other PDFs into a document, with what belongs to
//! them elsewhere in their file: their form fields, their optional content
//! (layers) and, in tagged PDFs, their part of the structure tree.
//!
//! Everything else of the other file stays behind. References from a copied
//! page to what stays behind (a link to a page that was not inserted, say)
//! become null rather than copying that in as well.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream, StringFormat};

use super::{Edits, INHERITABLE, inherited, is_signature, load, page_ids};
use crate::page::PageRef;

/// Copy the pages of other files that `edits` inserts into `doc`.
pub(super) fn copy_inserted_pages(
    doc: &mut Document,
    edits: &Edits,
) -> Result<HashMap<PageRef, ObjectId>, String> {
    let mut by_file: BTreeMap<usize, Vec<PageRef>> = BTreeMap::new();
    for &page in edits.order.iter().flatten().filter(|p| p.file != 0) {
        by_file.entry(page.file).or_default().push(page);
    }
    let mut copied = HashMap::new();
    for (file, pages) in by_file {
        let import = edits
            .imports
            .get(file - 1)
            .ok_or("An inserted file is missing")?;
        let name = &import.name;
        let source = load(&import.bytes, import.password.as_deref())
            .map_err(|e| format!("Could not read “{name}”: {e}"))?;
        let indices: Vec<usize> = pages.iter().map(|p| p.index.max(0) as usize).collect();
        let ids = copy_pages(doc, &source, &indices).map_err(|e| format!("“{name}”: {e}"))?;
        copied.extend(pages.into_iter().zip(ids));
    }
    Ok(copied)
}

/// Copy the pages `indices` of `source` into `doc`, with everything they
/// use. Returns their new page objects, in order. The pages lose their
/// place in the page tree of `source`: they get what they inherited from it
/// themselves.
pub(super) fn copy_pages(
    doc: &mut Document,
    source: &Document,
    indices: &[usize],
) -> Result<Vec<ObjectId>, String> {
    let pages = page_ids(source);
    let wanted: Vec<ObjectId> = indices
        .iter()
        .map(|&i| {
            pages
                .get(i)
                .copied()
                .ok_or_else(|| format!("Page {} not found", i + 1))
        })
        .collect::<Result<_, _>>()?;

    // A signature signs the bytes of its own file and would not verify in
    // `doc`: only its look comes along, drawn into the page.
    let signatures: Vec<(usize, ObjectId)> = wanted
        .iter()
        .enumerate()
        .flat_map(|(i, &page)| annotations(source, page).into_iter().map(move |a| (i, a)))
        .filter(|&(_, annotation)| is_signature(source, annotation))
        .collect();

    let fields = Fields::of(source, &wanted);
    let mut copier = Copier::new(source);
    copier
        .excluded
        .extend(signatures.iter().map(|&(_, widget)| widget));
    // The page tree, the form fields of other pages and the structure tree
    // stay behind.
    copier
        .excluded
        .extend(source.objects.iter().filter_map(|(&id, object)| {
            let dict = object.as_dict().ok()?;
            (dict.has_type(b"Page") || dict.has_type(b"Pages")).then_some(id)
        }));
    copier.excluded.extend(&fields.unused);
    if let Some(Object::Reference(root)) =
        source_catalog(source).and_then(|c| c.get(b"StructTreeRoot").ok())
    {
        copier.excluded.insert(*root);
    }

    let copies: Vec<ObjectId> = wanted
        .iter()
        .map(|&id| {
            let copy = doc.new_object_id();
            copier.copies.insert(id, copy);
            copy
        })
        .collect();
    for (&id, &copy) in wanted.iter().zip(&copies) {
        let mut page = source
            .get_dictionary(id)
            .map_err(|e| e.to_string())?
            .clone();
        for key in INHERITABLE {
            if !page.has(key.as_bytes())
                && let Some(value) = inherited(source, id, key)
            {
                page.set(key, value.clone());
            }
        }
        // Article beads stay behind; the structure tree gets new keys.
        for key in ["Parent", "B", "StructParents"] {
            page.remove(key.as_bytes());
        }
        let mut page = Object::Dictionary(page);
        copier.relink(doc, &mut page);
        doc.objects.insert(copy, page);
    }
    copier.finish(doc)?;
    for &page in &copies {
        // Annotations left behind (signatures) became null.
        if doc.get_dictionary(page).is_ok_and(|p| p.has(b"Annots")) {
            array_mut(doc, page, "Annots")?.retain(|a| !matches!(a, Object::Null));
        }
        for annotation in annotations(doc, page) {
            if let Ok(dict) = doc.get_dictionary_mut(annotation) {
                dict.remove(b"StructParent");
            }
        }
    }

    let mut drawings: BTreeMap<ObjectId, String> = BTreeMap::new();
    let mut appearances = Vec::new();
    for &(index, widget) in &signatures {
        let page = copies[index];
        if let Some((appearance, content)) = draw_appearance(doc, &mut copier, page, widget)? {
            appearances.push(appearance);
            drawings.entry(page).or_default().push_str(&content);
        }
    }
    copier.finish(doc)?;
    for appearance in appearances {
        // Appearance streams are form XObjects, whether they say so or not.
        if let Ok(Object::Stream(stream)) = doc.get_object_mut(appearance) {
            stream.dict.set("Type", Object::Name(b"XObject".to_vec()));
            stream.dict.set("Subtype", Object::Name(b"Form".to_vec()));
        }
    }
    for (page, content) in drawings {
        append_content(doc, page, content)?;
    }

    merge_fields(doc, &mut copier, &fields)?;
    merge_optional_content(doc, &mut copier)?;
    let pages: BTreeMap<ObjectId, ObjectId> =
        wanted.iter().copied().zip(copies.iter().copied()).collect();
    merge_structure(doc, &mut copier, &pages)?;
    copier.finish(doc)?;
    Ok(copies)
}

/// Copies objects of `source` into a document, each once.
struct Copier<'a> {
    /// The document being copied from.
    source: &'a Document,
    /// Objects of `source` → their copies.
    copies: BTreeMap<ObjectId, ObjectId>,
    /// Copies yet to be filled in.
    queue: Vec<(ObjectId, ObjectId)>,
    /// Objects of `source` that stay behind: references to them become null.
    excluded: BTreeSet<ObjectId>,
}

impl<'a> Copier<'a> {
    fn new(source: &'a Document) -> Self {
        Self {
            source,
            copies: BTreeMap::new(),
            queue: Vec::new(),
            excluded: BTreeSet::new(),
        }
    }

    /// Point the references in `object` at copies, made as needed.
    fn relink(&mut self, doc: &mut Document, object: &mut Object) {
        match object {
            Object::Reference(id) => *object = self.copy_of(doc, *id),
            Object::Array(items) => {
                for item in items {
                    self.relink(doc, item);
                }
            }
            Object::Dictionary(dict) => {
                for (_, value) in dict.iter_mut() {
                    self.relink(doc, value);
                }
            }
            Object::Stream(stream) => {
                for (_, value) in stream.dict.iter_mut() {
                    self.relink(doc, value);
                }
            }
            _ => {}
        }
    }

    /// A reference to the copy of `id`, or null if it stays behind.
    fn copy_of(&mut self, doc: &mut Document, id: ObjectId) -> Object {
        if let Some(&copy) = self.copies.get(&id) {
            return Object::Reference(copy);
        }
        if self.excluded.contains(&id) || !self.source.objects.contains_key(&id) {
            return Object::Null;
        }
        let copy = doc.new_object_id();
        self.copies.insert(id, copy);
        self.queue.push((id, copy));
        Object::Reference(copy)
    }

    /// Fill in the copies made so far.
    fn finish(&mut self, doc: &mut Document) -> Result<(), String> {
        while let Some((id, copy)) = self.queue.pop() {
            let mut object = self
                .source
                .get_object(id)
                .map_err(|e| e.to_string())?
                .clone();
            self.relink(doc, &mut object);
            doc.objects.insert(copy, object);
        }
        Ok(())
    }
}

// ---- form fields ----

/// The form fields of a file, as far as they concern some of its pages.
#[derive(Default)]
struct Fields {
    /// Fields at the top of the field tree with widgets on the pages, in
    /// order.
    top: Vec<ObjectId>,
    /// Fields and widgets on the pages, and the fields above them.
    used: BTreeSet<ObjectId>,
    /// The other fields and widgets.
    unused: BTreeSet<ObjectId>,
}

impl Fields {
    /// The form fields of `source` with widgets on `pages`.
    fn of(source: &Document, pages: &[ObjectId]) -> Self {
        let Some(form) = source_catalog(source).and_then(|c| get_dict(source, c, b"AcroForm"))
        else {
            return Self::default();
        };
        let top: Vec<ObjectId> = get_array(source, form, b"Fields")
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_reference().ok())
            .collect();
        // Every node of the field tree, with the one above it.
        let mut parents: BTreeMap<ObjectId, Option<ObjectId>> = BTreeMap::new();
        let mut stack: Vec<(ObjectId, Option<ObjectId>)> = top.iter().map(|&f| (f, None)).collect();
        while let Some((node, parent)) = stack.pop() {
            if parents.contains_key(&node) {
                continue; // a broken, cyclic tree
            }
            parents.insert(node, parent);
            if let Ok(dict) = source.get_dictionary(node) {
                for kid in get_array(source, dict, b"Kids").into_iter().flatten() {
                    if let Ok(kid) = kid.as_reference() {
                        stack.push((kid, Some(node)));
                    }
                }
            }
        }
        // Signatures stay behind (see `copy_pages`).
        let on_pages: BTreeSet<ObjectId> = pages
            .iter()
            .flat_map(|&page| annotations(source, page))
            .filter(|&annotation| !is_signature(source, annotation))
            .collect();
        let mut used = BTreeSet::new();
        for &widget in on_pages.iter().filter(|w| parents.contains_key(w)) {
            let mut node = Some(widget);
            while let Some(id) = node {
                if !used.insert(id) {
                    break;
                }
                node = parents[&id];
            }
        }
        Self {
            top: top.into_iter().filter(|f| used.contains(f)).collect(),
            unused: parents
                .keys()
                .filter(|n| !used.contains(n))
                .copied()
                .collect(),
            used,
        }
    }
}

/// Add the copied form fields to the form of `doc`, so they can be filled
/// in there. A field named like one of the document's own is renamed:
/// fields of the same name share their value.
fn merge_fields(doc: &mut Document, copier: &mut Copier, fields: &Fields) -> Result<(), String> {
    if fields.top.is_empty() {
        return Ok(());
    }
    let source = copier.source;
    let source_form = source_catalog(source)
        .and_then(|c| get_dict(source, c, b"AcroForm"))
        .cloned()
        .unwrap_or_default();

    // Fields of other pages became null: leave them out.
    for copy in fields.used.iter().filter_map(|f| copier.copies.get(f)) {
        if let Ok(dict) = doc.get_dictionary_mut(*copy)
            && let Ok(Object::Array(kids)) = dict.get_mut(b"Kids")
        {
            kids.retain(|kid| !matches!(kid, Object::Null));
        }
    }

    let form = dict_object(doc, catalog_id(doc)?, "AcroForm")?;
    let mut names: BTreeSet<Vec<u8>> = {
        let form = doc.get_dictionary(form).map_err(|e| e.to_string())?;
        get_array(doc, form, b"Fields")
            .into_iter()
            .flatten()
            .filter_map(|f| doc.dereference(f).ok()?.1.as_dict().ok())
            .filter_map(|f| Some(f.get(b"T").ok()?.as_str().ok()?.to_vec()))
            .collect()
    };
    let mut added = Vec::new();
    for field in &fields.top {
        let copy = *copier
            .copies
            .get(field)
            .ok_or("A form field was not copied")?;
        let dict = doc.get_dictionary_mut(copy).map_err(|e| e.to_string())?;
        // What the field inherited from its form, it keeps.
        for key in ["DA", "Q"] {
            if !dict.has(key.as_bytes())
                && let Ok(value) = source_form.get(key.as_bytes())
            {
                dict.set(key, value.clone());
            }
        }
        if let Ok(name) = dict.get(b"T").and_then(Object::as_str) {
            let name = unique_name(name, &names);
            names.insert(name.clone());
            dict.set("T", Object::String(name, StringFormat::Literal));
        }
        added.push(Object::Reference(copy));
    }
    array_mut(doc, form, "Fields")?.extend(added);

    // Fonts and other resources the fields' appearances are made with.
    if let Some(resources) = get_dict(source, &source_form, b"DR").cloned() {
        let target = dict_object(doc, form, "DR")?;
        for (category, entries) in resources.iter() {
            let Some(entries) = source
                .dereference(entries)
                .ok()
                .and_then(|(_, o)| o.as_dict().ok())
            else {
                continue;
            };
            let category = String::from_utf8_lossy(category).into_owned();
            let target = dict_object(doc, target, &category)?;
            for (name, value) in entries.iter() {
                if doc.get_dictionary(target).is_ok_and(|d| d.has(name)) {
                    continue;
                }
                let mut value = value.clone();
                copier.relink(doc, &mut value);
                doc.get_dictionary_mut(target)
                    .map_err(|e| e.to_string())?
                    .set(name.clone(), value);
            }
        }
    }
    if source_form
        .get(b"NeedAppearances")
        .and_then(Object::as_bool)
        .unwrap_or(false)
    {
        doc.get_dictionary_mut(form)
            .map_err(|e| e.to_string())?
            .set("NeedAppearances", true);
    }
    Ok(())
}

/// `name`, or with `_2`, `_3`, … appended if it is one of `taken`.
fn unique_name(name: &[u8], taken: &BTreeSet<Vec<u8>>) -> Vec<u8> {
    if !taken.contains(name) {
        return name.to_vec();
    }
    // A text string is UTF-16BE with a byte order mark, or PDFDocEncoding.
    let utf16 = name.starts_with(&[0xFE, 0xFF]);
    (2..)
        .map(|n| {
            let suffix = format!("_{n}");
            let mut candidate = name.to_vec();
            if utf16 {
                candidate.extend(suffix.encode_utf16().flat_map(u16::to_be_bytes));
            } else {
                candidate.extend(suffix.bytes());
            }
            candidate
        })
        .find(|candidate| !taken.contains(candidate))
        .expect("some suffix is free")
}

// ---- signatures ----

/// Copy the normal appearance of the annotation `widget` of
/// `copier.source` and add it to the resources of the copied `page`.
/// Returns the copy and the content that draws it where the annotation
/// was; `None` if it is hidden or has no appearance.
fn draw_appearance(
    doc: &mut Document,
    copier: &mut Copier,
    page: ObjectId,
    widget: ObjectId,
) -> Result<Option<(ObjectId, String)>, String> {
    let source = copier.source;
    let Ok(annotation) = source.get_dictionary(widget) else {
        return Ok(None);
    };
    // Hidden (2) or NoView (32).
    let flags = annotation.get(b"F").and_then(Object::as_i64).unwrap_or(0);
    if flags & (2 | 32) != 0 {
        return Ok(None);
    }
    let Some([x0, y0, x1, y1]) = numbers(source, annotation.get(b"Rect").ok()) else {
        return Ok(None);
    };
    let (rx0, ry0, rw, rh) = (x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs());
    // The normal appearance: a stream, or one per state, chosen by `AS`.
    let Some(normal) = get_dict(source, annotation, b"AP").and_then(|ap| ap.get(b"N").ok()) else {
        return Ok(None);
    };
    let appearance = match source.dereference(normal) {
        Ok((_, Object::Stream(_))) => normal,
        Ok((_, Object::Dictionary(states))) => {
            let state = annotation.get(b"AS").and_then(Object::as_name);
            match state.and_then(|s| states.get(s)) {
                Ok(appearance) => appearance,
                Err(_) => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let Ok(stream) = source
        .dereference(appearance)
        .and_then(|(_, o)| o.as_stream())
    else {
        return Ok(None);
    };
    let Some([bx0, by0, bx1, by1]) = numbers(source, stream.dict.get(b"BBox").ok()) else {
        return Ok(None);
    };
    let [a, b, c, d, e, f] =
        numbers(source, stream.dict.get(b"Matrix").ok()).unwrap_or([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
    // The box the appearance covers, transformed by its matrix, is fitted
    // into the annotation's rectangle (PDF 32000, 12.5.5).
    let corners = [(bx0, by0), (bx0, by1), (bx1, by0), (bx1, by1)]
        .map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
    let left = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let right = corners
        .iter()
        .map(|p| p.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let bottom = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let top = corners
        .iter()
        .map(|p| p.1)
        .fold(f64::NEG_INFINITY, f64::max);
    let (width, height) = (right - left, top - bottom);
    // Invisible signatures have an empty rectangle.
    if rw < 0.01 || rh < 0.01 || width < 1e-6 || height < 1e-6 {
        return Ok(None);
    }
    let (sx, sy) = (rw / width, rh / height);
    let (tx, ty) = (rx0 - left * sx, ry0 - bottom * sy);

    let mut copy = appearance.clone();
    copier.relink(doc, &mut copy);
    let copy = match copy {
        Object::Reference(id) => id,
        Object::Stream(stream) => doc.add_object(stream),
        _ => return Ok(None),
    };
    let resources = dict_object(doc, page, "Resources")?;
    let xobjects = dict_object(doc, resources, "XObject")?;
    let xobjects_dict = doc.get_dictionary(xobjects).map_err(|e| e.to_string())?;
    let name = (1..)
        .map(|n| format!("MakulaSignature{n}"))
        .find(|name| !xobjects_dict.has(name.as_bytes()))
        .expect("some name is free");
    set(doc, xobjects, &name, Object::Reference(copy))?;
    let content = format!("q {sx:.6} 0 0 {sy:.6} {tx:.6} {ty:.6} cm /{name} Do Q\n");
    Ok(Some((copy, content)))
}

/// Draw `content` on `page`, after what is there, which keeps its graphics
/// state to itself.
fn append_content(doc: &mut Document, page: ObjectId, content: String) -> Result<(), String> {
    let existing = doc
        .get_dictionary(page)
        .map_err(|e| e.to_string())?
        .get(b"Contents")
        .ok()
        .cloned();
    let mut streams = match existing {
        Some(Object::Array(streams)) => streams,
        Some(Object::Reference(id)) => match doc.get_object(id) {
            Ok(Object::Array(streams)) => streams.clone(),
            _ => vec![Object::Reference(id)],
        },
        _ => Vec::new(),
    };
    let open = doc.add_object(Stream::new(Dictionary::new(), b"q\n".to_vec()));
    let close = doc.add_object(Stream::new(
        Dictionary::new(),
        format!("\nQ\n{content}").into_bytes(),
    ));
    streams.insert(0, Object::Reference(open));
    streams.push(Object::Reference(close));
    set(doc, page, "Contents", Object::Array(streams))
}

/// An array of `N` numbers, following references.
fn numbers<const N: usize>(doc: &Document, object: Option<&Object>) -> Option<[f64; N]> {
    let array = doc.dereference(object?).ok()?.1.as_array().ok()?;
    if array.len() != N {
        return None;
    }
    let mut numbers = [0.0; N];
    for (number, item) in numbers.iter_mut().zip(array) {
        *number = match doc.dereference(item).ok()?.1 {
            Object::Integer(i) => *i as f64,
            Object::Real(r) => *r,
            _ => return None,
        };
    }
    Some(numbers)
}

// ---- optional content ----

/// Register the copied optional content groups (layers) with `doc`, so
/// viewers list them and show or hide them as `source` does.
fn merge_optional_content(doc: &mut Document, copier: &mut Copier) -> Result<(), String> {
    let source = copier.source;
    let copied: BTreeMap<ObjectId, ObjectId> = copier
        .copies
        .iter()
        .filter(|(id, _)| {
            source
                .get_dictionary(**id)
                .is_ok_and(|d| d.has_type(b"OCG"))
        })
        .map(|(&id, &copy)| (id, copy))
        .collect();
    if copied.is_empty() {
        return Ok(());
    }
    let properties = source_catalog(source).and_then(|c| get_dict(source, c, b"OCProperties"));
    let config = properties.and_then(|p| get_dict(source, p, b"D"));
    let listed = |key: &[u8]| -> BTreeSet<ObjectId> {
        config
            .and_then(|c| get_array(source, c, key))
            .into_iter()
            .flatten()
            .filter_map(|o| o.as_reference().ok())
            .collect()
    };
    let (on, off, locked) = (listed(b"ON"), listed(b"OFF"), listed(b"Locked"));
    let base_off = config
        .and_then(|c| c.get(b"BaseState").ok())
        .and_then(|s| s.as_name().ok())
        == Some(b"OFF");
    let is_off = |id: &ObjectId| off.contains(id) || (base_off && !on.contains(id));

    let target = dict_object(doc, catalog_id(doc)?, "OCProperties")?;
    let had_groups = {
        let target = doc.get_dictionary(target).map_err(|e| e.to_string())?;
        get_array(doc, target, b"OCGs").cloned().unwrap_or_default()
    };
    let target_config = dict_object(doc, target, "D")?;
    let target_base_off = doc
        .get_dictionary(target_config)
        .ok()
        .and_then(|c| c.get(b"BaseState").ok())
        .and_then(|s| s.as_name().ok())
        == Some(b"OFF");
    let has_order = doc
        .get_dictionary(target_config)
        .is_ok_and(|c| c.has(b"Order"));

    let refs = |ids: Vec<ObjectId>| ids.into_iter().map(Object::Reference).collect::<Vec<_>>();
    array_mut(doc, target, "OCGs")?.extend(refs(copied.values().copied().collect()));
    let state: Vec<ObjectId> = copied
        .iter()
        .filter(|(id, _)| is_off(id))
        .map(|(_, &c)| c)
        .collect();
    if !state.is_empty() {
        array_mut(doc, target_config, "OFF")?.extend(refs(state));
    }
    if target_base_off {
        let state = copied
            .iter()
            .filter(|(id, _)| !is_off(id))
            .map(|(_, &c)| c)
            .collect();
        array_mut(doc, target_config, "ON")?.extend(refs(state));
    }
    let state: Vec<ObjectId> = copied
        .iter()
        .filter(|(id, _)| locked.contains(id))
        .map(|(_, &c)| c)
        .collect();
    if !state.is_empty() {
        array_mut(doc, target_config, "Locked")?.extend(refs(state));
    }

    // The layers panel lists what `Order` names: without one so far, it
    // listed nothing, so the document's own groups go first.
    let mut order = match config.and_then(|c| get_array(source, c, b"Order")) {
        Some(order) => filter_order(source, order, &copied),
        None => refs(copied.values().copied().collect()),
    };
    if !has_order && !had_groups.is_empty() {
        order.splice(0..0, had_groups);
    }
    array_mut(doc, target_config, "Order")?.extend(order);

    let groups: Vec<Object> = config
        .and_then(|c| get_array(source, c, b"RBGroups"))
        .into_iter()
        .flatten()
        .filter_map(|group| {
            let group = source.dereference(group).ok()?.1.as_array().ok()?;
            let kept = filter_order(source, group, &copied);
            (kept.len() > 1).then_some(Object::Array(kept))
        })
        .collect();
    if !groups.is_empty() {
        array_mut(doc, target_config, "RBGroups")?.extend(groups);
    }
    Ok(())
}

/// The part of an `Order` array (nested arrays of groups, each perhaps
/// headed by a label) that names `copied` groups, pointing at the copies.
fn filter_order(
    source: &Document,
    order: &[Object],
    copied: &BTreeMap<ObjectId, ObjectId>,
) -> Vec<Object> {
    let mut kept = Vec::new();
    for item in order {
        match item {
            Object::Reference(id) if copied.contains_key(id) => {
                kept.push(Object::Reference(copied[id]));
            }
            Object::Reference(id) => {
                if let Ok(Object::Array(nested)) = source.get_object(*id) {
                    kept.extend(filter_nested(source, nested, copied));
                }
            }
            Object::Array(nested) => kept.extend(filter_nested(source, nested, copied)),
            _ => {}
        }
    }
    kept
}

/// `filter_order` on a nested group array, kept (with its label, if any)
/// only if something of it survives; `None` to drop it from its parent.
fn filter_nested(
    source: &Document,
    nested: &[Object],
    copied: &BTreeMap<ObjectId, ObjectId>,
) -> Option<Object> {
    let label = nested
        .first()
        .filter(|o| matches!(o, Object::String(..)))
        .cloned();
    let groups = filter_order(source, nested, copied);
    (!groups.is_empty()).then(|| Object::Array(label.into_iter().chain(groups).collect()))
}

// ---- structure tree ----

/// What the copied part of a structure tree refers to on the pages.
#[derive(Default)]
struct Marked {
    /// Copied page → (marked content id → structure element).
    content: BTreeMap<ObjectId, BTreeMap<i64, ObjectId>>,
    /// Copied annotation → structure element.
    annotations: BTreeMap<ObjectId, ObjectId>,
}

/// In a tagged `doc`, add the part of the structure tree of `source` that
/// belongs to the copied `pages` (source page → copy), so screen readers
/// can read them. An untagged `doc` stays untagged: tags for some of its
/// pages only would hide the others from screen readers.
fn merge_structure(
    doc: &mut Document,
    copier: &mut Copier,
    pages: &BTreeMap<ObjectId, ObjectId>,
) -> Result<(), String> {
    let source = copier.source;
    let Some(source_catalog) = source_catalog(source) else {
        return Ok(());
    };
    let Some(source_root) = get_dict(source, source_catalog, b"StructTreeRoot") else {
        return Ok(());
    };
    let catalog = catalog_id(doc)?;
    if !doc
        .get_dictionary(catalog)
        .is_ok_and(|c| c.has(b"StructTreeRoot"))
    {
        return Ok(());
    }
    let root = dict_object(doc, catalog, "StructTreeRoot")?;

    let mut marked = Marked::default();
    let mut visited = BTreeSet::new();
    let mut top = Vec::new();
    for kid in kids(source, source_root) {
        if let Some(element) = copy_element(
            doc,
            copier,
            pages,
            &mut marked,
            &mut visited,
            kid,
            root,
            None,
        ) {
            top.push(element);
        }
    }
    if top.is_empty() {
        return Ok(());
    }
    // The language of `source` may not be the document's.
    if let Ok(lang) = source_catalog.get(b"Lang") {
        for &element in &top {
            let dict = doc.get_dictionary_mut(element).map_err(|e| e.to_string())?;
            if !dict.has(b"Lang") {
                dict.set("Lang", lang.clone());
            }
        }
    }
    let kids: Vec<Object> = top.into_iter().map(Object::Reference).collect();
    {
        let dict = doc.get_dictionary_mut(root).map_err(|e| e.to_string())?;
        match dict.get_mut(b"K") {
            Ok(Object::Array(existing)) => existing.extend(kids),
            Ok(existing) => {
                let first = std::mem::replace(existing, Object::Null);
                *existing = Object::Array(std::iter::once(first).chain(kids).collect());
            }
            Err(_) => dict.set("K", Object::Array(kids)),
        }
    }

    // Structure types and attribute classes of `source`, unless the
    // document defines them itself.
    for key in ["RoleMap", "ClassMap"] {
        let Some(map) = get_dict(source, source_root, key.as_bytes()).cloned() else {
            continue;
        };
        let target = dict_object(doc, root, key)?;
        for (name, value) in map.iter() {
            if doc.get_dictionary(target).is_ok_and(|d| d.has(name)) {
                continue;
            }
            let mut value = value.clone();
            copier.relink(doc, &mut value);
            doc.get_dictionary_mut(target)
                .map_err(|e| e.to_string())?
                .set(name.clone(), value);
        }
    }

    // The parent tree leads from marked content and annotations back to
    // their structure elements.
    let mut key = next_parent_key(doc, root);
    let mut entries = Vec::new();
    for (page, content) in &marked.content {
        let length = content.keys().max().map_or(0, |&m| m + 1) as usize;
        let mut elements = vec![Object::Null; length];
        for (&mcid, &element) in content {
            elements[mcid as usize] = Object::Reference(element);
        }
        set(doc, *page, "StructParents", Object::Integer(key))?;
        entries.push((key, Object::Array(elements)));
        key += 1;
    }
    for (&annotation, &element) in &marked.annotations {
        set(doc, annotation, "StructParent", Object::Integer(key))?;
        entries.push((key, Object::Reference(element)));
        key += 1;
    }
    if let (Some((first, _)), Some((last, _))) = (entries.first(), entries.last()) {
        let (first, last) = (*first, *last);
        let nums: Vec<Object> = entries
            .into_iter()
            .flat_map(|(key, value)| [Object::Integer(key), value])
            .collect();
        let tree = dict_object(doc, root, "ParentTree")?;
        let has_kids = doc.get_dictionary(tree).is_ok_and(|t| t.has(b"Kids"));
        if has_kids {
            // The new keys come after all others: a node at the end.
            let mut node = Dictionary::new();
            node.set(
                "Limits",
                vec![Object::Integer(first), Object::Integer(last)],
            );
            node.set("Nums", nums);
            let node = doc.add_object(node);
            array_mut(doc, tree, "Kids")?.push(Object::Reference(node));
        } else {
            array_mut(doc, tree, "Nums")?.extend(nums);
        }
    }
    set(doc, root, "ParentTreeNextKey", Object::Integer(key))?;
    Ok(())
}

/// Copy the structure element `element` of `copier.source` under `parent`
/// in `doc`, with only those of its kids on the copied `pages`; `page` is
/// the page it inherits. `None` if nothing of it is on those pages.
#[allow(clippy::too_many_arguments)]
fn copy_element(
    doc: &mut Document,
    copier: &mut Copier,
    pages: &BTreeMap<ObjectId, ObjectId>,
    marked: &mut Marked,
    visited: &mut BTreeSet<ObjectId>,
    element: &Object,
    parent: ObjectId,
    page: Option<ObjectId>,
) -> Option<ObjectId> {
    let source = copier.source;
    let (id, object) = source.dereference(element).ok()?;
    if let Some(id) = id
        && !visited.insert(id)
    {
        return None; // a broken, cyclic tree
    }
    let dict = object.as_dict().ok()?;
    let page = dict.get(b"Pg").and_then(Object::as_reference).ok().or(page);
    let copy = doc.new_object_id();
    let mut kept = Vec::new();
    for kid in kids(source, dict) {
        match kid {
            Object::Integer(mcid) => {
                if let Some(&on) = page.and_then(|p| pages.get(&p)) {
                    marked.content.entry(on).or_default().insert(*mcid, copy);
                    kept.push(Object::Integer(*mcid));
                }
            }
            _ => {
                let Some(kid_dict) = source
                    .dereference(kid)
                    .ok()
                    .and_then(|(_, o)| o.as_dict().ok())
                else {
                    continue;
                };
                let kid_page = kid_dict
                    .get(b"Pg")
                    .and_then(Object::as_reference)
                    .ok()
                    .or(page);
                let on = kid_page.and_then(|p| pages.get(&p)).copied();
                if kid_dict.has_type(b"MCR") {
                    // Marked content in a form XObject has parent tree keys
                    // of its own; that is left out.
                    let mcid = kid_dict.get(b"MCID").and_then(Object::as_i64);
                    if let (Some(on), Ok(mcid), false) = (on, mcid, kid_dict.has(b"Stm")) {
                        marked.content.entry(on).or_default().insert(mcid, copy);
                        let mut reference = Dictionary::new();
                        reference.set("Type", Object::Name(b"MCR".to_vec()));
                        reference.set("Pg", Object::Reference(on));
                        reference.set("MCID", Object::Integer(mcid));
                        kept.push(Object::Dictionary(reference));
                    }
                } else if kid_dict.has_type(b"OBJR") {
                    let target = kid_dict.get(b"Obj").and_then(Object::as_reference).ok();
                    let target = target.and_then(|t| copier.copies.get(&t)).copied();
                    if let (Some(on), Some(target)) = (on, target) {
                        if doc.get_dictionary(target).is_ok_and(|d| d.has(b"Subtype")) {
                            marked.annotations.insert(target, copy);
                        }
                        let mut reference = Dictionary::new();
                        reference.set("Type", Object::Name(b"OBJR".to_vec()));
                        reference.set("Pg", Object::Reference(on));
                        reference.set("Obj", Object::Reference(target));
                        kept.push(Object::Dictionary(reference));
                    }
                } else if let Some(element) =
                    copy_element(doc, copier, pages, marked, visited, kid, copy, page)
                {
                    kept.push(Object::Reference(element));
                }
            }
        }
    }
    if kept.is_empty() {
        return None;
    }
    let mut new = dict.clone();
    // Links to other elements stay behind with them.
    for key in ["K", "P", "Pg", "Ref", "ID"] {
        new.remove(key.as_bytes());
    }
    let mut object = Object::Dictionary(new);
    copier.relink(doc, &mut object);
    let Object::Dictionary(mut new) = object else {
        unreachable!("relinking keeps a dictionary a dictionary");
    };
    new.set("P", Object::Reference(parent));
    if let Some(&on) = page.and_then(|p| pages.get(&p)) {
        new.set("Pg", Object::Reference(on));
    }
    new.set(
        "K",
        if kept.len() == 1 {
            kept.pop().expect("one kid")
        } else {
            Object::Array(kept)
        },
    );
    doc.objects.insert(copy, Object::Dictionary(new));
    Some(copy)
}

/// The kids of a structure tree node: `K` as a list.
fn kids<'a>(doc: &'a Document, node: &'a Dictionary) -> Vec<&'a Object> {
    match node.get(b"K").ok().map(|k| doc.dereference(k)) {
        Some(Ok((_, Object::Array(kids)))) => kids.iter().collect(),
        Some(Ok((None, kid))) => vec![kid],
        // A single kid given by reference: the reference itself.
        Some(Ok((Some(_), _))) => node.get(b"K").into_iter().collect(),
        _ => Vec::new(),
    }
}

/// The first parent tree key not used in the structure tree `root` of `doc`.
fn next_parent_key(doc: &Document, root: ObjectId) -> i64 {
    let Ok(root) = doc.get_dictionary(root) else {
        return 0;
    };
    let mut next = root
        .get(b"ParentTreeNextKey")
        .and_then(Object::as_i64)
        .unwrap_or(0);
    let mut stack: Vec<&Dictionary> = get_dict(doc, root, b"ParentTree").into_iter().collect();
    // The tree is shallow; the limit only guards against broken files.
    let mut budget = 100_000;
    while let Some(node) = stack.pop() {
        budget -= 1;
        if budget == 0 {
            break;
        }
        for pair in get_array(doc, node, b"Nums")
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .chunks(2)
        {
            if let Ok(key) = pair[0].as_i64() {
                next = next.max(key + 1);
            }
        }
        for kid in get_array(doc, node, b"Kids").into_iter().flatten() {
            if let Some(kid) = doc
                .dereference(kid)
                .ok()
                .and_then(|(_, o)| o.as_dict().ok())
            {
                stack.push(kid);
            }
        }
    }
    next
}

// ---- helpers ----

/// The annotations of `page`.
fn annotations(doc: &Document, page: ObjectId) -> Vec<ObjectId> {
    doc.get_dictionary(page)
        .ok()
        .and_then(|page| get_array(doc, page, b"Annots"))
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_reference().ok())
        .collect()
}

/// `doc`'s catalog, or `None` for a broken file: inserting is skipped rather
/// than failing the whole save over one malformed source.
fn source_catalog(doc: &Document) -> Option<&Dictionary> {
    doc.catalog().ok()
}

/// The object id of `doc`'s catalog (the trailer's `/Root`), to attach
/// copied form fields, layers and structure to.
fn catalog_id(doc: &Document) -> Result<ObjectId, String> {
    doc.trailer
        .get(b"Root")
        .and_then(Object::as_reference)
        .map_err(|e| e.to_string())
}

/// `dict[key]` as a dictionary, following a reference.
fn get_dict<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    let value = dict.get(key).ok()?;
    doc.dereference(value).ok()?.1.as_dict().ok()
}

/// `dict[key]` as an array, following a reference.
fn get_array<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Vec<Object>> {
    let value = dict.get(key).ok()?;
    doc.dereference(value).ok()?.1.as_array().ok()
}

fn set(doc: &mut Document, id: ObjectId, key: &str, value: Object) -> Result<(), String> {
    doc.get_dictionary_mut(id)
        .map_err(|e| e.to_string())?
        .set(key, value);
    Ok(())
}

/// The dictionary `holder[key]` as an object of its own (moved out of
/// `holder` if it was in there), made if missing.
fn dict_object(doc: &mut Document, holder: ObjectId, key: &str) -> Result<ObjectId, String> {
    let entry = doc
        .get_dictionary(holder)
        .map_err(|e| e.to_string())?
        .get(key.as_bytes())
        .ok()
        .cloned();
    let id = match entry {
        Some(Object::Reference(id)) if doc.get_dictionary(id).is_ok() => return Ok(id),
        Some(Object::Dictionary(dict)) => doc.add_object(dict),
        _ => doc.add_object(Dictionary::new()),
    };
    set(doc, holder, key, Object::Reference(id))?;
    Ok(id)
}

/// The array `holder[key]`, following a reference; made if missing.
fn array_mut<'a>(
    doc: &'a mut Document,
    holder: ObjectId,
    key: &str,
) -> Result<&'a mut Vec<Object>, String> {
    let entry = doc
        .get_dictionary(holder)
        .map_err(|e| e.to_string())?
        .get(key.as_bytes())
        .ok()
        .cloned();
    let referenced = match entry {
        Some(Object::Reference(id)) if doc.get_object(id).is_ok_and(|o| o.as_array().is_ok()) => {
            Some(id)
        }
        Some(Object::Array(_)) => None,
        _ => {
            set(doc, holder, key, Object::Array(Vec::new()))?;
            None
        }
    };
    let object = match referenced {
        Some(id) => doc.get_object_mut(id),
        None => doc
            .get_dictionary_mut(holder)
            .and_then(|d| d.get_mut(key.as_bytes())),
    };
    object
        .and_then(Object::as_array_mut)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use lopdf::{Stream, dictionary};

    /// A document with one page per content stream, with `resources` (and
    /// a font F1), all under one page tree node.
    fn build(contents: &[&str], resources: Dictionary) -> (Document, Vec<ObjectId>) {
        let mut doc = Document::with_version("1.7");
        let tree = doc.new_object_id();
        let font = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let mut resources = resources;
        resources.set("Font", dictionary! { "F1" => font });
        let mut pages = Vec::new();
        for content in contents {
            let content = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
            pages.push(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => tree, "Contents" => content,
                "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
                "Resources" => resources.clone(),
            }));
        }
        let kids: Vec<Object> = pages.iter().map(|&p| Object::Reference(p)).collect();
        doc.objects.insert(
            tree,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => pages.len() as i64,
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => tree });
        doc.trailer.set("Root", catalog);
        (doc, pages)
    }

    fn text(text: &str) -> String {
        format!("BT /F1 12 Tf 10 10 Td ({text}) Tj ET")
    }

    fn catalog_mut(doc: &mut Document) -> &mut Dictionary {
        doc.catalog_mut().unwrap()
    }

    fn get<'a>(doc: &'a Document, dict: &'a Dictionary, key: &str) -> &'a Object {
        doc.dereference(dict.get(key.as_bytes()).unwrap())
            .unwrap()
            .1
    }

    fn dict<'a>(doc: &'a Document, dict: &'a Dictionary, key: &str) -> &'a Dictionary {
        get(doc, dict, key).as_dict().unwrap()
    }

    fn array<'a>(doc: &'a Document, dict: &'a Dictionary, key: &str) -> &'a Vec<Object> {
        get(doc, dict, key).as_array().unwrap()
    }

    fn deref<'a>(doc: &'a Document, object: &'a Object) -> &'a Dictionary {
        doc.dereference(object).unwrap().1.as_dict().unwrap()
    }

    fn count(doc: &Document, test: impl Fn(&Dictionary) -> bool) -> usize {
        doc.objects
            .values()
            .filter(|o| o.as_dict().is_ok_and(&test))
            .count()
    }

    fn named(dict: &Dictionary, key: &str, value: &str) -> bool {
        dict.get(key.as_bytes())
            .and_then(Object::as_name)
            .is_ok_and(|n| n == value.as_bytes())
    }

    /// Copy page `index` of `source` to the end of `doc`, and check the
    /// result with qpdf (if it is installed).
    fn insert(doc: &mut Document, source: &Document, index: usize, name: &str) -> ObjectId {
        let copy = copy_pages(doc, source, &[index]).unwrap()[0];
        let tree = doc
            .catalog()
            .unwrap()
            .get(b"Pages")
            .unwrap()
            .as_reference()
            .unwrap();
        set(doc, copy, "Parent", Object::Reference(tree)).unwrap();
        let tree = doc.get_dictionary_mut(tree).unwrap();
        tree.get_mut(b"Kids")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(Object::Reference(copy));
        let count = tree.get(b"Count").unwrap().as_i64().unwrap();
        tree.set("Count", count + 1);

        let path =
            std::env::temp_dir().join(format!("makula-insert-{}-{name}.pdf", std::process::id()));
        doc.clone().save(&path).unwrap();
        if let Ok(out) = std::process::Command::new("qpdf")
            .arg("--check")
            .arg(&path)
            .output()
        {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stdout)
            );
        }
        fs::remove_file(&path).unwrap();
        copy
    }

    #[test]
    fn form_fields_come_along_and_keep_their_own_names() {
        let (mut source, pages) = build(&[&text("form"), &text("other")], Dictionary::new());
        let helv = source.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let zadb = source.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "ZapfDingbats",
        });
        let rect = || vec![10.into(), 10.into(), 90.into(), 30.into()];
        let name = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("name"), "Rect" => rect(), "P" => pages[0],
        });
        let choice = source.new_object_id();
        let widget = |page: ObjectId| {
            dictionary! {
                "Type" => "Annot", "Subtype" => "Widget", "Parent" => choice,
                "Rect" => rect(), "P" => page,
            }
        };
        let (yes, no) = (
            source.add_object(widget(pages[0])),
            source.add_object(widget(pages[1])),
        );
        source.objects.insert(
            choice,
            Object::Dictionary(dictionary! {
                "FT" => "Btn", "Ff" => 49152, "T" => Object::string_literal("choice"),
                "Kids" => vec![yes.into(), no.into()],
            }),
        );
        let other = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("other"), "Rect" => rect(), "P" => pages[1],
        });
        set(
            &mut source,
            pages[0],
            "Annots",
            vec![name.into(), yes.into()].into(),
        )
        .unwrap();
        set(
            &mut source,
            pages[1],
            "Annots",
            vec![no.into(), other.into()].into(),
        )
        .unwrap();
        catalog_mut(&mut source).set(
            "AcroForm",
            dictionary! {
                "Fields" => vec![name.into(), choice.into(), other.into()],
                "DA" => Object::string_literal("/Helv 0 Tf 0 g"),
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv, "ZaDb" => zadb } },
                "NeedAppearances" => true,
            },
        );

        let (mut doc, own) = build(&[&text("mine")], Dictionary::new());
        let mine = doc.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx",
            "T" => Object::string_literal("name"), "Rect" => rect(), "P" => own[0],
        });
        let my_helv = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        set(&mut doc, own[0], "Annots", vec![mine.into()].into()).unwrap();
        catalog_mut(&mut doc).set(
            "AcroForm",
            dictionary! {
                "Fields" => vec![mine.into()],
                "DR" => dictionary! { "Font" => dictionary! { "Helv" => my_helv } },
            },
        );

        insert(&mut doc, &source, 0, "form");
        let form = dict(&doc, doc.catalog().unwrap(), "AcroForm");
        let fields: Vec<&Dictionary> = array(&doc, form, "Fields")
            .iter()
            .map(|f| deref(&doc, f))
            .collect();
        let names: Vec<&[u8]> = fields
            .iter()
            .map(|f| f.get(b"T").unwrap().as_str().unwrap())
            .collect();
        assert_eq!(names, [&b"name"[..], b"name_2", b"choice"]);
        // The copy keeps the appearance the source's form gave it.
        assert_eq!(
            fields[1].get(b"DA").unwrap().as_str().unwrap(),
            b"/Helv 0 Tf 0 g"
        );
        // Only the radio button on the inserted page; "other" stays behind.
        assert_eq!(array(&doc, fields[2], "Kids").len(), 1);
        assert_eq!(
            count(&doc, |d| d
                .get(b"T")
                .is_ok_and(|t| t.as_str().is_ok_and(|t| t == b"other"))),
            0
        );
        assert_eq!(count(&doc, |d| named(d, "Subtype", "Widget")), 3);
        // The document's own Helv stays; ZaDb is added.
        let fonts = dict(&doc, dict(&doc, form, "DR"), "Font");
        assert_eq!(fonts.get(b"Helv").unwrap().as_reference().unwrap(), my_helv);
        assert!(fonts.has(b"ZaDb"));
        assert!(form.get(b"NeedAppearances").unwrap().as_bool().unwrap());
    }

    #[test]
    fn unique_names_in_both_encodings() {
        let taken: BTreeSet<Vec<u8>> = [b"a".to_vec(), b"a_2".to_vec()].into();
        assert_eq!(unique_name(b"b", &taken), b"b");
        assert_eq!(unique_name(b"a", &taken), b"a_3");
        let utf16 = vec![0xFE, 0xFF, 0, b'a'];
        let taken: BTreeSet<Vec<u8>> = [utf16.clone()].into();
        assert_eq!(
            unique_name(&utf16, &taken),
            [0xFE, 0xFF, 0, b'a', 0, b'_', 0, b'2']
        );
    }

    #[test]
    fn layers_come_along_with_their_state_and_order() {
        let group =
            |name: &str| dictionary! { "Type" => "OCG", "Name" => Object::string_literal(name) };
        let (mut source, pages) = build(
            &[
                "/OC /oa BDC 0 0 10 10 re f EMC /OC /ob BDC 0 0 5 5 re f EMC",
                "/OC /oc BDC 0 0 10 10 re f EMC",
            ],
            Dictionary::new(),
        );
        let (a, b, c) = (
            source.add_object(group("A")),
            source.add_object(group("B")),
            source.add_object(group("C")),
        );
        // Only the first page uses A and B, only the second C.
        for (page, properties) in [
            (pages[0], dictionary! { "oa" => a, "ob" => b }),
            (pages[1], dictionary! { "oc" => c }),
        ] {
            let page = source.get_dictionary_mut(page).unwrap();
            let resources = page.get_mut(b"Resources").unwrap().as_dict_mut().unwrap();
            resources.set("Properties", properties);
        }
        catalog_mut(&mut source).set(
            "OCProperties",
            dictionary! {
                "OCGs" => vec![a.into(), b.into(), c.into()],
                "D" => dictionary! {
                    "OFF" => vec![b.into()],
                    "Order" => vec![a.into(), Object::Array(vec![
                        Object::string_literal("Group"), b.into(), c.into(),
                    ])],
                },
            },
        );

        // Into a document without layers.
        let (mut doc, _) = build(&[&text("mine")], Dictionary::new());
        insert(&mut doc, &source, 0, "layers");
        assert_eq!(count(&doc, |d| d.has_type(b"OCG")), 2);
        let properties = dict(&doc, doc.catalog().unwrap(), "OCProperties");
        let groups: Vec<ObjectId> = array(&doc, properties, "OCGs")
            .iter()
            .map(|g| g.as_reference().unwrap())
            .collect();
        let name = |id: ObjectId| {
            doc.get_dictionary(id)
                .unwrap()
                .get(b"Name")
                .unwrap()
                .as_str()
                .unwrap()
                .to_vec()
        };
        let (a, b) = match (name(groups[0]).as_slice(), name(groups[1]).as_slice()) {
            (b"A", b"B") => (groups[0], groups[1]),
            _ => (groups[1], groups[0]),
        };
        let config = dict(&doc, properties, "D");
        assert_eq!(array(&doc, config, "OFF"), &vec![Object::Reference(b)]);
        assert_eq!(
            array(&doc, config, "Order"),
            &vec![
                Object::Reference(a),
                Object::Array(vec![Object::string_literal("Group"), Object::Reference(b)]),
            ]
        );

        // A document with a layer but no order lists its own layer first.
        let (mut doc, _) = build(&[&text("mine")], Dictionary::new());
        let mine = doc.add_object(group("Mine"));
        catalog_mut(&mut doc).set(
            "OCProperties",
            dictionary! { "OCGs" => vec![mine.into()], "D" => dictionary! {} },
        );
        insert(&mut doc, &source, 0, "layers-order");
        let properties = dict(&doc, doc.catalog().unwrap(), "OCProperties");
        let order = array(&doc, dict(&doc, properties, "D"), "Order");
        assert_eq!(order[0], Object::Reference(mine));
        assert_eq!(order.len(), 3);
        assert_eq!(array(&doc, properties, "OCGs").len(), 3);
    }

    /// A tagged source: a paragraph on each page, and a link on the first
    /// one with its text and its annotation.
    fn tagged_source() -> Document {
        let (mut source, pages) = build(
            &[
                "/P <</MCID 0>> BDC BT /F1 12 Tf 10 10 Td (one) Tj ET EMC \
                 /Link <</MCID 1>> BDC BT /F1 12 Tf 10 50 Td (link) Tj ET EMC",
                "/P <</MCID 0>> BDC BT /F1 12 Tf 10 10 Td (two) Tj ET EMC",
            ],
            Dictionary::new(),
        );
        let link = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Link", "StructParent" => 1,
            "Rect" => vec![10.into(), 50.into(), 40.into(), 60.into()],
            "Dest" => vec![pages[1].into(), "Fit".into()],
        });
        set(&mut source, pages[0], "Annots", vec![link.into()].into()).unwrap();
        set(&mut source, pages[0], "StructParents", 0.into()).unwrap();
        set(&mut source, pages[1], "StructParents", 2.into()).unwrap();
        let root = source.new_object_id();
        let document = source.new_object_id();
        let first = source
            .add_object(dictionary! { "S" => "P", "P" => document, "Pg" => pages[0], "K" => 0 });
        let second = source
            .add_object(dictionary! { "S" => "P", "P" => document, "Pg" => pages[1], "K" => 0 });
        let link_element = source.add_object(dictionary! {
            "S" => "Link", "P" => document,
            "K" => vec![
                Object::Dictionary(dictionary! { "Type" => "MCR", "Pg" => pages[0], "MCID" => 1 }),
                Object::Dictionary(dictionary! { "Type" => "OBJR", "Pg" => pages[0], "Obj" => link }),
            ],
        });
        source.objects.insert(
            document,
            Object::Dictionary(dictionary! {
                "S" => "Document", "P" => root,
                "K" => vec![first.into(), link_element.into(), second.into()],
            }),
        );
        source.objects.insert(
            root,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => document,
                "ParentTree" => dictionary! { "Nums" => vec![
                    0.into(), vec![first.into(), link_element.into()].into(),
                    1.into(), link_element.into(),
                    2.into(), vec![second.into()].into(),
                ] },
                "ParentTreeNextKey" => 3,
                "RoleMap" => dictionary! { "Para" => "P" },
            }),
        );
        let catalog = catalog_mut(&mut source);
        catalog.set("StructTreeRoot", root);
        catalog.set("MarkInfo", dictionary! { "Marked" => true });
        catalog.set("Lang", Object::string_literal("de-DE"));
        source
    }

    #[test]
    fn tags_come_along_into_tagged_documents() {
        let source = tagged_source();
        let (mut doc, own) = build(&["/P <</MCID 0>> BDC EMC"], Dictionary::new());
        let root = doc.new_object_id();
        let mine = doc
            .add_object(dictionary! { "S" => "Document", "P" => root, "Pg" => own[0], "K" => 0 });
        doc.objects.insert(
            root,
            Object::Dictionary(dictionary! {
                "Type" => "StructTreeRoot", "K" => mine,
                "ParentTree" => dictionary! { "Nums" => vec![0.into(), vec![mine.into()].into()] },
                "ParentTreeNextKey" => 1,
            }),
        );
        set(&mut doc, own[0], "StructParents", 0.into()).unwrap();
        catalog_mut(&mut doc).set("StructTreeRoot", root);

        let page = insert(&mut doc, &source, 0, "tags");
        let root = doc.get_dictionary(root).unwrap();
        let top = array(&doc, root, "K");
        assert_eq!(top.len(), 2);
        let copied = deref(&doc, &top[1]);
        assert_eq!(copied.get(b"Lang").unwrap().as_str().unwrap(), b"de-DE");
        // The paragraph of the second page stayed behind.
        let kids = array(&doc, copied, "K");
        assert_eq!(kids.len(), 2);
        let (paragraph, link) = (
            kids[0].as_reference().unwrap(),
            kids[1].as_reference().unwrap(),
        );
        assert_eq!(count(&doc, |d| named(d, "S", "P")), 1);
        let paragraph_dict = doc.get_dictionary(paragraph).unwrap();
        assert_eq!(
            paragraph_dict.get(b"Pg").unwrap().as_reference().unwrap(),
            page
        );

        // New parent tree keys for the page's content and its link.
        let page_dict = doc.get_dictionary(page).unwrap();
        assert_eq!(
            page_dict.get(b"StructParents").unwrap().as_i64().unwrap(),
            1
        );
        let annotation = array(&doc, page_dict, "Annots")[0].as_reference().unwrap();
        let annotation_dict = doc.get_dictionary(annotation).unwrap();
        assert_eq!(
            annotation_dict
                .get(b"StructParent")
                .unwrap()
                .as_i64()
                .unwrap(),
            2
        );
        let nums = array(&doc, dict(&doc, root, "ParentTree"), "Nums");
        assert_eq!(
            nums[2..],
            [
                Object::Integer(1),
                Object::Array(vec![paragraph.into(), link.into()]),
                Object::Integer(2),
                Object::Reference(link),
            ]
        );
        assert_eq!(root.get(b"ParentTreeNextKey").unwrap().as_i64().unwrap(), 3);
        let objr = deref(
            &doc,
            &array(&doc, doc.get_dictionary(link).unwrap(), "K")[1],
        );
        assert_eq!(
            objr.get(b"Obj").unwrap().as_reference().unwrap(),
            annotation
        );
        assert!(dict(&doc, root, "RoleMap").has(b"Para"));
    }

    #[test]
    fn untagged_documents_stay_untagged() {
        let source = tagged_source();
        let (mut doc, _) = build(&[&text("mine")], Dictionary::new());
        let page = insert(&mut doc, &source, 0, "untagged");
        assert!(!doc.catalog().unwrap().has(b"StructTreeRoot"));
        assert_eq!(count(&doc, |d| d.has(b"S")), 0);
        let page = doc.get_dictionary(page).unwrap();
        assert!(!page.has(b"StructParents"));
        let annotation = deref(&doc, &array(&doc, page, "Annots")[0]);
        assert!(!annotation.has(b"StructParent"));
    }

    #[test]
    fn signatures_leave_only_their_look() {
        let (mut source, pages) = build(&[&text("signed")], Dictionary::new());
        let appearance = source.add_object(Stream::new(
            dictionary! { "BBox" => vec![0.into(), 0.into(), 50.into(), 20.into()] },
            b"0 0 50 20 re f".to_vec(),
        ));
        let value = || {
            dictionary! {
                "Type" => "Sig", "Filter" => "Adobe.PPKLite",
                "ByteRange" => vec![0.into(), 10.into(), 20.into(), 30.into()],
                "Contents" => Object::String(vec![0; 8], StringFormat::Hexadecimal),
            }
        };
        let signed = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
            "T" => Object::string_literal("signed"), "V" => value(), "P" => pages[0],
            "Rect" => vec![20.into(), 20.into(), 120.into(), 60.into()],
            "AP" => dictionary! { "N" => appearance },
        });
        // Signed without a visible signature.
        let invisible = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
            "T" => Object::string_literal("invisible"), "V" => value(), "P" => pages[0],
            "Rect" => vec![0.into(), 0.into(), 0.into(), 0.into()],
        });
        // Still to be signed: stays a field.
        let unsigned = source.add_object(dictionary! {
            "Type" => "Annot", "Subtype" => "Widget", "FT" => "Sig",
            "T" => Object::string_literal("sign here"), "P" => pages[0],
            "Rect" => vec![20.into(), 120.into(), 120.into(), 160.into()],
        });
        let widgets = vec![signed.into(), invisible.into(), unsigned.into()];
        set(
            &mut source,
            pages[0],
            "Annots",
            Object::Array(widgets.clone()),
        )
        .unwrap();
        catalog_mut(&mut source).set(
            "AcroForm",
            dictionary! { "Fields" => widgets, "SigFlags" => 3 },
        );
        assert!(super::super::is_signed(&source));

        let (mut doc, _) = build(&[&text("mine")], Dictionary::new());
        let page = insert(&mut doc, &source, 0, "signatures");
        assert!(!super::super::is_signed(&doc));
        assert_eq!(count(&doc, |d| d.has_type(b"Sig")), 0);
        let form = dict(&doc, doc.catalog().unwrap(), "AcroForm");
        let fields = array(&doc, form, "Fields");
        assert_eq!(fields.len(), 1);
        assert_eq!(
            deref(&doc, &fields[0]).get(b"T").unwrap().as_str().unwrap(),
            b"sign here"
        );
        let page_dict = doc.get_dictionary(page).unwrap();
        assert_eq!(array(&doc, page_dict, "Annots").len(), 1);

        // The look is drawn where the signature was: 50 × 20 into 100 × 40.
        let xobjects = dict(&doc, dict(&doc, page_dict, "Resources"), "XObject");
        let drawn = xobjects
            .get(b"MakulaSignature1")
            .unwrap()
            .as_reference()
            .unwrap();
        assert!(!xobjects.has(b"MakulaSignature2"));
        let form_xobject = doc.get_object(drawn).unwrap().as_stream().unwrap();
        assert!(named(&form_xobject.dict, "Subtype", "Form"));
        let contents = array(&doc, page_dict, "Contents");
        let last = doc
            .get_object(contents.last().unwrap().as_reference().unwrap())
            .unwrap()
            .as_stream()
            .unwrap();
        let last = String::from_utf8_lossy(&last.content);
        assert!(
            last.contains("q 2.000000 0 0 2.000000 20.000000 20.000000 cm /MakulaSignature1 Do Q"),
            "{last}"
        );

        // And Poppler shows it there.
        let path = std::env::temp_dir().join(format!(
            "makula-insert-{}-signature-look.pdf",
            std::process::id()
        ));
        doc.clone().save(&path).unwrap();
        let uri = gtk::glib::filename_to_uri(&path, None).unwrap();
        let rendered = poppler::Document::from_file(&uri, None)
            .unwrap()
            .page(1)
            .unwrap();
        let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, 200, 200).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().unwrap();
            rendered.render(&cr);
        }
        let stride = surface.stride() as usize;
        let data = surface.data().unwrap();
        let pixel = |x: usize, y: usize| data[y * stride + x * 4];
        // PDF y = 40 is 160 pixels from the top; y = 100 is outside.
        assert_eq!(pixel(70, 160), 0, "inside the signature");
        assert_eq!(pixel(70, 100), 255, "outside the signature");
        drop(data);
        fs::remove_file(&path).unwrap();
    }
}
