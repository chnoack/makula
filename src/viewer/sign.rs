//! Signing: `e` places your signature where you click (or over the area
//! you drag), drawing it first on a pad if you have none yet. A placed
//! signature is a markup with ink (see `crate::markup`), so it is saved,
//! undone and deleted like one; clicking it offers its ink color, a new
//! signature, or deleting it, until the document is saved.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;

use super::Viewer;
use super::tool::Tool;
use crate::markup::Markup;
use crate::signature::{self, INKS, Signature};

/// How near a corner, in logical pixels, grabs it to resize.
const HANDLE: f64 = 10.0;
/// Drags shorter than this, in logical pixels, are clicks.
const CLICK: f64 = 3.0;

/// A placed signature under the pointer: its index in
/// `OpenDocument::markups`, the corner (see `signature::corners`) that
/// resizes it, if the pointer is at one, and the cursor to show.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SignGrab {
    pub index: usize,
    pub corner: Option<usize>,
    pub cursor: &'static str,
}

/// A placed signature being moved or resized: grabbed at the page point
/// `start`, when it covered `rect`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SignEdit {
    pub grab: SignGrab,
    pub start: (f64, f64),
    pub rect: [f64; 4],
}

/// Remember the width of `rect` as the one to place signatures at.
fn state_width(width: &mut Option<f64>, rect: [f64; 4]) {
    *width = Some(rect[2] - rect[0]);
}

impl Viewer {
    /// `e`: get ready to place your signature, or put it away again if it
    /// already is. With none kept yet, draw it first.
    pub(super) fn sign(&self) {
        if self.0.state.borrow().tool == Tool::Sign {
            self.set_tool(Tool::Select);
            return;
        }
        let kept = self.0.state.borrow().signature.clone();
        match kept.or_else(Signature::load) {
            Some(signature) => {
                self.0.state.borrow_mut().signature = Some(signature);
                self.set_tool(Tool::Sign);
            }
            None => self.draw_signature(None),
        }
    }

    /// `E`: draw or load a new signature, in place of the one kept, then
    /// place it. Cancelled, the one kept stays.
    pub(super) fn sign_anew(&self) {
        self.set_tool(Tool::Select);
        self.draw_signature(None);
    }

