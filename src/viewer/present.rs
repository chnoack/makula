//! Presentation mode: the page alone, fitted to the full screen on black,
//! turned with keys or clicks. Ending it brings the view back as it was.

use std::time::Duration;

use adw::prelude::*;
use gtk::glib;

use super::Viewer;
use crate::layout::Zoom;

/// How long the pointer stays visible after it last moved.
const POINTER_SHOWN: Duration = Duration::from_secs(2);

/// The view before presenting, to come back to.
pub(super) struct Before {
    pub(super) zoom: Zoom,
    pan: (f64, f64),
    sidebar: bool,
    fullscreen: bool,
}

impl Viewer {
    pub(super) fn is_presenting(&self) -> bool {
        self.0.presenting.borrow().is_some()
    }

    /// Start presenting, or end it.
    pub(super) fn toggle_presenting(&self) {
        if self.is_presenting() {
            self.end_presenting();
        } else {
            self.start_presenting();
        }
    }

    fn start_presenting(&self) {
        {
            let mut state = self.0.state.borrow_mut();
            if state.doc.is_none() {
                return;
            }
            self.0.presenting.replace(Some(Before {
                zoom: state.zoom,
                pan: state.pan,
                sidebar: self.0.split.shows_sidebar(),
                fullscreen: self.0.window.is_fullscreen(),
            }));
            state.zoom = Zoom::Fit;
            state.pan = (0.0, 0.0);
            state.drag = None;
        }
        self.0.search_bar.set_search_mode(false);
        self.0.split.set_show_sidebar(false);
        self.0.toolbar.set_reveal_top_bars(false);
        self.0.toolbar.set_reveal_bottom_bars(false);
        self.0.canvas.add_css_class("makula-presenting");
        self.0.window.fullscreen();
        self.0.canvas.grab_focus();
        self.hide_pointer_soon();
        self.update_view();
    }

    fn end_presenting(&self) {
        let Some(before) = self.0.presenting.take() else {
            return;
        };
        {
            let mut state = self.0.state.borrow_mut();
            state.zoom = before.zoom;
            state.pan = before.pan;
        }
        self.0.toolbar.set_reveal_top_bars(true);
        self.0.toolbar.set_reveal_bottom_bars(true);
        self.0.split.set_show_sidebar(before.sidebar);
        self.0.canvas.remove_css_class("makula-presenting");
        self.0.canvas.set_cursor_from_name(Some("default"));
        if !before.fullscreen {
            self.0.window.unfullscreen();
        }
        self.update_view();
    }

    /// The window left full screen some other way (the desktop's own
    /// shortcut, say): the presentation ends with it.
    pub(super) fn fullscreen_changed(&self) {
        if self.is_presenting() && !self.0.window.is_fullscreen() {
            self.end_presenting();
        }
    }

    /// While presenting, the pointer shows when moved and hides again
    /// after a while.
    pub(super) fn hide_pointer_soon(&self) {
        let generation = self.0.pointer_moves.get().wrapping_add(1);
        self.0.pointer_moves.set(generation);
        let weak = self.weak();
        glib::timeout_add_local_once(POINTER_SHOWN, move || {
            if let Some(viewer) = Self::upgrade(&weak)
                && viewer.is_presenting()
                && viewer.0.pointer_moves.get() == generation
            {
                viewer.0.canvas.set_cursor_from_name(Some("none"));
            }
        });
    }
}
