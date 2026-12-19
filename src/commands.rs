//! Every user-facing command, its keyboard bindings and its documentation.
//!
//! Keyboard handling, the footer, the window actions and the help dialog are
//! all generated from this single table so they never drift apart.

use std::borrow::Cow;

use gtk::gdk;

/// Every action the user can trigger, independent of how (key, footer
/// button or `win.` action). Looked up in `COMMANDS` for its details.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    NextPage,
    PrevPage,
    FirstPage,
    LastPage,
    Back,
    ScrollDown,
    ScrollUp,
    ScrollLeft,
    ScrollRight,
    ToggleSidebar,
    Contents,
    Present,
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomFitWidth,
    TwoPages,
    RotatePageRight,
    RotatePageLeft,
    RotateAllRight,
    RotateAllLeft,
    DeletePage,
    InsertPages,
    Redact,
    Markup,
    Sign,
    NewSignature,
    Undo,
    Search,
    SearchNext,
    SearchPrev,
    SelectPage,
    SelectDocument,
    Copy,
    Highlight,
    Ocr,
    ClearSelection,
    Open,
    Save,
    SaveAs,
    Print,
    Help,
    Quit,
}

/// How commands are grouped into sections of the help dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Navigation,
    Zoom,
    Pages,
    Search,
    Selection,
    Application,
}

impl Group {
    /// All groups, in the order shown in the help dialog.
    pub const ALL: [Group; 6] = [
        Group::Navigation,
        Group::Search,
        Group::Zoom,
        Group::Pages,
        Group::Selection,
        Group::Application,
    ];
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::Navigation => "Navigation",
            Group::Zoom => "Zoom",
            Group::Pages => "Pages",
            Group::Search => "Search",
            Group::Selection => "Selection",
            Group::Application => "Application",
        }
    }
}

/// Everything about a command needed to bind it and document it: keyboard
/// handling, the footer, the window actions and the help dialog all read
/// from this.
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

