//! Mouse input on the page: text selection, context menu, scrolling, pinch.

use super::tool::{self, Release, Tool};
use adw::prelude::*;
use gtk::{gdk, glib};

use super::Viewer;
use crate::layout::{PageLayout, Zoom};
use crate::selection::{Granularity, Selection};

/// Recognises multi-clicks (for word/line selection) from click timing and
/// distance, using the desktop's double-click settings.
#[derive(Default)]
pub(super) struct ClickTracker {
    pub(super) count: u32,
    pub(super) time_us: i64,
    pub(super) x: f64,
    pub(super) y: f64,
}

impl ClickTracker {
    /// Register a press and return how many presses form the current
    /// multi-click (1 = single, 2 = double, 3 = triple, …).
    fn press(&mut self, x: f64, y: f64) -> u32 {
        let settings = gtk::Settings::default();
        let max_time_us =
            settings.as_ref().map_or(400, |s| s.gtk_double_click_time()) as i64 * 1000;
        let max_dist = settings
            .as_ref()
            .map_or(5, |s| s.gtk_double_click_distance()) as f64;
        let now = glib::monotonic_time();
        let close = (x - self.x).hypot(y - self.y) <= max_dist;
        self.count = if close && now - self.time_us <= max_time_us {
            self.count + 1
        } else {
            1
        };
        self.time_us = now;
        self.x = x;
        self.y = y;
        self.count
    }
}

/// An in-progress text-selection drag.
pub(super) struct Drag {
    /// Where the drag started, in unrotated page points.
    pub(super) anchor: (f64, f64),
    /// Character, word or line, set by how many clicks started the drag.
    pub(super) granularity: Granularity,
}

