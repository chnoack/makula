//! A ratatui-style footer: a single row of `key description` hints.
//!
//! Every hint is a flat button bound to the matching window action, so the
//! footer doubles as the mouse interface for all keyboard commands.

use gtk::prelude::*;

use crate::commands::{COMMANDS, Command};

/// Commands whose hint is hidden until `Footer::set_shown` shows it.
const ON_DEMAND: [Command; 2] = [Command::Ocr, Command::Contents];

/// The status bar: a scrollable row of hint buttons plus a status label.
pub struct Footer {
    pub widget: gtk::Box,
    /// The right-aligned message set by [`Footer::set_status`].
    status: gtk::Label,
    /// The hint button of each command in the footer.
    buttons: Vec<(Command, gtk::Button)>,
}

impl Footer {
    /// Build one hint button per command that opts into the footer
    /// (`CommandInfo::footer`), each bound to its `win.` action so clicking
    /// it behaves exactly like pressing the key.
    pub fn new() -> Self {
        let hints = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let mut buttons = Vec::new();
        for info in COMMANDS {
            let Some((key, desc)) = info.footer else {
                continue;
            };

            let key = crate::commands::display_key(key);
            let key_label = gtk::Label::new(Some(&key));
            key_label.add_css_class("keycap");
            let desc_label = gtk::Label::new(Some(desc));
            desc_label.add_css_class("hint-desc");

            let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            content.append(&key_label);
            content.append(&desc_label);

            let button = gtk::Button::builder()
                .child(&content)
                .action_name(format!("win.{}", info.action))
                .tooltip_text(info.description)
                .focusable(false)
                .css_classes(["flat"])
                .visible(!ON_DEMAND.contains(&info.command))
                .build();
            hints.append(&button);
            buttons.push((info.command, button));
        }

        // Clip the hints instead of forcing a minimum window width.
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::External)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .hexpand(true)
            .child(&hints)
            .build();

        let status = gtk::Label::builder()
            .ellipsize(gtk::pango::EllipsizeMode::Start)
            .css_classes(["status"])
            .build();

        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        widget.add_css_class("makula-footer");
        widget.append(&scroller);
        widget.append(&status);

        Self {
            widget,
            status,
            buttons,
        }
    }

    /// Show or hide the hint of `command`.
    pub fn set_shown(&self, command: Command, shown: bool) {
        for (_, button) in self.buttons.iter().filter(|(c, _)| *c == command) {
            button.set_visible(shown);
        }
    }

    pub fn set_status(&self, text: &str) {
        self.status.set_label(text);
    }
}
