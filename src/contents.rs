//! The table of contents in the sidebar: a tree of the document's outline
//! entries. A click on an entry follows it; the entry of the page shown is
//! highlighted.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::links::Target;
use crate::outline::Entry;

/// Rows name their entry by its path: indices from the top, joined by "/".
fn entry<'a>(entries: &'a [Entry], path: &str) -> Option<&'a Entry> {
    let mut list = entries;
    let mut found = None;
    for part in path.split('/') {
        let entry = list.get(part.parse::<usize>().ok()?)?;
        list = &entry.children;
        found = Some(entry);
    }
    found
}

/// The paths of `n` entries under `parent` (the top, if none).
fn paths(parent: Option<&str>, n: usize) -> gtk::StringList {
    let paths: Vec<String> = (0..n)
        .map(|i| match parent {
            Some(parent) => format!("{parent}/{i}"),
            None => i.to_string(),
        })
        .collect();
    gtk::StringList::new(&paths.iter().map(String::as_str).collect::<Vec<_>>())
}

/// The path of the row `item` shows.
fn row_path(item: &glib::Object) -> Option<glib::GString> {
    let row = item.downcast_ref::<gtk::TreeListRow>()?;
    Some(row.item()?.downcast::<gtk::StringObject>().ok()?.string())
}

type Follow = Rc<RefCell<Option<Box<dyn Fn(Target)>>>>;

pub struct Contents {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListView,
    selection: gtk::SingleSelection,
    entries: Rc<RefCell<Rc<Vec<Entry>>>>,
    follow: Follow,
}

impl Contents {
    pub fn new() -> Self {
        let entries: Rc<RefCell<Rc<Vec<Entry>>>> = Rc::default();
        let follow: Follow = Rc::default();

        let factory = gtk::SignalListItemFactory::new();
        let (lookup, on_click) = (entries.clone(), follow.clone());
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            let label = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .build();
            let expander = gtk::TreeExpander::builder().child(&label).build();
            item.set_child(Some(&expander));

            // A click on the title follows the entry; the expander's
            // arrow only opens and closes it.
            let click = gtk::GestureClick::new();
            let (lookup, on_click, item) = (lookup.clone(), on_click.clone(), item.downgrade());
            click.connect_released(move |_, _, _, _| {
                let Some(path) = item
                    .upgrade()
                    .and_then(|i| i.item())
                    .and_then(|i| row_path(&i))
                else {
                    return;
                };
                let target = entry(&lookup.borrow(), &path).map(|e| e.target.clone());
                if let (Some(target), Some(follow)) = (target, on_click.borrow().as_ref()) {
                    follow(target);
                }
            });
            label.add_controller(click);
        });
        let lookup = entries.clone();
        factory.connect_bind(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            let (Some(expander), Some(row)) = (
                item.child().and_downcast::<gtk::TreeExpander>(),
                item.item().and_downcast::<gtk::TreeListRow>(),
            ) else {
                return;
            };
            expander.set_list_row(Some(&row));
            let title = row_path(row.upcast_ref())
                .and_then(|path| entry(&lookup.borrow(), &path).map(|e| e.title.clone()))
                .unwrap_or_default();
            if let Some(label) = expander.child().and_downcast::<gtk::Label>() {
                label.set_label(&title);
                label.set_tooltip_text(Some(&title));
            }
        });
        factory.connect_unbind(|_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            if let Some(expander) = item.child().and_downcast::<gtk::TreeExpander>() {
                expander.set_list_row(None);
            }
        });

        let selection = gtk::SingleSelection::builder()
            .autoselect(false)
            .can_unselect(true)
            .build();
        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .css_classes(["navigation-sidebar", "makula-contents"])
            .build();
        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list)
            .build();
        Self {
            widget,
            list,
            selection,
            entries,
            follow,
        }
    }

    /// Show `entries`, opened as the PDF asks.
    pub fn set_entries(&self, entries: Vec<Entry>) {
        let count = entries.len();
        *self.entries.borrow_mut() = Rc::new(entries);
        let lookup = self.entries.clone();
        let model = gtk::TreeListModel::new(paths(None, count), false, false, move |item| {
            let path = item.downcast_ref::<gtk::StringObject>()?.string();
            let entries = lookup.borrow();
            let children = entry(&entries, &path)?.children.len();
            (children > 0).then(|| paths(Some(&path), children).upcast::<gio::ListModel>())
        });
        // Rows of opened entries appear right after them, so they are
        // opened in turn.
        let mut i = 0;
        while i < model.n_items() {
            if let Some(row) = model.row(i)
                && let Some(path) = row_path(row.upcast_ref())
                && entry(&self.entries.borrow(), &path).is_some_and(|e| e.open)
            {
                row.set_expanded(true);
            }
            i += 1;
        }
        self.selection.set_model(Some(&model));
    }

    /// Call `follow` with the target of an entry clicked.
    pub fn connect_follow(&self, follow: impl Fn(Target) + 'static) {
        *self.follow.borrow_mut() = Some(Box::new(follow));
    }

    /// Highlight the entry of the page at `current`: of the rows shown,
    /// the last one leading to it, or else to the nearest page before it.
    /// `position` says where a target is in the pages shown.
    pub fn mark(&self, position: impl Fn(&Target) -> Option<i32>, current: i32) {
        let Some(model) = self.selection.model() else {
            return;
        };
        let entries = self.entries.borrow();
        let mut best: Option<(u32, i32)> = None;
        for i in 0..model.n_items() {
            let Some(pos) = model
                .item(i)
                .and_then(|item| row_path(&item))
                .and_then(|path| entry(&entries, &path).and_then(|e| position(&e.target)))
            else {
                continue;
            };
            if pos <= current && best.is_none_or(|(_, b)| pos >= b) {
                best = Some((i, pos));
            }
        }
        match best {
            Some((row, _)) if self.selection.selected() != row => {
                self.selection.set_selected(row);
                self.list
                    .scroll_to(row, gtk::ListScrollFlags::NONE, None::<gtk::ScrollInfo>);
            }
            Some(_) => {}
            None => self.selection.set_selected(gtk::INVALID_LIST_POSITION),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_find_their_entry() {
        let outline = crate::outline::outline(&crate::outline::tests::document());
        assert_eq!(entry(&outline, "0").map(|e| e.title.as_str()), Some("One"));
        assert_eq!(
            entry(&outline, "1/1").map(|e| e.title.as_str()),
            Some("Two B")
        );
        assert!(entry(&outline, "1/2").is_none());
        assert!(entry(&outline, "x").is_none());
        assert!(entry(&outline, "").is_none());
    }
}