/// The single source of truth for every command: order here is the order
/// shown within a group in the help dialog.
pub const COMMANDS: &[CommandInfo] = &[
    CommandInfo {
        command: Command::NextPage,
        action: "next-page",
        group: Group::Navigation,
        description: "Next page",
        keys: &["Page Down", "Ctrl+F", "Space"],
        footer: None,
    },
    CommandInfo {
        command: Command::PrevPage,
        action: "prev-page",
        group: Group::Navigation,
        description: "Previous page",
        keys: &["Page Up", "Ctrl+B", "Shift+Space"],
        footer: None,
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
        command: Command::ScrollDown,
        action: "scroll-down",
        group: Group::Navigation,
        description: "Scroll down (next page when the page fits)",
        keys: &["↓", "j"],
        footer: None,
    },
    CommandInfo {
        command: Command::ScrollUp,
        action: "scroll-up",
        group: Group::Navigation,
        description: "Scroll up (previous page when the page fits)",
        keys: &["↑", "k"],
        footer: None,
    },
    CommandInfo {
        command: Command::Back,
        action: "back",
        group: Group::Navigation,
        description: "Go back to where a link was followed from",
        keys: &["b", "Alt+←"],
        footer: None,
    },
    CommandInfo {
        command: Command::ScrollLeft,
        action: "scroll-left",
        group: Group::Navigation,
        description: "Scroll left (previous page when the page fits)",
        keys: &["←"],
        footer: None,
    },
    CommandInfo {
        command: Command::ScrollRight,
        action: "scroll-right",
        group: Group::Navigation,
        description: "Scroll right (next page when the page fits)",
        keys: &["→"],
        footer: None,
    },
    CommandInfo {
        command: Command::ToggleSidebar,
        action: "toggle-sidebar",
        group: Group::Navigation,
        description: "Show page thumbnails (↑ ↓ then move between pages)",
        keys: &["m"],
        footer: Some(("m", "Pages")),
    },
    CommandInfo {
        command: Command::Contents,
        action: "contents",
        group: Group::Navigation,
        description: "Show the table of contents, if the document has one",
        keys: &["c"],
        // Shown only for documents with one: see `Footer::set_shown`.
        footer: Some(("c", "Contents")),
    },
    CommandInfo {
        command: Command::Present,
        action: "present",
        group: Group::Navigation,
        description: "Present: full screen, a page at a time; arrow keys, Space or a click turn pages, Esc ends it",
        keys: &["f"],
        footer: None,
    },
    CommandInfo {
        command: Command::ZoomIn,
        action: "zoom-in",
        group: Group::Zoom,
        description: "Zoom in",
        keys: &["+", "=", "Ctrl++"],
        footer: Some(("+,-", "Zoom")),
    },
    CommandInfo {
        command: Command::ZoomOut,
        action: "zoom-out",
        group: Group::Zoom,
        description: "Zoom out",
        keys: &["-", "Ctrl+-"],
        footer: None,
    },
    CommandInfo {
        command: Command::ZoomFit,
        action: "zoom-fit",
        group: Group::Zoom,
        description: "Fit the page to the window",
        keys: &["0", "Ctrl+0"],
        footer: None,
    },
    CommandInfo {
        command: Command::ZoomFitWidth,
        action: "zoom-fit-width",
        group: Group::Zoom,
        description: "Toggle between fitting the page's width and the whole page",
        keys: &["w"],
        footer: None,
    },
    CommandInfo {
        command: Command::TwoPages,
        action: "two-pages",
        group: Group::Zoom,
        description: "Show two pages side by side (1–2, 3–4, …), or one",
        keys: &["2"],
        footer: None,
    },
    CommandInfo {
        command: Command::RotatePageRight,
        action: "rotate-page-right",
        group: Group::Pages,
        description: "Rotate the current page (or the selected thumbnails) 90° clockwise",
        keys: &["r"],
        footer: Some(("l,r", "Rotate")),
    },
    CommandInfo {
        command: Command::RotatePageLeft,
        action: "rotate-page-left",
        group: Group::Pages,
        description: "Rotate the current page (or the selected thumbnails) 90° counter-clockwise",
        keys: &["l"],
        footer: None,
    },
    CommandInfo {
        command: Command::RotateAllRight,
        action: "rotate-all-right",
        group: Group::Pages,
        description: "Rotate all pages 90° clockwise",
        keys: &["R"],
        footer: None,
    },
    CommandInfo {
        command: Command::RotateAllLeft,
        action: "rotate-all-left",
        group: Group::Pages,
        description: "Rotate all pages 90° counter-clockwise",
        keys: &["L"],
        footer: None,
    },
    CommandInfo {
        command: Command::DeletePage,
        action: "delete-page",
        group: Group::Pages,
        description: "Delete the pages selected in the thumbnails (written to the file on save)",
        keys: &["Delete"],
        footer: None,
    },
    CommandInfo {
        command: Command::InsertPages,
        action: "insert-pages",
        group: Group::Pages,
        description: "Insert the pages of another PDF: at the beginning, after the current page (or the selected thumbnails), or at the end",
        keys: &["i", "Insert"],
        footer: None,
    },
    CommandInfo {
        command: Command::Ocr,
        action: "ocr",
        group: Group::Pages,
        description: "Recognize text (OCR) with Tesseract",
        keys: &["t"],
        // Shown only while a page has no text: see `Footer::set_shown`.
        footer: Some(("t", "OCR")),
    },
    CommandInfo {
        command: Command::Redact,
        action: "redact",
        group: Group::Pages,
        description: "Redact: drag once over an area to remove it for good on saving (Esc to cancel)",
        keys: &["x"],
        footer: Some(("x", "Redact")),
    },
    CommandInfo {
        command: Command::Markup,
        action: "markup",
        group: Group::Pages,
        description: "Mark: drag once to mark an area with a colored border, then pick its color (Esc to cancel); click a mark to edit it until saved",
        keys: &["a"],
        footer: Some(("a", "Annotate")),
    },
    CommandInfo {
        command: Command::Sign,
        action: "sign",
        group: Group::Pages,
        description: "Sign: click where your signature goes, or drag the area it fills (drawn once, then kept); until saved, drag it to move it, drag a corner to resize it, click it to recolor, redraw or delete it",
        keys: &["e"],
        footer: Some(("e", "Sign")),
    },
    CommandInfo {
        command: Command::NewSignature,
        action: "new-signature",
        group: Group::Pages,
        description: "Sign with a new signature: draw or load one in place of the one kept, then place it",
        keys: &["E"],
        footer: None,
    },
    CommandInfo {
        command: Command::Undo,
        action: "undo",
        group: Group::Pages,
        description: "Undo the last page deletion, move, insertion, redaction or markup (until saved)",
        keys: &["u", "Ctrl+Z"],
        footer: None,
    },
    CommandInfo {
        command: Command::Search,
        action: "search",
        group: Group::Search,
        description: "Search the document (smart case: capitals make it case-sensitive)",
        keys: &["/"],
        footer: Some(("/", "Search")),
    },
    CommandInfo {
        command: Command::SearchNext,
        action: "search-next",
        group: Group::Search,
        description: "Next match",
        keys: &["n", "Enter in the search field"],
        footer: None,
    },
    CommandInfo {
        command: Command::SearchPrev,
        action: "search-prev",
        group: Group::Search,
        description: "Previous match",
        keys: &["N", "Shift+Enter in the search field"],
        footer: None,
    },
    CommandInfo {
        command: Command::SelectPage,
        action: "select-page",
        group: Group::Selection,
        description: "Select all text on the current page",
        keys: &["v"],
        footer: Some(("v,V", "Select")),
    },
    CommandInfo {
        command: Command::SelectDocument,
        action: "select-document",
        group: Group::Selection,
        description: "Select all text in the document",
        keys: &["V", "Ctrl+A"],
        footer: None,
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
        command: Command::Highlight,
        action: "highlight",
        group: Group::Selection,
        description: "Highlight the selected text in yellow, permanently, on saving",
        keys: &["h"],
        footer: Some(("h", "Highlight")),
    },
    CommandInfo {
        command: Command::ClearSelection,
        action: "clear-selection",
        group: Group::Selection,
        description: "Close search / thumbnails, then clear selection and search highlights",
        keys: &["Esc"],
        footer: Some(("Esc", "Unselect")),
    },
    CommandInfo {
        command: Command::Open,
        action: "open",
        group: Group::Application,
        description: "Open a PDF document or an image",
        keys: &["o", "Ctrl+O"],
        footer: Some(("o", "Open")),
    },
    CommandInfo {
        command: Command::Save,
        action: "save",
        group: Group::Application,
        description: "Save changes (e.g. rotation) into the PDF, if there are any",
        keys: &["s", "Ctrl+S"],
        footer: Some(("s", "Save")),
    },
    CommandInfo {
        command: Command::SaveAs,
        action: "save-as",
        group: Group::Application,
        description: "Save under a new name, optionally encrypted with a password, or pages as PNG or JPEG XL images",
        keys: &["S", "Ctrl+Shift+S"],
        footer: None,
    },
    CommandInfo {
        command: Command::Print,
        action: "print",
        group: Group::Application,
        description: "Print, with the changes not yet saved as they will be saved",
        keys: &["p", "Ctrl+P"],
        footer: None,
    },
    CommandInfo {
        command: Command::Help,
        action: "help",
        group: Group::Application,
        description: "Show help: about, document, shortcuts and mouse",
        keys: &["?"],
        footer: Some(("?", "Help")),
    },
    CommandInfo {
        command: Command::Quit,
        action: "quit",
        group: Group::Application,
        description: "Quit Makula (asks to save unsaved changes)",
        keys: &["q", "Ctrl+Q"],
        footer: Some(("q", "Quit")),
    },
];