impl Viewer {
    /// Wire every input controller on the canvas: the draw callback, resize,
    /// drag (text selection or, in redact mode, drawing a redaction),
    /// right-click menu, scroll/zoom, pinch-zoom, and the pointer cursor.
    pub(super) fn setup_canvas(&self) {
        let canvas = &self.0.canvas;

        let weak = self.weak();
        canvas.set_draw_func(move |_, cr, width, height| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.draw(cr, width as f64, height as f64);
            }
        });

        // The zoom percentage depends on the canvas size.
        let weak = self.weak();
        canvas.connect_resize(move |_, _, _| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.refresh();
            }
        });

        // Text selection by dragging, with double/triple click for words/lines.
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let weak = self.weak();
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.canvas.grab_focus();
                viewer.focus_page_at(x, y);
                let tool = {
                    let mut state = viewer.0.state.borrow_mut();
                    state.pressed_with = state.tool;
                    state.tool
                };
                match tool {
                    Tool::Redact => viewer.begin_redaction(x, y),
                    Tool::Markup => viewer.begin_markup(x, y),
                    Tool::Sign => viewer.begin_signing(x, y),
                    // A signature placed is moved, or resized by a corner.
                    Tool::Select if viewer.begin_sign_edit(x, y) => {}
                    Tool::Select => viewer.begin_selection(x, y),
                }
            }
        });
        let weak = self.weak();
        drag.connect_drag_update(move |gesture, dx, dy| {
            if let (Some(viewer), Some((x, y))) = (Self::upgrade(&weak), gesture.start_point()) {
                let tool = viewer.0.state.borrow().pressed_with;
                match tool {
                    Tool::Select if viewer.editing_signature() => {
                        viewer.update_sign_edit(x + dx, y + dy)
                    }
                    Tool::Redact => viewer.update_redaction(x + dx, y + dy),
                    Tool::Markup => viewer.update_markup(x + dx, y + dy),
                    Tool::Sign => viewer.update_signing(x + dx, y + dy),
                    Tool::Select => viewer.update_selection(x + dx, y + dy),
                }
            }
        });
        let weak = self.weak();
        drag.connect_drag_end(move |gesture, dx, dy| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let tool = viewer.0.state.borrow().pressed_with;
                if viewer.editing_signature() {
                    viewer.end_sign_edit((dx, dy));
                    return;
                }
                match tool::release(tool, (dx, dy)) {
                    Release::Redaction => viewer.end_redaction(),
                    Release::Markup => viewer.end_markup(),
                    Release::Signature => viewer.end_signing(),
                    Release::Selection { edit } => {
                        viewer.end_selection();
                        // A click on a markup not yet saved opens it to
                        // edit; otherwise a click on a link follows it.
                        if edit
                            && let Some((x, y)) = gesture.start_point()
                            && !viewer.edit_markup_at(x, y)
                            && !viewer.fill_field_at(x, y)
                        {
                            // Presenting, a click elsewhere turns the page.
                            if !viewer.follow_link_at(x, y) && viewer.is_presenting() {
                                viewer.turn(true, 0.0);
                            }
                        }
                    }
                }
            }
        });
        canvas.add_controller(drag);

        // Context menu.
        let right_click = gtk::GestureClick::new();
        right_click.set_button(gdk::BUTTON_SECONDARY);
        let weak = self.weak();
        right_click.connect_pressed(move |_, _, x, y| {
            if let Some(viewer) = Self::upgrade(&weak)
                && viewer.0.state.borrow().doc.is_some()
            {
                // Its commands act on the page clicked.
                viewer.focus_page_at(x, y);
                let menu = &viewer.0.context_menu;
                menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                menu.popup();
            }
        });
        canvas.add_controller(right_click);

        // Scroll: pan a zoomed page, otherwise turn pages; the primary
        // modifier (Ctrl, or Cmd on macOS) plus scroll zooms.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let weak = self.weak();
        scroll.connect_scroll_begin(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.state.borrow_mut().scroll_acc = 0.0;
            }
        });
        let weak = self.weak();
        scroll.connect_scroll(move |controller, dx, dy| match Self::upgrade(&weak) {
            Some(viewer) => viewer.on_scroll(controller, dx, dy),
            None => glib::Propagation::Proceed,
        });
        canvas.add_controller(scroll);

        // Touchpad pinch zoom.
        let pinch = gtk::GestureZoom::new();
        let weak = self.weak();
        pinch.connect_begin(move |_, _| {
            if let Some(viewer) = Self::upgrade(&weak)
                && let Some(layout) = viewer.layout()
            {
                viewer.0.state.borrow_mut().pinch_start = layout.scale;
            }
        });
        let weak = self.weak();
        pinch.connect_scale_changed(move |gesture, delta| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let start = viewer.0.state.borrow().pinch_start;
                let anchor = gesture.bounding_box_center();
                viewer.zoom_to(Zoom::Scale(start * delta), anchor, false);
            }
        });
        canvas.add_controller(pinch);

        // I-beam cursor over the page, cross-hair when redacting, a hand
        // over a mark or a link; a link's tooltip says where it leads.
        let motion = gtk::EventControllerMotion::new();
        let weak = self.weak();
        motion.connect_motion(move |_, x, y| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.state.borrow_mut().pointer = Some((x, y));
                let over_page = viewer.layouts().is_some_and(|(l, facing)| {
                    l.contains(x, y) || facing.is_some_and(|f| f.layout.contains(x, y))
                });
                let drawing = viewer.0.state.borrow().tool.draws();
                // The signature follows the pointer, to show where it goes.
                if viewer.0.state.borrow().tool == Tool::Sign {
                    viewer.0.canvas.queue_draw();
                }
                let grab = (!drawing && !viewer.editing_signature())
                    .then(|| viewer.signature_grab(x, y))
                    .flatten();
                let hover = grab.map(|g| g.index);
                if viewer.0.state.borrow().sign_hover != hover && !viewer.editing_signature() {
                    viewer.0.state.borrow_mut().sign_hover = hover;
                    viewer.0.canvas.queue_draw();
                }
                let over_markup = !drawing && over_page && viewer.markup_under(x, y).is_some();
                let field = (!drawing && !over_markup)
                    .then(|| viewer.field_under(x, y))
                    .flatten()
                    .map(|(_, field)| Self::field_hint(&field));
                let link = (!drawing && !over_markup && field.is_none())
                    .then(|| viewer.link_under(x, y))
                    .flatten();
                let tooltip = match &field {
                    Some((_, label)) => label.clone(),
                    None => link.as_ref().map(|link| viewer.describe_link(link)),
                };
                if viewer.0.canvas.tooltip_text().map(|t| t.to_string()) != tooltip {
                    viewer.0.canvas.set_tooltip_text(tooltip.as_deref());
                }
                viewer
                    .0
                    .canvas
                    .set_cursor_from_name(Some(match (over_page, drawing) {
                        _ if viewer.is_presenting() && link.is_none() => "default",
                        _ if viewer.editing_signature() => "grabbing",
                        _ if grab.is_some() => grab.map_or("default", |g| g.cursor),
                        _ if field.is_some() => field.as_ref().map_or("default", |f| f.0),
                        (true, true) => "crosshair",
                        _ if over_markup || link.is_some() => "pointer",
                        (true, false) => "text",
                        (false, _) => "default",
                    }));
                if viewer.is_presenting() {
                    viewer.hide_pointer_soon();
                }
            }
        });
        // A signature's frame goes when the pointer does.
        let weak = self.weak();
        motion.connect_leave(move |_| {
            if let Some(viewer) = Self::upgrade(&weak)
                && viewer.0.state.borrow_mut().sign_hover.take().is_some()
            {
                viewer.0.canvas.queue_draw();
            }
        });
        canvas.add_controller(motion);
    }

    /// Replace the selection and redraw, unless it is unchanged or there is
    /// no document to select in.
    pub(super) fn set_selection(&self, selection: Selection) {
        {
            let mut state = self.0.state.borrow_mut();
            if state.doc.is_none() || state.selection == selection {
                return;
            }
            state.selection = selection;
        }
        self.update_view();
    }

    /// The text under the current selection, if any and if it covers text.
    fn selected_text(&self) -> Option<String> {
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        state
            .selection
            .text(|page| doc.poppler_page(page), doc.pages.as_slice())
    }

    /// Copy the selected text to the clipboard, or toast why there is none.
    pub(super) fn copy(&self) {
        let (has_selection, text) = {
            let has = !self.0.state.borrow().selection.is_none();
            (has, if has { self.selected_text() } else { None })
        };
        match text {
            Some(text) => {
                self.0.window.clipboard().set_text(&text);
                let chars = text.chars().count();
                self.toast(&format!(
                    "Copied {chars} character{}",
                    if chars == 1 { "" } else { "s" }
                ));
            }
            None if has_selection => self.toast("The selection contains no text"),
            None => self.toast("Nothing selected"),
        }
    }

    /// Widget position → unrotated page point.
    pub(super) fn page_point(&self, layout: PageLayout, x: f64, y: f64) -> Option<(f64, f64)> {
        let state = self.0.state.borrow();
        Some(state.doc.as_ref()?.to_page(layout.to_page(x, y)))
    }

    /// The point of the current page at the canvas point `(x, y)`, kept on
    /// the page: where a drawing tool's drag is.
    pub(super) fn clamped_page_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let layout = self.layout()?;
        let (px, py) = self.page_point(layout, x, y)?;
        let (w, h) = self.0.state.borrow().doc.as_ref()?.page.size();
        Some((px.clamp(0.0, w), py.clamp(0.0, h)))
    }

    /// Start tracking a drag at the widget position `(x, y)`: a plain click
    /// clears the selection, a multi-click starts selecting by word or line.
    fn begin_selection(&self, x: f64, y: f64) {
        let Some(layout) = self.layout() else { return };
        let Some(anchor) = self.page_point(layout, x, y) else {
            return;
        };
        let selection = {
            let mut state = self.0.state.borrow_mut();
            let Some(page) = state.doc.as_ref().map(|d| d.current) else {
                return;
            };
            let clicks = state.clicks.press(x, y);
            let granularity = Granularity::from_clicks(clicks);
            state.drag = Some(Drag {
                anchor,
                granularity,
            });
            if clicks > 1 && layout.contains(x, y) {
                Selection::Area {
                    page,
                    x1: anchor.0,
                    y1: anchor.1,
                    x2: anchor.0,
                    y2: anchor.1,
                    granularity,
                }
            } else {
                Selection::None
            }
        };
        self.set_selection(selection);
    }

    /// Extend the in-progress selection to the current drag point.
    fn update_selection(&self, x: f64, y: f64) {
        let Some(layout) = self.layout() else { return };
        let Some((x2, y2)) = self.page_point(layout, x, y) else {
            return;
        };
        let selection = {
            let state = self.0.state.borrow();
            let (Some(doc), Some(drag)) = (state.doc.as_ref(), state.drag.as_ref()) else {
                return;
            };
            Selection::Area {
                page: doc.current,
                x1: drag.anchor.0,
                y1: drag.anchor.1,
                x2,
                y2,
                granularity: drag.granularity,
            }
        };
        self.set_selection(selection);
    }

    /// Finish the drag and publish the selected text for middle-click paste.
    fn end_selection(&self) {
        self.0.state.borrow_mut().drag = None;
        // X11/Wayland convention: a mouse selection goes to the primary
        // selection, ready for middle-click paste.
        if let Some(text) = self.selected_text() {
            self.0.window.primary_clipboard().set_text(&text);
        }
    }
}
