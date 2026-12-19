//! What a drag on the canvas does, and how that changes: selecting text,
//! or drawing one redaction or one markup. Kept apart from the widgets so
//! the rules can be tested without a display.

/// What dragging on the page does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Tool {
    /// Select text; a click on a markup not yet saved edits it.
    #[default]
    Select,
    /// Draw one redaction (`x`).
    Redact,
    /// Draw one markup, or click one to edit it (`a`).
    Markup,
    /// Place your signature with a click, or over an area dragged (`e`).
    Sign,
}

impl Tool {
    /// The tool after pressing the key of `tool`: it is armed for one
    /// drag, or, if it already was, put away again.
    pub(super) fn pressed(self, tool: Tool) -> Tool {
        if self == tool { Tool::Select } else { tool }
    }

    /// The tool after Esc: back to selecting, if anything was armed.
    /// `None` if nothing was, so Esc can close or clear something else.
    pub(super) fn cancelled(self) -> Option<Tool> {
        (self != Tool::Select).then_some(Tool::Select)
    }

    /// The tool once its one drag (or click) is done: drawing tools are
    /// one-shot.
    pub(super) fn used(self) -> Tool {
        Tool::Select
    }

    /// Whether dragging draws a rectangle rather than selecting text.
    pub(super) fn draws(self) -> bool {
        self != Tool::Select
    }
}

/// Moves shorter than this, in logical pixels, between press and release
/// are clicks, not drags.
pub(super) const CLICK_SLOP: f64 = 3.0;

/// What letting go of the mouse button finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Release {
    Redaction,
    Markup,
    Signature,
    /// A text selection; and, if `edit` is set, a click that opens the
    /// markup under it to edit.
    Selection {
        edit: bool,
    },
}

/// What a press with `tool` armed (the tool when the button went down,
/// not when it came up: a click can put a tool away on press) finishes on
/// release, `offset` (logical pixels) away.
pub(super) fn release(tool: Tool, offset: (f64, f64)) -> Release {
    match tool {
        Tool::Redact => Release::Redaction,
        Tool::Markup => Release::Markup,
        Tool::Sign => Release::Signature,
        Tool::Select => Release::Selection {
            edit: offset.0.hypot(offset.1) < CLICK_SLOP,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_tools_are_armed_for_one_shot_and_cancelled() {
        // Pressing x or a arms a tool; pressing it again puts it away.
        let redact = Tool::Select.pressed(Tool::Redact);
        assert_eq!(redact, Tool::Redact);
        assert!(redact.draws());
        assert_eq!(redact.pressed(Tool::Redact), Tool::Select);
        // The other key switches over: never both at once.
        assert_eq!(redact.pressed(Tool::Markup), Tool::Markup);
        assert_eq!(Tool::Markup.pressed(Tool::Redact), Tool::Redact);
        // One drag, and it is done.
        assert_eq!(Tool::Redact.used(), Tool::Select);
        assert_eq!(Tool::Markup.used(), Tool::Select);
        assert_eq!(Tool::Markup.pressed(Tool::Sign), Tool::Sign);
        assert!(Tool::Sign.draws());
        assert_eq!(Tool::Sign.used(), Tool::Select);
        assert_eq!(Tool::Sign.cancelled(), Some(Tool::Select));
        // Esc puts an armed tool away, and leaves itself free otherwise.
        assert_eq!(Tool::Markup.cancelled(), Some(Tool::Select));
        assert_eq!(Tool::Redact.cancelled(), Some(Tool::Select));
        assert_eq!(Tool::Select.cancelled(), None);
        assert!(!Tool::Select.draws());
        assert_eq!(Tool::default(), Tool::Select);
    }

    #[test]
    fn a_click_edits_a_markup_and_a_drag_selects() {
        // Without a tool: a click (or a jitter) edits, a drag selects.
        assert_eq!(
            release(Tool::Select, (0.0, 0.0)),
            Release::Selection { edit: true }
        );
        assert_eq!(
            release(Tool::Select, (2.0, 2.0)),
            Release::Selection { edit: true }
        );
        assert_eq!(
            release(Tool::Select, (3.0, 0.0)),
            Release::Selection { edit: false }
        );
        assert_eq!(
            release(Tool::Select, (0.0, -40.0)),
            Release::Selection { edit: false }
        );
        // With one, whatever the distance, it draws: what it finishes
        // follows the tool armed on press.
        for offset in [(0.0, 0.0), (50.0, 20.0)] {
            assert_eq!(release(Tool::Redact, offset), Release::Redaction);
            assert_eq!(release(Tool::Markup, offset), Release::Markup);
            assert_eq!(release(Tool::Sign, offset), Release::Signature);
        }
    }
}