/// The `CommandInfo` for `command`.
///
/// # Panics
/// Never, as long as `COMMANDS` lists every `Command` variant (checked by
/// the `table_is_complete_and_unique` test).
pub fn info(command: Command) -> &'static CommandInfo {
    COMMANDS
        .iter()
        .find(|c| c.command == command)
        .expect("every command is listed in COMMANDS")
}

/// The system's own modifier for shortcuts like "Copy" or "Select All":
/// Command on macOS (GTK maps it to `META_MASK`, not `SUPER_MASK`), Control
/// everywhere else.
fn primary_modifier() -> gdk::ModifierType {
    if cfg!(target_os = "macos") {
        gdk::ModifierType::META_MASK
    } else {
        gdk::ModifierType::CONTROL_MASK
    }
}

/// Whether `state` holds the system's primary modifier (see
/// [`primary_modifier`]), for handlers outside [`for_key`] that also treat
/// it specially (e.g. scroll-to-zoom).
pub fn is_primary(state: gdk::ModifierType) -> bool {
    state.contains(primary_modifier())
}

/// A key label as written in `COMMANDS`, translated to how the platform
/// actually shows it: `Ctrl+`/`^` become the Command symbol on macOS, left
/// as they are elsewhere.
pub fn display_key(key: &str) -> Cow<'_, str> {
    if !cfg!(target_os = "macos") {
        return Cow::Borrowed(key);
    }
    Cow::Owned(
        key.replace("Ctrl+Shift+", "⇧⌘")
            .replace("Ctrl+", "⌘")
            .replace("Shift+", "⇧")
            .replace('^', "⌘"),
    )
}