    /// Open the pad to draw your signature, keeping it for later. Then
    /// place it, or, for `replacing` a signature placed already, put it
    /// there instead.
    fn draw_signature(&self, replacing: Option<usize>) {
        let strokes: Rc<RefCell<signature::Strokes>> = Rc::default();
        let pad = gtk::DrawingArea::builder()
            .content_width(480)
            .content_height(180)
            .css_classes(["card"])
            .cursor(&gdk::Cursor::from_name("crosshair", None).expect("a cursor"))
            .build();
        let drawn = strokes.clone();
        pad.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (f64::from(w), f64::from(h));
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.paint().ok();
            // A line to sign on.
            cr.set_source_rgb(0.75, 0.75, 0.78);
            cr.set_line_width(1.0);
            cr.move_to(24.0, h * 0.75 + 0.5);
            cr.line_to(w - 24.0, h * 0.75 + 0.5);
            cr.stroke().ok();
            let [r, g, b] = INKS[0].1;
            cr.set_source_rgb(r, g, b);
            cr.set_line_width(2.5);
            cr.set_line_cap(gtk::cairo::LineCap::Round);
            cr.set_line_join(gtk::cairo::LineJoin::Round);
            for stroke in drawn.borrow().iter() {
                cr.new_path();
                for segment in signature::path(stroke, |p| p) {
                    match segment {
                        signature::Segment::Move((x, y)) => cr.move_to(x, y),
                        signature::Segment::Line((x, y)) => cr.line_to(x, y),
                        signature::Segment::Curve(a, b, c) => {
                            cr.curve_to(a.0, a.1, b.0, b.1, c.0, c.1)
                        }
                    }
                }
                cr.stroke().ok();
            }
        });

        let use_button = gtk::Button::builder()
            .label("Use")
            .css_classes(["suggested-action"])
            .sensitive(false)
            .build();
        let clear = gtk::Button::with_label("Clear");
        clear.set_sensitive(false);

        // Drawing: with the mouse, a touchpad, a pen or a finger.
        let drag = gtk::GestureDrag::new();
        let (drawing, area) = (strokes.clone(), pad.clone());
        drag.connect_drag_begin(move |_, x, y| {
            drawing.borrow_mut().push(vec![(x, y)]);
            area.queue_draw();
        });
        let (drawing, area) = (strokes.clone(), pad.clone());
        drag.connect_drag_update(move |gesture, dx, dy| {
            let Some((x, y)) = gesture.start_point() else {
                return;
            };
            let point = (x + dx, y + dy);
            if let Some(stroke) = drawing.borrow_mut().last_mut()
                && stroke
                    .last()
                    .is_none_or(|last| (last.0 - point.0).hypot(last.1 - point.1) >= 1.5)
            {
                stroke.push(point);
            }
            area.queue_draw();
        });
        let (buttons, area) = ([use_button.clone(), clear.clone()], pad.clone());
        drag.connect_drag_end(move |_, _, _| {
            buttons.iter().for_each(|b| b.set_sensitive(true));
            area.queue_draw();
        });
        pad.add_controller(drag);

        let (drawing, area, buttons) = (
            strokes.clone(),
            pad.clone(),
            [use_button.clone(), clear.clone()],
        );
        clear.connect_clicked(move |_| {
            drawing.borrow_mut().clear();
            buttons.iter().for_each(|b| b.set_sensitive(false));
            area.queue_draw();
        });

        let header = adw::HeaderBar::builder()
            .show_end_title_buttons(false)
            .show_start_title_buttons(false)
            .build();
        let cancel = gtk::Button::with_label("Cancel");
        header.pack_start(&cancel);
        header.pack_end(&use_button);
        let hint = gtk::Label::builder()
            .label(
                "Sign above the line with the mouse, a touchpad or a pen, or \
                 load a picture of your signature: its paper is left out. \
                 Makula keeps your signature for your next documents.",
            )
            .wrap(true)
            .max_width_chars(50)
            .css_classes(["dim-label"])
            .build();
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&hint);
        let load = gtk::Button::with_label("Load Picture…");
        let buttons = gtk::Box::new(gtk::Orientation::Vertical, 6);
        buttons.set_valign(gtk::Align::Center);
        buttons.set_hexpand(true);
        buttons.set_halign(gtk::Align::End);
        buttons.append(&load);
        buttons.append(&clear);
        row.append(&buttons);
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(6)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        content.append(&pad);
        content.append(&row);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .title("Your Signature")
            .child(&view)
            .build();

        let closing = dialog.downgrade();
        cancel.connect_clicked(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
        });
        let (weak, closing) = (self.weak(), dialog.downgrade());
        use_button.connect_clicked(move |_| {
            if let Some(dialog) = closing.upgrade() {
                dialog.close();
            }
            if let (Some(viewer), Some(signature)) = (
                Self::upgrade(&weak),
                Signature::from_drawing(&strokes.borrow()),
            ) {
                viewer.keep_signature(signature, replacing);
            }
        });
        let (weak, closing) = (self.weak(), dialog.downgrade());
        load.connect_clicked(move |_| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return;
            };
            let closing = closing.clone();
            viewer.choose_picture(
                move |viewer, file| match Signature::from_picture_file(&file) {
                    Ok(signature) => {
                        if let Some(dialog) = closing.upgrade() {
                            dialog.close();
                        }
                        viewer.keep_signature(signature, replacing);
                    }
                    Err(e) => viewer.toast(&format!("No signature taken from the picture: {e}")),
                },
            );
        });
        dialog.present(Some(&self.0.window));
    }

    /// Keep `signature` for later, then place it, or put it in place of
    /// the one placed at `replacing`.
    fn keep_signature(&self, signature: Signature, replacing: Option<usize>) {
        if let Err(e) = signature.store() {
            self.toast(&format!("Your signature could not be kept: {e}"));
        }
        self.0.state.borrow_mut().signature = Some(signature.clone());
        match replacing {
            Some(index) => self.replace_signature(index, &signature),
            None => self.set_tool(Tool::Sign),
        }
    }

    /// Ask for a picture of a signature, then call `then` with it.
    fn choose_picture(&self, then: impl FnOnce(&Self, gtk::gio::File) + 'static) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Pictures"));
        for mime in ["image/png", "image/jpeg", "image/tiff"] {
            filter.add_mime_type(mime);
        }
        for suffix in ["png", "jpg", "jpeg", "tif", "tiff"] {
            filter.add_suffix(suffix);
        }
        let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title("Load a Picture of Your Signature")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let weak = self.weak();
        dialog.open(
            Some(&self.0.window),
            gtk::gio::Cancellable::NONE,
            move |result| {
                if let (Some(viewer), Ok(file)) = (Self::upgrade(&weak), result) {
                    then(&viewer, file);
                }
            },
        );
    }

    /// Start placing the signature at the canvas point `(x, y)`, or, on
    /// one placed already (or another mark), edit that instead.
    pub(super) fn begin_signing(&self, x: f64, y: f64) {
        let Some(point) = self.sign_point(x, y) else {
            return;
        };
        if self.markup_under(x, y).is_some() {
            self.tool_used();
            self.edit_markup_at(x, y);
            return;
        }
        self.0.state.borrow_mut().sign_drag = Some((point, point));
        self.0.canvas.queue_draw();
    }

    /// Extend the area the signature goes into to the canvas point `(x, y)`.
    pub(super) fn update_signing(&self, x: f64, y: f64) {
        let Some(point) = self.sign_point(x, y) else {
            return;
        };
        if let Some((_, end)) = self.0.state.borrow_mut().sign_drag.as_mut() {
            *end = point;
        }
        self.0.canvas.queue_draw();
    }

    /// Place the signature: over the area dragged, or, for a click, at its
    /// usual size around it. Then offer its colors, and put the tool away.
    pub(super) fn end_signing(&self) {
        let (drag, signature) = {
            let state = self.0.state.borrow();
            (state.sign_drag, state.signature.clone())
        };
        self.tool_used();
        let (Some((a, b)), Some(signature)) = (drag, signature) else {
            self.update_view();
            return;
        };
        let index = {
            let mut guard = self.0.state.borrow_mut();
            let state = &mut *guard;
            let width = state.sign_width.unwrap_or(signature::PLACED_WIDTH);
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let rect = signature.placed(a, b, width, doc.page.size());
            // The next one is placed as big.
            state_width(&mut state.sign_width, rect);
            let page = doc.current;
            doc.mark_up(page, Markup::signature(&signature, rect, INKS[0].1))
        };
        self.0.state.borrow_mut().pending_markup = Some(index);
        self.sync_markups();
        self.update_view();
        self.show_signature_popover();
    }

    /// Put `signature` in place of the one placed at `index`: as high, and
    /// centered where it was.
    fn replace_signature(&self, index: usize, signature: &Signature) {
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let Some((_, placed)) = doc.markups.get(index) else {
                return;
            };
            let [x1, y1, x2, y2] = placed.rect;
            let (cx, h) = ((x1 + x2) / 2.0, y2 - y1);
            let w = h * signature.aspect;
            let rect = [cx - w / 2.0, y1, cx + w / 2.0, y2];
            let markup = Markup::signature(signature, rect, placed.color);
            doc.replace_markup(index, markup);
        }
        self.sync_markups();
        self.update_view();
    }

    /// Fill in the signature popover (created in `Viewer::new`): its ink
    /// colors, a new signature, and delete.
    pub(super) fn setup_signature_popover(&self) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        row.set_margin_start(6);
        row.set_margin_end(6);
        for &(name, color) in &INKS {
            let button = gtk::Button::builder().tooltip_text(name).build();
            let swatch = gtk::DrawingArea::builder()
                .content_width(24)
                .content_height(24)
                .build();
            let [r, g, b] = color;
            swatch.set_draw_func(move |_, cr, w, h| {
                cr.set_source_rgb(r, g, b);
                cr.rectangle(0.0, 0.0, f64::from(w), f64::from(h));
                cr.fill().ok();
            });
            button.set_child(Some(&swatch));
            let weak = self.weak();
            button.connect_clicked(move |_| {
                if let Some(viewer) = Self::upgrade(&weak) {
                    let index = viewer.0.state.borrow().pending_markup;
                    if let Some(index) = index
                        && let Some(doc) = viewer.0.state.borrow_mut().doc.as_mut()
                    {
                        doc.recolor_markup(index, color);
                    }
                    viewer.sync_markups();
                    viewer.update_view();
                }
            });
            row.append(&button);
        }
        let redraw = gtk::Button::with_label("New Signature…");
        let weak = self.weak();
        redraw.connect_clicked(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let index = viewer.0.state.borrow().pending_markup;
                viewer.0.signature_popover.popdown();
                viewer.draw_signature(index);
            }
        });
        row.append(&redraw);
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete")
            .build();
        let weak = self.weak();
        delete.connect_clicked(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let index = viewer.0.state.borrow().pending_markup;
                if let Some(index) = index
                    && let Some(doc) = viewer.0.state.borrow_mut().doc.as_mut()
                {
                    doc.delete_markup(index);
                }
                viewer.0.signature_popover.popdown();
                viewer.sync_markups();
                viewer.update_view();
            }
        });
        row.append(&delete);
        self.0.signature_popover.set_child(Some(&row));
        let weak = self.weak();
        self.0.signature_popover.connect_closed(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.sync_markups();
                viewer.0.state.borrow_mut().pending_markup = None;
                viewer.0.canvas.grab_focus();
            }
        });
    }

    /// Show the signature popover by the last pointer position.
    pub(super) fn show_signature_popover(&self) {
        let Some((x, y)) = self.0.state.borrow().pointer else {
            return;
        };
        let popover = &self.0.signature_popover;
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
    }

    /// The signature placed (and not yet saved) under the canvas point
    /// `(x, y)` on the current page, and the corner of it there, if any:
    /// the topmost one.
    pub(super) fn signature_grab(&self, x: f64, y: f64) -> Option<SignGrab> {
        let layout = self.layout()?;
        if self.is_presenting() {
            return None;
        }
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        let (w, h) = doc.page.size();
        let rotation = doc.rotation();
        let on_canvas = |(px, py): (f64, f64)| {
            let (rx, ry) = rotation.apply(px, py, w, h);
            (layout.x + rx * layout.scale, layout.y + ry * layout.scale)
        };
        doc.markups
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, (page, m))| *page == doc.current && m.is_signature())
            .find_map(|(index, (_, markup))| {
                let corners = signature::corners(markup.rect).map(on_canvas);
                let near = |(cx, cy): (f64, f64)| (cx - x).hypot(cy - y) <= HANDLE;
                if let Some(corner) = corners.iter().position(|&c| near(c)) {
                    // Which way the corner points on screen, for the cursor.
                    let opposite = corners[(corner + 2) % 4];
                    let (cx, cy) = corners[corner];
                    let falling = (cx - opposite.0) * (cy - opposite.1) > 0.0;
                    return Some(SignGrab {
                        index,
                        corner: Some(corner),
                        cursor: if falling {
                            "nwse-resize"
                        } else {
                            "nesw-resize"
                        },
                    });
                }
                let xs = corners.map(|c| c.0);
                let ys = corners.map(|c| c.1);
                let inside = (xs.iter().copied().fold(f64::MAX, f64::min)
                    ..=xs.iter().copied().fold(f64::MIN, f64::max))
                    .contains(&x)
                    && (ys.iter().copied().fold(f64::MAX, f64::min)
                        ..=ys.iter().copied().fold(f64::MIN, f64::max))
                        .contains(&y);
                inside.then_some(SignGrab {
                    index,
                    corner: None,
                    cursor: "move",
                })
            })
    }

    /// Start moving (or, by a corner, resizing) the signature under the
    /// canvas point `(x, y)`. Returns whether there is one.
    pub(super) fn begin_sign_edit(&self, x: f64, y: f64) -> bool {
        let Some(grab) = self.signature_grab(x, y) else {
            return false;
        };
        let Some(start) = self.sign_point(x, y) else {
            return false;
        };
        let mut state = self.0.state.borrow_mut();
        let Some(rect) = state
            .doc
            .as_ref()
            .and_then(|doc| doc.markups.get(grab.index))
            .map(|(_, m)| m.rect)
        else {
            return false;
        };
        state.sign_edit = Some(SignEdit { grab, start, rect });
        true
    }

    /// Whether a signature is being moved or resized.
    pub(super) fn editing_signature(&self) -> bool {
        self.0.state.borrow().sign_edit.is_some()
    }

    /// Move or resize the signature being dragged, to the canvas point
    /// `(x, y)`.
    pub(super) fn update_sign_edit(&self, x: f64, y: f64) {
        let Some(point) = self.sign_point(x, y) else {
            return;
        };
        {
            let mut state = self.0.state.borrow_mut();
            let Some(edit) = state.sign_edit else {
                return;
            };
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let size = doc.page.size();
            let rect = match edit.grab.corner {
                Some(corner) => signature::resized(edit.rect, corner, point, size),
                None => {
                    let by = (point.0 - edit.start.0, point.1 - edit.start.1);
                    signature::moved(edit.rect, by, size)
                }
            };
            if let Some((_, markup)) = doc.markups.get_mut(edit.grab.index) {
                markup.rect = rect;
            }
        }
        self.0.canvas.queue_draw();
    }

    /// Done moving or resizing; a drag of `offset` too short to be one is
    /// a click, which opens the signature's popover instead.
    pub(super) fn end_sign_edit(&self, offset: (f64, f64)) {
        let Some(edit) = self.0.state.borrow_mut().sign_edit.take() else {
            return;
        };
        if offset.0.hypot(offset.1) < CLICK {
            if let Some(doc) = self.0.state.borrow_mut().doc.as_mut()
                && let Some((_, markup)) = doc.markups.get_mut(edit.grab.index)
            {
                markup.rect = edit.rect;
            }
            self.update_view();
            self.edit_markup(edit.grab.index);
            return;
        }
        {
            let mut state = self.0.state.borrow_mut();
            let rect = state
                .doc
                .as_ref()
                .and_then(|doc| doc.markups.get(edit.grab.index))
                .map(|(_, m)| m.rect);
            if let Some(rect) = rect {
                state_width(&mut state.sign_width, rect);
            }
        }
        self.sync_markups();
        self.update_view();
    }

    /// Canvas position → page point, kept on the page.
    fn sign_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let layout = self.layout()?;
        let (px, py) = self.page_point(layout, x, y)?;
        let (w, h) = self.0.state.borrow().doc.as_ref()?.page.size();
        Some((px.clamp(0.0, w), py.clamp(0.0, h)))
    }
}
