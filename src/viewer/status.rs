//! What the footer's status and the search bar's label say.

use super::{OpenDocument, State, tool};
use crate::search::Search;

/// How far `search` has got: the match shown, of how many found.
pub(super) fn search_status(s: &Search) -> String {
    let more = if s.is_done() && !s.is_truncated() {
        ""
    } else {
        "+"
    };
    match (s.position(), s.total()) {
        (_, 0) if s.is_done() => "No matches".to_owned(),
        (_, 0) => "Searching…".to_owned(),
        (Some(pos), total) => format!("{pos} of {total}{more}"),
        (None, total) => format!("{total}{more} matches"),
    }
}

/// The status of `doc` in `state`: the tool armed, the search, what is
/// waiting to be saved, or the selection. `search_status` is
/// `search_status`'s, for the search in progress.
pub(super) fn status(state: &State, doc: &OpenDocument, search_status: Option<String>) -> String {
    let pending = doc.on_shown_pages(&doc.redactions);
    let pending_highlights = doc.on_shown_pages(&doc.highlights);
    let pending_markups = doc.on_shown_pages(&doc.markups);
    match (search_status, &state.search) {
        _ if state.tool == tool::Tool::Redact => {
            "Redact: drag once over what to remove when saving · Esc to cancel".to_owned()
        }
        _ if state.tool == tool::Tool::Markup => {
            "Mark: drag once to mark an area · Esc to cancel".to_owned()
        }
        _ if state.tool == tool::Tool::Sign => {
            "Sign: click where your signature goes, or drag the area it fills · Esc to cancel"
                .to_owned()
        }
        (Some(found), Some(search)) if state.selection.is_none() => {
            format!("“{}”: {found}", search.query)
        }
        _ if state.selection.is_none() && pending > 0 => match pending {
            1 => "1 area to redact when saving".to_owned(),
            n => format!("{n} areas to redact when saving"),
        },
        _ if state.selection.is_none() && pending_highlights > 0 => match pending_highlights {
            1 => "1 highlight to save".to_owned(),
            n => format!("{n} highlights to save"),
        },
        _ if state.selection.is_none() && pending_markups > 0 => match pending_markups {
            1 => "1 mark to save".to_owned(),
            n => format!("{n} marks to save"),
        },
        _ => state.selection.describe(doc.pages.as_slice()),
    }
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::super::{OpenDocument, document};
    use super::*;
    use crate::markup::{DEFAULT_COLOR, Markup};
    use crate::page::PageRef;

    fn opened(name: &str) -> State {
        let path = document::insert_tests::pdf(name, &["one", "two"]);
        let doc = OpenDocument::load(&gio::File::for_path(&path), None)
            .ok()
            .unwrap();
        State {
            doc: Some(doc),
            ..State::default()
        }
    }

    #[test]
    fn the_tool_armed_comes_first_then_what_waits_to_be_saved() {
        let mut state = opened("status-marks");
        let doc = state.doc.as_mut().unwrap();
        for _ in 0..2 {
            doc.mark_up(
                PageRef::own(0),
                Markup::new((0.0, 0.0), (10.0, 10.0), DEFAULT_COLOR),
            );
        }
        let says = |state: &State| status(state, state.doc.as_ref().unwrap(), None);
        assert_eq!(says(&state), "2 marks to save");
        state.tool = tool::Tool::Sign;
        assert!(says(&state).starts_with("Sign: click where"));
        state.tool = tool::Tool::Select;
        // One gone again.
        state.doc.as_mut().unwrap().markups.truncate(1);
        assert_eq!(says(&state), "1 mark to save");
    }
}