/// Map a key press to a command.
pub fn for_key(key: gdk::Key, state: gdk::ModifierType) -> Option<Command> {
    use Command::*;
    use gdk::Key;

    let primary = primary_modifier();
    let ctrl = state.contains(primary);
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    // Any other modifier (including whichever of Control/Command is *not*
    // this platform's primary one) must not leak into a binding.
    let other_modifiers = gdk::ModifierType::ALT_MASK
        | gdk::ModifierType::SUPER_MASK
        | gdk::ModifierType::CONTROL_MASK
        | gdk::ModifierType::META_MASK;
    // Alt+← goes back, as in web browsers.
    if state & (other_modifiers | primary | gdk::ModifierType::SHIFT_MASK)
        == gdk::ModifierType::ALT_MASK
        && matches!(key, Key::Left | Key::KP_Left)
    {
        return Some(Back);
    }
    if state.intersects(other_modifiers - primary) {
        return None;
    }

    if ctrl {
        return match key.to_lower() {
            Key::f => Some(NextPage),
            Key::b => Some(PrevPage),
            Key::a => Some(SelectDocument),
            Key::c => Some(Copy),
            Key::o => Some(Open),
            Key::s if shift => Some(SaveAs),
            Key::s => Some(Save),
            Key::p => Some(Print),
            Key::q => Some(Quit),
            Key::z if !shift => Some(Undo),
            Key::plus | Key::equal | Key::KP_Add => Some(ZoomIn),
            Key::minus | Key::KP_Subtract => Some(ZoomOut),
            Key::_0 | Key::KP_0 => Some(ZoomFit),
            _ => None,
        };
    }

    match key {
        Key::Page_Down | Key::KP_Page_Down => Some(NextPage),
        Key::Page_Up | Key::KP_Page_Up => Some(PrevPage),
        Key::Down | Key::KP_Down | Key::j => Some(ScrollDown),
        Key::Up | Key::KP_Up | Key::k => Some(ScrollUp),
        Key::Left | Key::KP_Left => Some(ScrollLeft),
        Key::Right | Key::KP_Right => Some(ScrollRight),
        Key::m => Some(ToggleSidebar),
        Key::c => Some(Contents),
        Key::f => Some(Present),
        Key::b => Some(Back),
        Key::slash | Key::KP_Divide => Some(Search),
        Key::n => Some(SearchNext),
        Key::N => Some(SearchPrev),
        Key::r => Some(RotatePageRight),
        Key::l => Some(RotatePageLeft),
        Key::R => Some(RotateAllRight),
        Key::L => Some(RotateAllLeft),
        Key::Delete | Key::KP_Delete => Some(DeletePage),
        Key::i | Key::Insert | Key::KP_Insert => Some(InsertPages),
        Key::x => Some(Redact),
        Key::a => Some(Markup),
        Key::e => Some(Sign),
        Key::E => Some(NewSignature),
        Key::u => Some(Undo),
        Key::plus | Key::equal | Key::KP_Add => Some(ZoomIn),
        Key::minus | Key::KP_Subtract => Some(ZoomOut),
        Key::_0 | Key::KP_0 => Some(ZoomFit),
        Key::w => Some(ZoomFitWidth),
        Key::_2 | Key::KP_2 => Some(TwoPages),
        Key::space if shift => Some(PrevPage),
        Key::space => Some(NextPage),
        Key::Home | Key::KP_Home | Key::g => Some(FirstPage),
        Key::End | Key::KP_End | Key::G => Some(LastPage),
        Key::v => Some(SelectPage),
        Key::V => Some(SelectDocument),
        Key::y => Some(Copy),
        Key::h => Some(Highlight),
        Key::o => Some(Open),
        Key::t => Some(Ocr),
        Key::Escape => Some(ClearSelection),
        Key::s => Some(Save),
        Key::S => Some(SaveAs),
        Key::p => Some(Print),
        Key::question => Some(Help),
        Key::q => Some(Quit),
        _ => None,
    }
}

