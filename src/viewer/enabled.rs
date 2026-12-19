//! Which commands can run: for their actions, buttons and footer entries,
//! worked out from the state and the widgets alone, so it can be tested
//! without a display.

use super::{State, first_shown};
use crate::commands::Command;
use crate::layout::{self, Zoom};

/// What enabling commands depends on besides `State`: the widgets.
#[derive(Debug, Clone, Copy)]
pub(super) struct Situation {
    /// The zoom scale.
    pub(super) scale: f64,
    /// A file is being written (or text recognized).
    pub(super) saving: bool,
    pub(super) sidebar: bool,
    /// Pages chosen: selected in the thumbnails, or else the current one.
    pub(super) chosen_pages: usize,
    pub(super) search_bar: bool,
}

/// Whether `command` can run in `state` and `situation`: also whether its
/// action, button and footer entry are enabled.
pub(super) fn enabled(command: Command, state: &State, situation: &Situation) -> bool {
    let Some(doc) = state.doc.as_ref() else {
        return matches!(command, Command::Open | Command::Help | Command::Quit);
    };
    // In two-page view, the first page of the pair shown.
    let index = first_shown(doc.position(), state.two_pages);
    let has_matches = state.search.as_ref().is_some_and(|s| s.total() > 0);
    match command {
        Command::PrevPage | Command::FirstPage => index > 0,
        Command::NextPage | Command::LastPage => {
            index + if state.two_pages { 2 } else { 1 } < doc.n_pages()
        }
        Command::Back => !doc.back.is_empty(),
        Command::Contents => doc.has_outline,
        Command::Present | Command::TwoPages => true,
        // Only for pages selected in the thumbnails, and never all.
        Command::DeletePage => {
            situation.sidebar
                && (situation.chosen_pages as i32) < doc.n_pages()
                && !situation.saving
        }
        Command::Undo => doc.can_undo() && !situation.saving,
        Command::Ocr => !situation.saving,
        Command::ZoomIn => situation.scale < layout::MAX_SCALE,
        Command::ZoomOut => situation.scale > layout::MIN_SCALE,
        Command::ZoomFit => state.zoom != Zoom::Fit,
        Command::Copy | Command::Highlight => !state.selection.is_none(),
        // Esc has something to close or clear.
        Command::ClearSelection => {
            !state.selection.is_none()
                || state.tool.draws()
                || situation.sidebar
                || situation.search_bar
                || state.search.is_some()
        }
        Command::SearchNext | Command::SearchPrev => has_matches,
        // Not while a file is being written: the result replaces the
        // document, and the file must not change underneath.
        Command::Open
        | Command::InsertPages
        | Command::Redact
        | Command::Markup
        | Command::Sign
        | Command::NewSignature
        | Command::Save
        | Command::SaveAs
        | Command::Print
        | Command::RotatePageRight
        | Command::RotatePageLeft
        | Command::RotateAllRight
        | Command::RotateAllLeft => !situation.saving,
        Command::ScrollDown
        | Command::ScrollUp
        | Command::ScrollLeft
        | Command::ScrollRight
        | Command::ToggleSidebar
        | Command::ZoomFitWidth
        | Command::Search
        | Command::SelectPage
        | Command::SelectDocument
        | Command::Help
        | Command::Quit => true,
    }
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::super::{OpenDocument, document, first_shown, tool};
    use super::*;
    use crate::commands::COMMANDS;
    use crate::search::{Match, Search};
    use crate::selection::Selection;

    const IDLE: Situation = Situation {
        scale: 1.0,
        saving: false,
        sidebar: false,
        chosen_pages: 1,
        search_bar: false,
    };

    /// A document of a page per text, in a file `name` of its own.
    fn opened(name: &str, texts: &[&str]) -> State {
        let path = document::insert_tests::pdf(name, texts);
        let doc = OpenDocument::load(&gio::File::for_path(&path), None)
            .ok()
            .unwrap();
        doc.settle();
        State {
            doc: Some(doc),
            ..State::default()
        }
    }

    /// The commands enabled in `state` and `situation`.
    fn on(state: &State, situation: Situation) -> Vec<Command> {
        COMMANDS
            .iter()
            .map(|info| info.command)
            .filter(|&c| enabled(c, state, &situation))
            .collect()
    }

    #[test]
    fn without_a_document_only_open_help_and_quit() {
        let state = State::default();
        let enabled = on(&state, IDLE);
        assert_eq!(enabled.len(), 3, "{enabled:?}");
        for command in [Command::Open, Command::Help, Command::Quit] {
            assert!(enabled.contains(&command), "{command:?}");
        }
    }

    #[test]
    fn two_pages_turn_by_pairs() {
        assert_eq!(first_shown(0, true), 0);
        assert_eq!(first_shown(1, true), 0);
        assert_eq!(first_shown(4, true), 4);
        assert_eq!(first_shown(5, false), 5);

        let mut state = opened("enabled-two-pages", &["one", "two", "three"]);
        state.two_pages = true;
        // Pages 1–2: on to page 3, alone.
        assert!(enabled(Command::NextPage, &state, &IDLE));
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        // The second page of the pair is no further on.
        state.doc.as_mut().unwrap().show_position(1);
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        assert!(enabled(Command::NextPage, &state, &IDLE));
        // Page 3: the last, alone.
        state.doc.as_mut().unwrap().show_position(2);
        assert!(!enabled(Command::NextPage, &state, &IDLE));
        assert!(enabled(Command::PrevPage, &state, &IDLE));
        assert!(state.doc.as_ref().unwrap().facing().is_none());
        // Page 2 faces page 1, on its left.
        state.doc.as_mut().unwrap().show_position(1);
        let (page, _, on_left) = state.doc.as_ref().unwrap().facing().unwrap();
        assert_eq!(Some(page), state.doc.as_ref().unwrap().pages.get(0));
        assert!(on_left);
    }

    #[test]
    fn nothing_changes_the_document_while_saving() {
        let state = opened("enabled-saving", &["one", "two", "three"]);
        let saving = Situation {
            saving: true,
            sidebar: true,
            ..IDLE
        };
        for command in [
            Command::Open,
            Command::InsertPages,
            Command::Redact,
            Command::Markup,
            Command::Sign,
            Command::NewSignature,
            Command::Save,
            Command::SaveAs,
            Command::Print,
            Command::RotatePageRight,
            Command::RotatePageLeft,
            Command::RotateAllRight,
            Command::RotateAllLeft,
            Command::DeletePage,
            Command::Undo,
            Command::Ocr,
        ] {
            assert!(
                !enabled(command, &state, &saving),
                "{command:?} while saving"
            );
        }
        // Reading goes on.
        for command in [
            Command::NextPage,
            Command::Search,
            Command::ZoomIn,
            Command::Help,
        ] {
            assert!(
                enabled(command, &state, &saving),
                "{command:?} while saving"
            );
        }
        // Idle, editing can start.
        for command in [
            Command::Save,
            Command::Ocr,
            Command::Redact,
            Command::RotateAllLeft,
        ] {
            assert!(enabled(command, &state, &IDLE), "{command:?}");
        }
    }

    #[test]
    fn what_needs_something_to_act_on() {
        let mut state = opened("enabled-rules", &["one", "two", "three"]);
        // A table of contents only where the document has one.
        assert!(!enabled(Command::Contents, &state, &IDLE));
        state.doc.as_mut().unwrap().has_outline = true;
        assert!(enabled(Command::Contents, &state, &IDLE));
        state.doc.as_mut().unwrap().has_outline = false;

        // Back only once a link was followed.
        assert!(!enabled(Command::Back, &state, &IDLE));
        let page = state.doc.as_ref().unwrap().current;
        state.doc.as_mut().unwrap().back.push((page, 0.0));
        assert!(enabled(Command::Back, &state, &IDLE));
        state.doc.as_mut().unwrap().back.clear();

        // Page turns stop at the ends.
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        assert!(!enabled(Command::FirstPage, &state, &IDLE));
        assert!(enabled(Command::NextPage, &state, &IDLE));
        state.doc.as_mut().unwrap().show_position(2);
        assert!(!enabled(Command::NextPage, &state, &IDLE));
        assert!(!enabled(Command::LastPage, &state, &IDLE));
        assert!(enabled(Command::PrevPage, &state, &IDLE));

        // Deleting: only with the thumbnails open, and never every page.
        assert!(!enabled(Command::DeletePage, &state, &IDLE));
        let sidebar = |chosen_pages| Situation {
            sidebar: true,
            chosen_pages,
            ..IDLE
        };
        assert!(enabled(Command::DeletePage, &state, &sidebar(2)));
        assert!(!enabled(Command::DeletePage, &state, &sidebar(3)));

        // Undo once there is a change.
        assert!(!enabled(Command::Undo, &state, &IDLE));
        assert!(state.doc.as_mut().unwrap().delete(&[0]));
        assert!(enabled(Command::Undo, &state, &IDLE));

        // Zoom stops at its limits; fitting again needs a zoom.
        let at = |scale| Situation { scale, ..IDLE };
        assert!(!enabled(Command::ZoomIn, &state, &at(layout::MAX_SCALE)));
        assert!(!enabled(Command::ZoomOut, &state, &at(layout::MIN_SCALE)));
        assert!(
            enabled(Command::ZoomIn, &state, &IDLE) && enabled(Command::ZoomOut, &state, &IDLE)
        );
        assert!(!enabled(Command::ZoomFit, &state, &IDLE));
        state.zoom = Zoom::Scale(2.0);
        assert!(enabled(Command::ZoomFit, &state, &IDLE));

        // Copying and highlighting need a selection; Esc something to close.
        assert!(!enabled(Command::Copy, &state, &IDLE));
        assert!(!enabled(Command::Highlight, &state, &IDLE));
        assert!(!enabled(Command::ClearSelection, &state, &IDLE));
        state.selection = Selection::Document;
        assert!(
            enabled(Command::Copy, &state, &IDLE) && enabled(Command::Highlight, &state, &IDLE)
        );
        assert!(enabled(Command::ClearSelection, &state, &IDLE));
        state.selection = Selection::None;
        state.tool = tool::Tool::Redact;
        assert!(
            enabled(Command::ClearSelection, &state, &IDLE),
            "Esc disarms a tool"
        );
        state.tool = tool::Tool::Select;
        let bar = Situation {
            search_bar: true,
            ..IDLE
        };
        assert!(
            enabled(Command::ClearSelection, &state, &bar),
            "Esc closes the search"
        );

        // Jumping between matches needs some.
        assert!(!enabled(Command::SearchNext, &state, &IDLE));
        let mut search = Search::new("one", 3, 0);
        search.record(0, Vec::new());
        state.search = Some(search);
        assert!(!enabled(Command::SearchNext, &state, &IDLE), "no matches");
        assert!(
            enabled(Command::ClearSelection, &state, &IDLE),
            "Esc clears the search"
        );
        let mut search = Search::new("one", 3, 0);
        search.record(0, vec![Match { rects: Vec::new() }]);
        state.search = Some(search);
        assert!(
            enabled(Command::SearchNext, &state, &IDLE)
                && enabled(Command::SearchPrev, &state, &IDLE)
        );
    }
}
