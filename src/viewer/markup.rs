//! Markup mode: dragging rectangles on the canvas to mark areas with a
//! colored border and a faint, transparent fill, for good, not just in the
//! viewer. This only handles the UI side — recording the areas on
//! `OpenDocument`, the popover offering a color once one is drawn, and
//! drawing them (the actual painting is in `draw.rs`). What ends up in the
//! saved PDF is built later, on save, in `crate::markup`.

use adw::prelude::*;
use gtk::gdk;

use super::Viewer;
use crate::markup::{DEFAULT_COLOR, Markup, PALETTE};
use crate::selection::Selection;

/// Smaller drags, in points, are taken as clicks and dropped.
const MIN_SIZE: f64 = 2.0;
/// Side of a color swatch button, in logical pixels.
const SWATCH_SIZE: i32 = 24;

impl Viewer {
    /// Fill in the popover (created and parented in `Viewer::new`,
    /// alongside the context menu): a row of color swatches above a text
    /// view, always present (so it reliably takes keyboard focus — see the
    /// comment on `connect_map` below) rather than a child revealed inside
    /// an already-open popover. Picking a color just recolors and hands
    /// focus back to the text view, so typing continues; the markup is
    /// only finalized once the popover actually closes, on Esc or a click
    /// outside it (both handled by the popover itself).
    pub(super) fn setup_markup_popover(&self) {
        let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        swatches.set_margin_top(6);
        swatches.set_margin_bottom(6);
        swatches.set_margin_start(6);
        swatches.set_margin_end(6);

        let text_view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::Word)
            .width_request(160)
            .height_request(72)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();

        for &(name, color) in &PALETTE {
            let button = gtk::Button::builder().tooltip_text(name).build();
            let swatch = gtk::DrawingArea::builder()
                .content_width(SWATCH_SIZE)
                .content_height(SWATCH_SIZE)
                .build();
            let [r, g, b] = color;
            swatch.set_draw_func(move |_, cr, w, h| {
                cr.set_source_rgb(r, g, b);
                cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
                cr.fill().ok();
            });
            button.set_child(Some(&swatch));
            let weak = self.weak();
            let view = text_view.clone();
            button.connect_clicked(move |_| {
                if let Some(viewer) = Self::upgrade(&weak) {
                    viewer.choose_markup_color(color);
                    view.grab_focus();
                }
            });
            swatches.append(&button);
        }

        // `map` fires every time the popover (and so this always-visible
        // child) is shown, which is the reliable point to grab focus — a
        // widget invisible when a popover is *first* shown has been seen
        // to never take keyboard focus afterwards on this backend, even on
        // a direct click, which is why the text view's own visibility
        // never changes; only the whole popover's does.
        text_view.connect_map(|view| {
            view.grab_focus();
        });
        let weak = self.weak();
        text_view.buffer().connect_changed(move |buffer| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let text = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .to_string();
                viewer.update_markup_text(text);
            }
        });

        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        container.append(&swatches);
        container.append(&text_view);
        self.0.markup_popover.set_child(Some(&container));

        let weak = self.weak();
        let view = text_view;
        self.0.markup_popover.connect_closed(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.sync_markups();
                viewer.0.state.borrow_mut().pending_markup = None;
            }
            view.buffer().set_text("");
        });
    }

    /// Set the text of the markup the popover is offering, as the user
    /// types it, and redraw; the sidebar only picks it up once the popover
    /// closes (see `setup_markup_popover`), so typing stays cheap.
    fn update_markup_text(&self, text: String) {
        let index = self.0.state.borrow().pending_markup;
        if let Some(index) = index
            && let Some(doc) = self.0.state.borrow_mut().doc.as_mut()
        {
            doc.set_markup_text(index, text);
        }
        self.0.canvas.queue_draw();
    }

    /// Whether the markup popover is open (so Esc and shortcuts leave it
    /// alone instead of being intercepted globally).
    pub(super) fn markup_popover_visible(&self) -> bool {
        self.0.markup_popover.is_visible()
    }

    /// Turn markup mode on or off.
    pub(super) fn set_marking_up(&self, on: bool) {
        {
            let mut state = self.0.state.borrow_mut();
            if state.doc.is_none() {
                return;
            }
            state.marking_up = on;
            state.markup_drag = None;
            if on {
                state.selection = Selection::None;
                state.drag = None;
                state.redacting = false;
                state.redact_drag = None;
            }
        }
        if !on {
            self.0.markup_popover.popdown();
        }
        self.0
            .canvas
            .set_cursor_from_name(Some(if on { "crosshair" } else { "default" }));
        self.update_view();
    }

    /// Start dragging a markup rectangle at the canvas point `(x, y)`
    /// (ignored if it is off the page).
    pub(super) fn begin_markup(&self, x: f64, y: f64) {
        let Some(point) = self.markup_point(x, y) else {
            return;
        };
        self.0.state.borrow_mut().markup_drag = Some((point, point));
        self.0.canvas.queue_draw();
    }

    /// Extend the in-progress drag to the canvas point `(x, y)`.
    pub(super) fn update_markup(&self, x: f64, y: f64) {
        let Some(point) = self.markup_point(x, y) else {
            return;
        };
        if let Some((_, end)) = self.0.state.borrow_mut().markup_drag.as_mut() {
            *end = point;
        }
        self.0.canvas.queue_draw();
    }

    /// Add the rectangle dragged, in the default color, then offer a choice
    /// of color in a popover next to it.
    pub(super) fn end_markup(&self) {
        let Some((a, b)) = self.0.state.borrow_mut().markup_drag.take() else {
            return;
        };
        let markup = Markup::new(a, b, DEFAULT_COLOR);
        if markup.width() < MIN_SIZE || markup.height() < MIN_SIZE {
            self.update_view();
            return;
        }
        let index = {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let page = doc.current;
            doc.mark_up(page, markup)
        };
        self.0.state.borrow_mut().pending_markup = Some(index);
        self.sync_markups();
        self.update_view();
        self.show_markup_popover();
    }

    /// Recolor the markup the popover is offered for; the popover stays
    /// open (its caller returns focus to the text view) until Esc or a
    /// click outside it finalizes and closes it.
    fn choose_markup_color(&self, color: [f64; 3]) {
        let index = self.0.state.borrow().pending_markup;
        if let Some(index) = index
            && let Some(doc) = self.0.state.borrow_mut().doc.as_mut()
        {
            doc.recolor_markup(index, color);
        }
        self.sync_markups();
        self.update_view();
    }

    /// Show the color popover next to the last pointer position (where the
    /// drag that just finished let go of the mouse button).
    fn show_markup_popover(&self) {
        let Some(rect) = self.popover_anchor() else {
            return;
        };
        self.0.markup_popover.set_pointing_to(Some(&rect));
        self.0.markup_popover.popup();
    }

    /// The rectangle, at the last pointer position, the markup popover
    /// points to.
    fn popover_anchor(&self) -> Option<gdk::Rectangle> {
        let (x, y) = self.0.state.borrow().pointer?;
        Some(gdk::Rectangle::new(x as i32, y as i32, 1, 1))
    }

    /// Show the markups in the thumbnails.
    pub(super) fn sync_markups(&self) {
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_markups(&doc.markups);
        }
    }

    /// Canvas position → page point, kept on the page.
    fn markup_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let layout = self.layout()?;
        let (px, py) = self.page_point(layout, x, y)?;
        let (w, h) = self.0.state.borrow().doc.as_ref()?.page.size();
        Some((px.clamp(0.0, w), py.clamp(0.0, h)))
    }
}
