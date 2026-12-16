//! The help (`?`) and info (`i`) modals.
//!
//! The help dialog's keyboard section is generated entirely from
//! `commands::COMMANDS`, so it always matches the real bindings; only the
//! mouse section below is written out by hand. The info dialog shows the
//! app itself (name, icon, version), the open document's properties, and
//! the usual about details (license, links) that don't fit alongside them.

use adw::prelude::*;
use gtk::gdk;

use crate::commands::{COMMANDS, Group};

/// The app icon, embedded at compile time so it always renders regardless
/// of whether the system's GTK icon theme knows about `APP_ID` (on macOS,
/// nothing registers it there even inside an app bundle).
const ICON_SVG: &[u8] = include_bytes!("../icons/io.github.makula.Makula.svg");

fn app_icon() -> gtk::Image {
    match gdk::Texture::from_bytes(&gtk::glib::Bytes::from_static(ICON_SVG)) {
        Ok(texture) => gtk::Image::from_paintable(Some(&texture)),
        Err(_) => gtk::Image::from_icon_name(crate::APP_ID),
    }
}

/// A row of key-cap labels, e.g. for one command's bindings.
fn keycaps(keys: &[&str]) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(4)
        .valign(gtk::Align::Center)
        .build();
    for key in keys {
        let key = crate::commands::display_key(key);
        let label = gtk::Label::new(Some(&key));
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

/// Facts about the open document, shown in the info dialog's "Document"
/// section; `None` there when no document is open.
pub struct DocumentInfo {
    /// The full file path (or its URI, for a non-local file).
    pub path: String,
    /// `None` if its size could not be read.
    pub size: Option<u64>,
    pub pages: i32,
    pub encrypted: bool,
    pub signed: bool,
}

/// A row with a value label on the trailing side.
fn value_row(title: &str, value: &str) -> adw::ActionRow {
    let value = gtk::Label::builder()
        .label(value)
        .css_classes(["dim-label"])
        .valign(gtk::Align::Center)
        .build();
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&value);
    row
}

/// A row whose value is a clickable link.
fn link_row(title: &str, url: &str) -> adw::ActionRow {
    let link = gtk::Label::builder()
        .use_markup(true)
        .label(format!("<a href=\"{url}\">{url}</a>"))
        .valign(gtk::Align::Center)
        .build();
    let row = adw::ActionRow::builder().title(title).build();
    row.add_suffix(&link);
    row
}

/// `bytes`, human-readable (KB/MB/GB, 1000-based like Finder/Nautilus).
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

/// Show the "Info" dialog: the app's name, icon and version; the open
/// document's properties, if any; and the usual about details (license,
/// links).
pub fn show_info(parent: &impl IsA<gtk::Widget>, document: Option<DocumentInfo>) {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .build();

    let header = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_top(24)
        .margin_bottom(12)
        .margin_start(24)
        .margin_end(24)
        .build();
    let icon = app_icon();
    icon.set_pixel_size(64);
    let texts = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .build();
    let name = gtk::Label::builder()
        .label(crate::APP_NAME)
        .css_classes(["title-2"])
        .xalign(0.0)
        .build();
    let version = gtk::Label::builder()
        .label(format!("Version {}", crate::VERSION))
        .css_classes(["dim-label"])
        .xalign(0.0)
        .build();
    texts.append(&name);
    texts.append(&version);
    header.append(&icon);
    header.append(&texts);
    content.append(&header);

    let page = adw::PreferencesPage::new();

    if let Some(doc) = document {
        let group = adw::PreferencesGroup::builder().title("Document").build();
        group.add(&value_row("Path", &doc.path));
        let size = doc.size.map(human_size).unwrap_or_else(|| "—".to_owned());
        group.add(&value_row("Size", &size));
        group.add(&value_row("Pages", &doc.pages.to_string()));
        group.add(&value_row("Encrypted", if doc.encrypted { "Yes" } else { "No" }));
        group.add(&value_row("Signed", if doc.signed { "Yes" } else { "No" }));
        page.add(&group);
    }

    let about = adw::PreferencesGroup::builder()
        .title("About")
        .description(
            "A clean, native PDF previewer for Linux and macOS.\n\
             Built with Rust, GTK 4, libadwaita and Poppler.",
        )
        .build();
    about.add(&value_row("Developer", "chnoack"));
    about.add(&value_row("License", "MIT"));
    about.add(&value_row("Copyright", crate::COPYRIGHT));
    about.add(&link_row("Website", crate::REPOSITORY));
    about.add(&link_row("Issues", &format!("{}/issues", crate::REPOSITORY)));
    page.add(&about);

    content.append(&page);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&content));

    let dialog = adw::Dialog::builder()
        .title("Info")
        .content_width(440)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}
