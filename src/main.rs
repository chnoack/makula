//! Makula — a native PDF previewer for Linux.

mod commands;
mod dialogs;
mod footer;
mod layout;
mod page;
mod redact;
mod render;
mod rotation;
mod save;
mod search;
mod selection;
mod sidebar;
mod style;
mod viewer;
mod worker;

use adw::prelude::*;
use gtk::gio;

pub const APP_ID: &str = "io.github.makula.Makula";
pub const APP_NAME: &str = "Makula";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub const COPYRIGHT: &str = "© 2026 chnoack";

fn main() -> gtk::glib::ExitCode {
    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    app.connect_startup(|_| style::load());

    app.connect_activate(|app| {
        viewer::Viewer::new(app).present();
    });

    app.connect_open(|app, files, _hint| {
        for file in files {
            let viewer = viewer::Viewer::new(app);
            viewer.open(file);
            viewer.present();
        }
    });

    app.run()
}
