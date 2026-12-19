//! Makula — a native PDF previewer for Linux.
//!
//! Entry point: builds the `adw::Application` and wires its lifecycle to
//! [`viewer::Viewer`], the main window. `activate` fires when the app is
//! launched with no file (e.g. from a menu) and opens one empty viewer;
//! `open` fires instead when the desktop hands the app one or more files
//! (e.g. double-click, "Open With", `makula a.pdf b.pdf`), opening one
//! viewer per file. Everything past the window — rendering, editing,
//! saving — lives under `viewer` and the modules it depends on.

mod attachments;
mod commands;
mod contents;
mod dialogs;
mod export;
mod footer;
mod forms;
mod highlight;
mod image;
mod jxl;
mod layout;
mod links;
mod markup;
mod ocr;
mod outline;
mod page;
mod positions;
mod redact;
mod render;
mod rotation;
mod rules;
mod save;
mod search;
mod selection;
mod sidebar;
mod signature;
mod style;
mod viewer;
mod worker;

use adw::prelude::*;
use gtk::gio;

pub const APP_ID: &str = "io.github.chnoack.Makula";
pub const APP_NAME: &str = "Makula";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub const COPYRIGHT: &str = "© 2026 chnoack";

fn main() -> gtk::glib::ExitCode {
    // HANDLES_OPEN makes GTK route file arguments / file-manager "Open With"
    // to `connect_open` below instead of `connect_activate`.
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|_| style::load());

    // No file given: one empty window.
    app.connect_activate(|app| {
        viewer::Viewer::new(app).present();
    });

    // One or more files given: one window per file, each opened right away.
    app.connect_open(|app, files, _hint| {
        for file in files {
            let viewer = viewer::Viewer::new(app);
            viewer.open(file);
            viewer.present();
        }
    });

    app.run()
}
