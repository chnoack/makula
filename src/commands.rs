//! Every user-facing command, its keyboard bindings and its documentation.
//!
//! Keyboard handling, the footer, the window actions and the help dialog are
//! all generated from this single table so they never drift apart.

use gtk::gdk;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    NextPage,
    PrevPage,
    FirstPage,
    LastPage,
    SelectPage,
    SelectDocument,
    Copy,
    ClearSelection,
    Open,
    Help,
    About,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Navigation,
    Selection,
    Application,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Navigation => "Navigation",
            Group::Selection => "Selection",
            Group::Application => "Application",
        }
    }
}

pub struct CommandInfo {
    pub command: Command,
    /// Name of the `win.` action.
    pub action: &'static str,
    pub group: Group,
    /// Long description (help dialog).
    pub description: &'static str,
    /// Key labels shown in the help dialog.
    pub keys: &'static [&'static str],
    /// Compact entry for the footer: (key label, short description).
    pub footer: Option<(&'static str, &'static str)>,
}

pub const COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        command: Command::NextPage,
        action: "next-page",
        group: Group::Navigation,
        description: "Next page",
        keys: &["Page Down", "Ctrl+F", "→", "↓", "j", "Space"],
        footer: Some(("PgDn/^F", "Next")),
    },
    CommandInfo {
        command: Command::PrevPage,
        action: "prev-page",
        group: Group::Navigation,
        description: "Previous page",
        keys: &["Page Up", "Ctrl+B", "←", "↑", "k", "Shift+Space"],
        footer: Some(("PgUp/^B", "Prev")),
    },
    CommandInfo {
        command: Command::FirstPage,
        action: "first-page",
        group: Group::Navigation,
        description: "First page",
        keys: &["Home", "g"],
        footer: None,
    },
    CommandInfo {
        command: Command::LastPage,
        action: "last-page",
        group: Group::Navigation,
        description: "Last page",
        keys: &["End", "G"],
        footer: None,
    },
    CommandInfo {
        command: Command::SelectPage,
        action: "select-page",
        group: Group::Selection,
        description: "Select all text on the current page",
        keys: &["v"],
        footer: Some(("v", "Page")),
    },
    CommandInfo {
        command: Command::SelectDocument,
        action: "select-document",
        group: Group::Selection,
        description: "Select all text in the document",
        keys: &["V", "Ctrl+A"],
        footer: Some(("V", "All")),
    },
    CommandInfo {
        command: Command::Copy,
        action: "copy",
        group: Group::Selection,
        description: "Copy selected text to the clipboard",
        keys: &["y", "Ctrl+C"],
        footer: Some(("y", "Copy")),
    },
    CommandInfo {
        command: Command::ClearSelection,
        action: "clear-selection",
        group: Group::Selection,
        description: "Clear the selection",
        keys: &["Esc"],
        footer: Some(("Esc", "Unselect")),
    },
    CommandInfo {
        command: Command::Open,
        action: "open",
        group: Group::Application,
        description: "Open a PDF document",
        keys: &["o", "Ctrl+O"],
        footer: Some(("o", "Open")),
    },
    CommandInfo {
        command: Command::Help,
        action: "help",
        group: Group::Application,
        description: "Show navigation and shortcuts",
        keys: &["?"],
        footer: Some(("?", "Help")),
    },
    CommandInfo {
        command: Command::About,
        action: "about",
        group: Group::Application,
        description: "Show application information",
        keys: &["i"],
        footer: Some(("i", "Info")),
    },
    CommandInfo {
        command: Command::Quit,
        action: "quit",
        group: Group::Application,
        description: "Quit Makula",
        keys: &["q", "Ctrl+Q"],
        footer: Some(("q", "Quit")),
    },
];

pub fn info(command: Command) -> &'static CommandInfo {
    COMMANDS
        .iter()
        .find(|c| c.command == command)
        .expect("every command is listed in COMMANDS")
}

/// Map a key press to a command.
pub fn for_key(key: gdk::Key, state: gdk::ModifierType) -> Option<Command> {
    use Command::*;
    use gdk::Key;

    let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    if state.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::SUPER_MASK) {
        return None;
    }

    if ctrl {
        return match key.to_lower() {
            Key::f => Some(NextPage),
            Key::b => Some(PrevPage),
            Key::a => Some(SelectDocument),
            Key::c => Some(Copy),
            Key::o => Some(Open),
            Key::q => Some(Quit),
            _ => None,
        };
    }

    match key {
        Key::Page_Down | Key::KP_Page_Down | Key::Right | Key::Down | Key::j => Some(NextPage),
        Key::Page_Up | Key::KP_Page_Up | Key::Left | Key::Up | Key::k => Some(PrevPage),
        Key::space if shift => Some(PrevPage),
        Key::space => Some(NextPage),
        Key::Home | Key::KP_Home | Key::g => Some(FirstPage),
        Key::End | Key::KP_End | Key::G => Some(LastPage),
        Key::v => Some(SelectPage),
        Key::V => Some(SelectDocument),
        Key::y => Some(Copy),
        Key::Escape => Some(ClearSelection),
        Key::o => Some(Open),
        Key::question => Some(Help),
        Key::i => Some(About),
        Key::q => Some(Quit),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gdk::{Key, ModifierType as M};

    #[test]
    fn required_bindings() {
        let none = M::empty();
        assert_eq!(for_key(Key::Page_Down, none), Some(Command::NextPage));
        assert_eq!(for_key(Key::Page_Up, none), Some(Command::PrevPage));
        assert_eq!(for_key(Key::f, M::CONTROL_MASK), Some(Command::NextPage));
        assert_eq!(for_key(Key::b, M::CONTROL_MASK), Some(Command::PrevPage));
        assert_eq!(for_key(Key::v, none), Some(Command::SelectPage));
        assert_eq!(
            for_key(Key::V, M::SHIFT_MASK),
            Some(Command::SelectDocument)
        );
        assert_eq!(for_key(Key::y, none), Some(Command::Copy));
        assert_eq!(for_key(Key::Escape, none), Some(Command::ClearSelection));
        assert_eq!(for_key(Key::q, none), Some(Command::Quit));
        assert_eq!(for_key(Key::question, M::SHIFT_MASK), Some(Command::Help));
        assert_eq!(for_key(Key::i, none), Some(Command::About));
    }

    #[test]
    fn modifiers_do_not_leak() {
        assert_eq!(for_key(Key::v, M::ALT_MASK), None);
        assert_eq!(for_key(Key::v, M::CONTROL_MASK), None);
        assert_eq!(
            for_key(Key::F, M::CONTROL_MASK | M::SHIFT_MASK),
            Some(Command::NextPage)
        );
    }

    #[test]
    fn table_is_complete_and_unique() {
        let all = [
            Command::NextPage,
            Command::PrevPage,
            Command::FirstPage,
            Command::LastPage,
            Command::SelectPage,
            Command::SelectDocument,
            Command::Copy,
            Command::ClearSelection,
            Command::Open,
            Command::Help,
            Command::About,
            Command::Quit,
        ];
        assert_eq!(COMMANDS.len(), all.len());
        for c in all {
            info(c);
        }
        let mut actions: Vec<_> = COMMANDS.iter().map(|c| c.action).collect();
        actions.sort();
        actions.dedup();
        assert_eq!(actions.len(), COMMANDS.len());
    }
}
