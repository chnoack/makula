//! The window's widgets that are built once and only wired up elsewhere:
//! the header bar, the page shown with no document, the search bar and the
//! page's right-click menu.

use adw::prelude::*;
use gtk::gio;

use crate::commands::{self, Command};

/// A button running `command`, with `label` and the command's first
/// shortcut as tooltip.
fn command_button(icon: &str, command: Command, label: &str) -> gtk::Button {
    let info = commands::info(command);
    let tooltip = match info.keys.first() {
        Some(key) => format!("{label} ({})", commands::display_key(key)),
        None => label.to_owned(),
    };
    gtk::Button::builder()
        .icon_name(icon)
        .action_name(format!("win.{}", info.action))
        .tooltip_text(tooltip)
        .build()
}

/// Buttons joined into one group, as in GNOME header bars.
fn linked(buttons: &[gtk::Button]) -> gtk::Box {
    let group = gtk::Box::builder().css_classes(["linked"]).build();
    for button in buttons {
        group.append(button);
    }
    group
}

/// The header bar: thumbnails, open and save on the left; rotation, zoom and
/// page turns on the right.
pub(super) fn header_bar(title: &adw::WindowTitle) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(title));

    header.pack_start(&command_button(
        "sidebar-show-symbolic",
        Command::ToggleSidebar,
        "Page Thumbnails",
    ));
    header.pack_start(&command_button(
        "document-open-symbolic",
        Command::Open,
        "Open…",
    ));
    header.pack_start(&command_button(
        "document-save-symbolic",
        Command::Save,
        "Save Changes",
    ));
    // pack_end adds from the right: page turns, zoom, rotation.
    header.pack_end(&linked(&[
        command_button("go-previous-symbolic", Command::PrevPage, "Previous Page"),
        command_button("go-next-symbolic", Command::NextPage, "Next Page"),
    ]));
    header.pack_end(&linked(&[
        command_button("zoom-out-symbolic", Command::ZoomOut, "Zoom Out"),
        command_button("zoom-in-symbolic", Command::ZoomIn, "Zoom In"),
    ]));
    header.pack_end(&linked(&[
        command_button(
            "object-rotate-left-symbolic",
            Command::RotatePageLeft,
            "Rotate Page Left",
        ),
        command_button(
            "object-rotate-right-symbolic",
            Command::RotatePageRight,
            "Rotate Page Right",
        ),
    ]));
    header
}

/// Shown while no document is open.
pub(super) fn empty_page() -> adw::StatusPage {
    let open_cta = gtk::Button::builder()
        .label("Open Document…")
        .action_name("win.open")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    adw::StatusPage::builder()
        .icon_name("x-office-document-symbolic")
        .title("No Document")
        .description("Press <b>o</b> to open a PDF or an image, or drop one here.")
        .child(&open_cta)
        .build()
}

/// The search bar below the header, with its entry and the match count label.
pub(super) fn search_bar() -> (gtk::SearchBar, gtk::SearchEntry, gtk::Label) {
    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Search")
        .hexpand(true)
        .build();
    let search_label = gtk::Label::builder()
        .css_classes(["dim-label", "numeric"])
        .build();
    let search_nav = linked(&[
        command_button("go-up-symbolic", Command::SearchPrev, "Previous Match"),
        command_button("go-down-symbolic", Command::SearchNext, "Next Match"),
    ]);
    let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    search_row.append(&search_entry);
    search_row.append(&search_label);
    search_row.append(&search_nav);
    let search_bar = gtk::SearchBar::builder()
        .child(
            &adw::Clamp::builder()
                .maximum_size(560)
                .child(&search_row)
                .build(),
        )
        .show_close_button(true)
        .build();
    search_bar.connect_entry(&search_entry);
    (search_bar, search_entry, search_label)
}

/// The page's right-click menu.
pub(super) fn context_menu_model() -> gio::Menu {
    let sections: [&[(&str, Command)]; 5] = [
        &[("Copy", Command::Copy), ("Highlight", Command::Highlight)],
        &[
            ("Select Page", Command::SelectPage),
            ("Select All", Command::SelectDocument),
        ],
        &[
            ("Zoom In", Command::ZoomIn),
            ("Zoom Out", Command::ZoomOut),
            ("Zoom to Fit", Command::ZoomFit),
            ("Zoom to Width", Command::ZoomFitWidth),
            ("Two Pages Side by Side", Command::TwoPages),
            ("Present", Command::Present),
        ],
        &[
            ("Rotate Page Left", Command::RotatePageLeft),
            ("Rotate Page Right", Command::RotatePageRight),
            ("Rotate All Pages Left", Command::RotateAllLeft),
            ("Rotate All Pages Right", Command::RotateAllRight),
            ("Insert Pages From File…", Command::InsertPages),
            ("Redact Areas", Command::Redact),
            ("Mark Areas", Command::Markup),
            ("Sign", Command::Sign),
            ("Sign With a New Signature…", Command::NewSignature),
        ],
        &[
            ("Save Changes", Command::Save),
            ("Save As…", Command::SaveAs),
            ("Print…", Command::Print),
        ],
    ];
    let menu = gio::Menu::new();
    for entries in sections {
        let section = gio::Menu::new();
        for &(label, command) in entries {
            let action = format!("win.{}", commands::info(command).action);
            section.append(Some(label), Some(&action));
        }
        menu.append_section(None, &section);
    }
    menu
}
