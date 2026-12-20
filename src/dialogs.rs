//! The help dialog (`?`), in four sections: about the app (name, icon,
//! version, license, links), the open document's properties, navigation &
//! shortcuts, and the mouse.
//!
//! The shortcuts are generated entirely from `commands::COMMANDS`, so they
//! always match the real bindings; only the mouse section is written out by
//! hand.

use adw::prelude::*;
use gtk::gdk;

use crate::commands::{COMMANDS, Group};

/// The app icon, embedded at compile time so it always renders regardless
/// of whether the system's GTK icon theme knows about `APP_ID` (on macOS,
/// nothing registers it there even inside an app bundle).
const ICON_SVG: &[u8] = include_bytes!("../icons/io.github.chnoack.Makula.svg");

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

/// Facts about the open document, shown in the info dialog's "Document"
/// section; `None` there when no document is open.
pub struct DocumentInfo {
    /// The full file path (or its URI, for a non-local file).
    pub path: String,
    /// `None` if its size could not be read.
    pub size: Option<u64>,
    pub kind: DocumentKind,
}

/// What the open document is, with the facts shown about that kind.
pub enum DocumentKind {
    Pdf {
        pages: i32,
        encrypted: bool,
        signed: bool,
    },
    /// An image opened as a page: its size in pixels, as shown.
    Image { width: i32, height: i32 },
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

/// A section of the help dialog: a heading that opens and closes it, over
/// `content`, its groups. Closed at first.
fn section(title: &str, content: &gtk::Box) -> gtk::Expander {
    let heading = gtk::Label::builder()
        .label(title)
        .css_classes(["title-3"])
        .xalign(0.0)
        .build();
    content.set_margin_top(12);
    gtk::Expander::builder()
        .label_widget(&heading)
        .child(content)
        .expanded(false)
        .build()
}

/// The groups of a section, one above the other.
fn groups() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build()
}

/// The app's icon, name and version, side by side.
fn app_header() -> gtk::Box {
    let header = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    let icon = app_icon();
    icon.set_pixel_size(64);
    let texts = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Center)
        .build();
    let name = gtk::Label::builder()
        .label(crate::APP_NAME)
        .css_classes(["title-3"])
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
    header
}

/// Show the help dialog: the app's icon, name, version and what it is on
/// top, then sections to open on their own: about the app (developer,
/// license, links);
/// the open document's properties (`document`, `None` when none is open);
/// navigation & shortcuts, one group per section of commands; and the
/// mouse.
pub fn show_help(parent: &impl IsA<gtk::Widget>, document: Option<DocumentInfo>) {
    let sections = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();

    // Always in view, above the sections: what this is.
    sections.append(&app_header());
    let abstract_ = gtk::Label::builder()
        .label(
            "A clean, native PDF previewer for Linux and macOS.\n\
             Built with Rust, GTK 4, libadwaita and Poppler.",
        )
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .margin_bottom(6)
        .build();
    sections.append(&abstract_);

    let about = groups();
    let details = adw::PreferencesGroup::new();
    details.add(&value_row("Developer", "chnoack"));
    details.add(&value_row("License", "MIT"));
    details.add(&value_row("Copyright", crate::COPYRIGHT));
    details.add(&link_row("Website", crate::REPOSITORY));
    details.add(&link_row(
        "Issues",
        &format!("{}/issues", crate::REPOSITORY),
    ));
    about.append(&details);
    sections.append(&section("About", &about));

    let document_section = groups();
    let group = adw::PreferencesGroup::new();
    match document {
        Some(doc) => {
            group.add(&value_row("Path", &doc.path));
            let size = doc.size.map(human_size).unwrap_or_else(|| "—".to_owned());
            group.add(&value_row("Size", &size));
            let yes_no = |b: bool| if b { "Yes" } else { "No" };
            match doc.kind {
                DocumentKind::Pdf {
                    pages,
                    encrypted,
                    signed,
                } => {
                    group.add(&value_row("Pages", &pages.to_string()));
                    group.add(&value_row("Encrypted", yes_no(encrypted)));
                    group.add(&value_row("Signed", yes_no(signed)));
                }
                DocumentKind::Image { width, height } => {
                    group.add(&value_row("Resolution", &format!("{width}×{height}")));
                }
            }
        }
        None => group.add(
            &adw::ActionRow::builder()
                .title("No document is open")
                .build(),
        ),
    }
    document_section.append(&group);
    sections.append(&section("Document", &document_section));

    let shortcuts = groups();
    for group in Group::ALL {
        let prefs = adw::PreferencesGroup::builder()
            .title(group.title())
            .build();
        for info in COMMANDS.iter().filter(|c| c.group == group) {
            prefs.add(&row(info.description, info.keys));
        }
        shortcuts.append(&prefs);
    }
    sections.append(&section("Navigation & Shortcuts", &shortcuts));

    let mouse = groups();
    let gestures = adw::PreferencesGroup::builder()
        .description("Every keyboard command is also a clickable entry in the footer.")
        .build();
    for (title, keys) in [
        ("Select text", &["Drag"][..]),
        ("Select a word", &["Double-click"]),
        ("Select a line", &["Triple-click"]),
        ("Clear the selection", &["Click"]),
        ("Edit a mark or signature not yet saved", &["Click it"]),
        (
            "Move or resize a signature not yet saved",
            &["Drag it", "Drag a corner"],
        ),
        ("Follow a link", &["Click the link"]),
        ("Fill in a form field", &["Click the field"]),
        ("Turn pages (pan when zoomed in)", &["Scroll", "‹ ›"]),
        ("Go to a page", &["Click thumbnail"]),
        ("Go to a chapter", &["Click in Contents"]),
        ("Zoom", &["Ctrl+Scroll", "Pinch"]),
        ("Rotate the page", &["↺ ↻"]),
        ("Open a document", &["Drop file"]),
        ("Copy or select all", &["Right-click"]),
    ] {
        gestures.add(&row(title, keys));
    }
    mouse.append(&gestures);
    sections.append(&section("Mouse", &mouse));

    let clamp = adw::Clamp::builder()
        .maximum_size(560)
        .child(&sections)
        .build();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&clamp)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&scrolled));

    let dialog = adw::Dialog::builder()
        .title("Help")
        .content_width(560)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}
