//! Files embedded in a PDF: listed in the sidebar, each to be saved to a
//! file of the reader's choosing. Makula never opens or runs them.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use gtk::prelude::*;
use poppler::prelude::*;

/// An embedded file, as listed.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// A file name safe to save under: no folders, no control characters.
    pub name: String,
    pub description: Option<String>,
    pub size: usize,
}

/// A name for the attachment called `raw` that is safe as a file name:
/// its last path part, without control characters; never empty, "." or
/// "..".
pub fn file_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = last.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        "attachment".to_owned()
    } else {
        name.to_owned()
    }
}

/// The attachments of `document`, in its order.
pub fn list(document: &poppler::Document) -> Vec<Item> {
    if !document.has_attachments() {
        return Vec::new();
    }
    document
        .attachments()
        .iter()
        .map(|a| Item {
            name: file_name(a.name().as_deref().unwrap_or_default()),
            description: a
                .description()
                .map(|d| d.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|d| !d.is_empty()),
            size: a.size(),
        })
        .collect()
}

/// Write attachment `index` of `document` to `target`, replacing it
/// whole or not at all.
pub fn save(document: &poppler::Document, index: usize, target: &Path) -> Result<(), String> {
    let attachment = document
        .attachments()
        .into_iter()
        .nth(index)
        .ok_or("The attachment is gone")?;
    let (target, permissions) = crate::save::writable_target(target)?;
    let temp = crate::save::temp_path(&target);
    let temp_name = temp.to_str().ok_or("The folder's name cannot be used")?;
    let result = attachment
        .save(temp_name)
        .map_err(|e| e.message().to_owned())
        .and_then(|()| match permissions {
            Some(p) => std::fs::set_permissions(&temp, p).map_err(|e| e.to_string()),
            None => Ok(()),
        })
        .and_then(|()| std::fs::rename(&temp, &target).map_err(|e| e.to_string()));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

type OnSave = Rc<RefCell<Option<Box<dyn Fn(usize, String)>>>>;

/// The sidebar view: a row per attachment, with a button to save it.
pub struct Attachments {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListBox,
    on_save: OnSave,
}

impl Attachments {
    pub fn new() -> Self {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["navigation-sidebar"])
            .build();
        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        Self {
            widget,
            list,
            on_save: Rc::default(),
        }
    }

    /// Call `save` with the index and name of an attachment to save.
    pub fn connect_save(&self, save: impl Fn(usize, String) + 'static) {
        *self.on_save.borrow_mut() = Some(Box::new(save));
    }

    /// List `items`.
    pub fn set_items(&self, items: &[Item]) {
        self.list.remove_all();
        for (index, item) in items.iter().enumerate() {
            let name = gtk::Label::builder()
                .label(&item.name)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes(["heading"])
                .build();
            let size = gtk::glib::format_size(item.size as u64);
            let detail = match &item.description {
                Some(description) => format!("{size} · {description}"),
                None => size.to_string(),
            };
            let detail = gtk::Label::builder()
                .label(&detail)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes(["dim-label", "caption"])
                .build();
            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.append(&name);
            text.append(&detail);

            let button = gtk::Button::builder()
                .icon_name("document-save-symbolic")
                .tooltip_text(format!("Save “{}”…", item.name))
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            let (on_save, file) = (self.on_save.clone(), item.name.clone());
            button.connect_clicked(move |_| {
                if let Some(save) = on_save.borrow().as_ref() {
                    save(index, file.clone());
                }
            });

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.set_margin_top(4);
            row.set_margin_bottom(4);
            row.append(&text);
            row.append(&button);
            self.list.append(&row);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_to_save_under() {
        assert_eq!(file_name("invoice.xml"), "invoice.xml");
        assert_eq!(file_name("../../.bashrc"), ".bashrc");
        assert_eq!(file_name("C:\\temp\\data.csv"), "data.csv");
        assert_eq!(file_name("/etc/passwd"), "passwd");
        assert_eq!(file_name("a\nb\u{1b}c.txt"), "abc.txt");
        assert_eq!(file_name(""), "attachment");
        assert_eq!(file_name(".."), "attachment");
        assert_eq!(file_name("folder/"), "attachment");
        assert_eq!(file_name("  "), "attachment");
    }

    /// A one-page PDF with `files` (name, contents) embedded.
    pub(crate) fn document(files: &[(&str, &[u8])]) -> poppler::Document {
        use lopdf::{Object, Stream, dictionary};
        let mut doc = lopdf::Document::with_version("1.7");
        let pages = doc.new_object_id();
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages,
            "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        });
        doc.objects.insert(
            pages,
            dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }.into(),
        );
        let mut names = Vec::new();
        for (name, bytes) in files {
            let file = doc.add_object(Stream::new(
                dictionary! { "Type" => "EmbeddedFile", "Params" => dictionary! { "Size" => bytes.len() as i64 } },
                bytes.to_vec(),
            ));
            let spec = doc.add_object(dictionary! {
                "Type" => "Filespec",
                "F" => Object::string_literal(*name),
                "UF" => Object::string_literal(*name),
                "Desc" => Object::string_literal(format!("About {name}")),
                "EF" => dictionary! { "F" => file },
            });
            names.push(Object::string_literal(*name));
            names.push(spec.into());
        }
        let catalog = doc.add_object(dictionary! {
            "Type" => "Catalog", "Pages" => pages,
            "Names" => dictionary! { "EmbeddedFiles" => dictionary! { "Names" => names } },
        });
        doc.trailer.set("Root", catalog);
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        poppler::Document::from_bytes(&gtk::glib::Bytes::from_owned(bytes), None).unwrap()
    }

    #[test]
    fn lists_and_saves_attachments() {
        // Sorted by name, as PDF name trees are.
        let doc = document(&[("../data.csv", b"a,b\n1,2\n"), ("notes.txt", b"hello")]);
        let items = list(&doc);
        assert_eq!(
            items,
            [
                Item {
                    name: "data.csv".into(),
                    description: Some("About ../data.csv".into()),
                    size: 8
                },
                Item {
                    name: "notes.txt".into(),
                    description: Some("About notes.txt".into()),
                    size: 5
                },
            ]
        );
        let dir = std::env::temp_dir().join(format!("makula-attachments-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("saved.csv");
        std::fs::write(&target, b"old").unwrap();
        save(&doc, 0, &target).unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"a,b\n1,2\n");
        // Nothing left behind but the file.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        assert!(save(&doc, 5, &target).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_document_without_attachments_lists_none() {
        assert!(list(&crate::links::tests::document()).is_empty());
    }
}
