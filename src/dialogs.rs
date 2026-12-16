//! The help (`?`) and about (`i`) modals.
//!
//! The help dialog's keyboard section is generated entirely from
//! `commands::COMMANDS`, so it always matches the real bindings; only the
//! mouse section below is written out by hand.

use adw::prelude::*;

use crate::commands::{COMMANDS, Group};

/// A row of key-cap labels, e.g. for one command's bindings.
fn keycaps(keys: &[&str]) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(4)
        .valign(gtk::Align::Center)
        .build();
    for key in keys {
        let label = gtk::Label::new(Some(key));
        label.add_css_class("help-keycap");
        row.append(&label);
    }
    row
}

/// A preferences-style row: a title with its key caps on the trailing side.
fn row(title: &str, keys: &[&str]) -> adw::ActionRow {
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&keycaps(keys));
    row
}

/// Show the "Navigation & Shortcuts" dialog, one group per section, plus a
/// hand-written mouse section.
pub fn show_help(parent: &impl IsA<gtk::Widget>) {
    let page = adw::PreferencesPage::new();

    for group in Group::ALL {
        let prefs = adw::PreferencesGroup::builder()
            .title(group.title())
            .build();
        for info in COMMANDS.iter().filter(|c| c.group == group) {
            prefs.add(&row(info.description, info.keys));
        }
        page.add(&prefs);
    }

    let mouse = adw::PreferencesGroup::builder()
        .title("Mouse")
        .description("Every keyboard command is also a clickable entry in the footer.")
        .build();
    for (title, keys) in [
        ("Select text", &["Drag"][..]),
        ("Select a word", &["Double-click"]),
        ("Select a line", &["Triple-click"]),
        ("Clear the selection", &["Click"]),
        ("Turn pages (pan when zoomed in)", &["Scroll", "‹ ›"]),
        ("Go to a page", &["Click thumbnail"]),
        ("Zoom", &["Ctrl+Scroll", "Pinch"]),
        ("Rotate the page", &["↺ ↻"]),
        ("Open a document", &["Drop file"]),
        ("Copy or select all", &["Right-click"]),
    ] {
        mouse.add(&row(title, keys));
    }
    page.add(&mouse);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));

    let dialog = adw::Dialog::builder()
        .title("Navigation & Shortcuts")
        .content_width(520)
        .content_height(640)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}

/// Show the standard libadwaita "About Makula" dialog.
pub fn show_about(parent: &impl IsA<gtk::Widget>) {
    let about = adw::AboutDialog::builder()
        .application_name(crate::APP_NAME)
        .application_icon(crate::APP_ID)
        .version(crate::VERSION)
        .comments("A clean, native PDF previewer for Linux.\nBuilt with Rust, GTK 4, libadwaita and Poppler.")
        .developer_name("chnoack")
        .copyright(crate::COPYRIGHT)
        .license_type(gtk::License::MitX11)
        .website(crate::REPOSITORY)
        .issue_url(format!("{}/issues", crate::REPOSITORY))
        .build();
    about.add_link("Source Code (GitHub)", crate::REPOSITORY);
    about.present(Some(parent));
}