/// The command for `key` while presenting: only turning pages and
/// ending the presentation, with the keys presentation remotes send too.
pub fn for_presenting_key(key: gdk::Key, state: gdk::ModifierType) -> Option<Command> {
    use Command::*;
    use gdk::Key;
    let modifiers = gdk::ModifierType::CONTROL_MASK
        | gdk::ModifierType::ALT_MASK
        | gdk::ModifierType::SUPER_MASK
        | gdk::ModifierType::META_MASK;
    if state.intersects(modifiers) {
        return None;
    }
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    match key {
        Key::space if shift => Some(PrevPage),
        Key::Right
        | Key::KP_Right
        | Key::Down
        | Key::KP_Down
        | Key::Page_Down
        | Key::KP_Page_Down
        | Key::space
        | Key::Return
        | Key::KP_Enter
        | Key::n
        | Key::j
        | Key::l => Some(NextPage),
        Key::Left
        | Key::KP_Left
        | Key::Up
        | Key::KP_Up
        | Key::Page_Up
        | Key::KP_Page_Up
        | Key::BackSpace
        | Key::p
        | Key::k
        | Key::h => Some(PrevPage),
        Key::Home | Key::KP_Home | Key::g => Some(FirstPage),
        Key::End | Key::KP_End | Key::G => Some(LastPage),
        Key::Escape | Key::f | Key::q => Some(Present),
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
        assert_eq!(for_key(Key::f, primary_modifier()), Some(Command::NextPage));
        assert_eq!(for_key(Key::b, primary_modifier()), Some(Command::PrevPage));
        assert_eq!(for_key(Key::v, none), Some(Command::SelectPage));
        assert_eq!(
            for_key(Key::V, M::SHIFT_MASK),
            Some(Command::SelectDocument)
        );
        assert_eq!(for_key(Key::y, none), Some(Command::Copy));
        assert_eq!(for_key(Key::h, none), Some(Command::Highlight));
        assert_eq!(for_key(Key::Escape, none), Some(Command::ClearSelection));
        assert_eq!(for_key(Key::q, none), Some(Command::Quit));
        assert_eq!(for_key(Key::question, M::SHIFT_MASK), Some(Command::Help));
        assert_eq!(for_key(Key::i, none), Some(Command::InsertPages));
        assert_eq!(for_key(Key::o, none), Some(Command::Open));
        assert_eq!(for_key(Key::t, none), Some(Command::Ocr));
        assert_eq!(for_key(Key::o, primary_modifier()), Some(Command::Open));
        assert_eq!(for_key(Key::s, none), Some(Command::Save));
        assert_eq!(for_key(Key::m, none), Some(Command::ToggleSidebar));
        assert_eq!(for_key(Key::c, none), Some(Command::Contents));
        assert_eq!(for_key(Key::f, none), Some(Command::Present));
        assert_eq!(for_key(Key::F, M::SHIFT_MASK), None);
        let shift = M::SHIFT_MASK;
        for (key, command) in [
            (Key::Right, Command::NextPage),
            (Key::space, Command::NextPage),
            (Key::Page_Down, Command::NextPage),
            (Key::Left, Command::PrevPage),
            (Key::Page_Up, Command::PrevPage),
            (Key::BackSpace, Command::PrevPage),
            (Key::Home, Command::FirstPage),
            (Key::End, Command::LastPage),
            (Key::Escape, Command::Present),
            (Key::f, Command::Present),
        ] {
            assert_eq!(for_presenting_key(key, none), Some(command), "{key:?}");
        }
        assert_eq!(
            for_presenting_key(Key::space, shift),
            Some(Command::PrevPage)
        );
        // Nothing else: no editing while presenting.
        assert_eq!(for_presenting_key(Key::x, none), None);
        assert_eq!(for_presenting_key(Key::Right, M::CONTROL_MASK), None);
        assert_eq!(for_key(Key::slash, none), Some(Command::Search));
        // "/" is Shift+7 on German layouts.
        assert_eq!(for_key(Key::slash, M::SHIFT_MASK), Some(Command::Search));
        assert_eq!(for_key(Key::n, none), Some(Command::SearchNext));
        assert_eq!(for_key(Key::N, M::SHIFT_MASK), Some(Command::SearchPrev));
        assert_eq!(for_key(Key::s, primary_modifier()), Some(Command::Save));
        assert_eq!(for_key(Key::p, none), Some(Command::Print));
        assert_eq!(for_key(Key::p, primary_modifier()), Some(Command::Print));
        // Back after following a link: b, or Alt+← as in browsers.
        assert_eq!(for_key(Key::b, none), Some(Command::Back));
        assert_eq!(for_key(Key::Left, M::ALT_MASK), Some(Command::Back));
        assert_eq!(for_key(Key::Left, none), Some(Command::ScrollLeft));
        assert_eq!(for_key(Key::Left, M::ALT_MASK | M::SHIFT_MASK), None);
        assert_eq!(for_key(Key::Right, M::ALT_MASK), None);
    }

    #[test]
    fn zoom_bindings() {
        let none = M::empty();
        assert_eq!(for_key(Key::plus, none), Some(Command::ZoomIn));
        // "+" is Shift+"=" on US layouts.
        assert_eq!(for_key(Key::plus, M::SHIFT_MASK), Some(Command::ZoomIn));
        assert_eq!(for_key(Key::minus, none), Some(Command::ZoomOut));
        assert_eq!(for_key(Key::KP_Add, none), Some(Command::ZoomIn));
        assert_eq!(for_key(Key::KP_Subtract, none), Some(Command::ZoomOut));
        assert_eq!(for_key(Key::_0, none), Some(Command::ZoomFit));
        assert_eq!(for_key(Key::S, M::SHIFT_MASK), Some(Command::SaveAs));
        assert_eq!(
            for_key(Key::S, M::SHIFT_MASK | primary_modifier()),
            Some(Command::SaveAs)
        );
        assert_eq!(for_key(Key::s, primary_modifier()), Some(Command::Save));
        assert_eq!(for_key(Key::w, none), Some(Command::ZoomFitWidth));
        assert_eq!(for_key(Key::_2, none), Some(Command::TwoPages));
        assert_eq!(
            for_key(Key::minus, primary_modifier()),
            Some(Command::ZoomOut)
        );
    }

    #[test]
    fn rotation_bindings() {
        let none = M::empty();
        assert_eq!(for_key(Key::r, none), Some(Command::RotatePageRight));
        assert_eq!(for_key(Key::l, none), Some(Command::RotatePageLeft));
        assert_eq!(
            for_key(Key::R, M::SHIFT_MASK),
            Some(Command::RotateAllRight)
        );
        assert_eq!(for_key(Key::L, M::SHIFT_MASK), Some(Command::RotateAllLeft));
        assert_eq!(for_key(Key::Right, none), Some(Command::ScrollRight));
        assert_eq!(for_key(Key::Delete, none), Some(Command::DeletePage));
        assert_eq!(for_key(Key::KP_Delete, none), Some(Command::DeletePage));
        assert_eq!(for_key(Key::Insert, none), Some(Command::InsertPages));
        assert_eq!(for_key(Key::x, none), Some(Command::Redact));
        assert_eq!(for_key(Key::a, none), Some(Command::Markup));
        assert_eq!(for_key(Key::e, none), Some(Command::Sign));
        assert_eq!(for_key(Key::E, none), Some(Command::NewSignature));
        assert_eq!(for_key(Key::u, none), Some(Command::Undo));
        assert_eq!(for_key(Key::z, primary_modifier()), Some(Command::Undo));
    }

    #[test]
    fn modifiers_do_not_leak() {
        assert_eq!(for_key(Key::v, M::ALT_MASK), None);
        assert_eq!(for_key(Key::v, M::CONTROL_MASK), None);
        assert_eq!(for_key(Key::v, M::META_MASK), None);
        assert_eq!(
            for_key(Key::F, primary_modifier() | M::SHIFT_MASK),
            Some(Command::NextPage)
        );
    }

    #[test]
    fn only_the_platforms_own_primary_modifier_counts() {
        // Whichever of Ctrl/Cmd is *not* this platform's primary modifier
        // must not act as one, even alone.
        let other = if cfg!(target_os = "macos") {
            M::CONTROL_MASK
        } else {
            M::META_MASK
        };
        assert_eq!(for_key(Key::f, other), None);
        assert_eq!(for_key(Key::v, other), None);
    }

    #[test]
    fn table_is_complete_and_unique() {
        let all = [
            Command::NextPage,
            Command::PrevPage,
            Command::FirstPage,
            Command::LastPage,
            Command::Back,
            Command::ScrollDown,
            Command::ScrollUp,
            Command::ScrollLeft,
            Command::ScrollRight,
            Command::ToggleSidebar,
            Command::Contents,
            Command::Present,
            Command::ZoomIn,
            Command::ZoomOut,
            Command::ZoomFit,
            Command::ZoomFitWidth,
            Command::TwoPages,
            Command::RotatePageRight,
            Command::RotatePageLeft,
            Command::RotateAllRight,
            Command::RotateAllLeft,
            Command::DeletePage,
            Command::InsertPages,
            Command::Redact,
            Command::Markup,
            Command::Sign,
            Command::NewSignature,
            Command::Undo,
            Command::Search,
            Command::SearchNext,
            Command::SearchPrev,
            Command::SelectPage,
            Command::SelectDocument,
            Command::Copy,
            Command::Highlight,
            Command::Ocr,
            Command::ClearSelection,
            Command::Open,
            Command::Save,
            Command::SaveAs,
            Command::Print,
            Command::Help,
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
