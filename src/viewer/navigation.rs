//! Page turns, scrolling, zoom and rotation, plus the page-list edits
//! (delete, move, insert, undo) driven from the thumbnail sidebar and the
//! "Insert Pages" dialog. Input handlers in `mod.rs`/`canvas.rs` call into
//! here; the actual state lives in `OpenDocument` (`document.rs`) and in
//! the viewer's shared `state` (zoom, pan), which `draw.rs` then renders.

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use super::Viewer;
use super::document::OpenDocument;
use crate::commands;
use crate::layout::{self, Zoom};
use crate::page::PageRef;
use crate::selection::Selection;

/// Minimum time between two page turns caused by scrolling.
const SCROLL_COOLDOWN_US: i64 = 250_000;
/// Logical pixels per scroll-wheel notch when panning.
const WHEEL_SCROLL_STEP: f64 = 60.0;
/// Pan value meaning "as far as possible" (clamped by the layout).
const PAN_END: f64 = 1e9;

impl Viewer {
    pub(super) fn current_page(&self) -> Option<i32> {
        self.0.state.borrow().doc.as_ref().map(|d| d.position())
    }

    /// In two-page view, make the page at canvas point `(x, y)` the
    /// current one, if it is the facing page: what is done there then
    /// applies to it. The view stays as it is.
    pub(super) fn focus_page_at(&self, x: f64, y: f64) {
        let Some((_, Some(facing))) = self.layouts() else {
            return;
        };
        if !facing.layout.contains(x, y) {
            return;
        }
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            if !doc.show(facing.page_ref) {
                return;
            }
            state.selection = crate::selection::Selection::None;
        }
        self.update_view();
    }

    /// Show two pages side by side, or one again, from the top.
    pub(super) fn toggle_two_pages(&self) {
        {
            let mut state = self.0.state.borrow_mut();
            state.two_pages = !state.two_pages;
            state.pan = (0.0, 0.0);
        }
        self.update_view();
    }

    /// Turn to the next or previous page, or pair of pages in two-page
    /// view, scrolled vertically to `pan_y`.
    pub(super) fn turn(&self, forward: bool, pan_y: f64) {
        let two_pages = self.0.state.borrow().two_pages;
        let step = if two_pages { 2 } else { 1 };
        self.go_to(
            |current, n| {
                let first = super::first_shown(current, two_pages);
                let target = if forward { first + step } else { first - step };
                // Not past either end: stay.
                if (0..n).contains(&target) {
                    target
                } else {
                    current
                }
            },
            pan_y,
        );
    }

    /// Turn to the page `target(current, n_pages)`, scrolled vertically to
    /// `pan_y` (0 = top, `PAN_END` = bottom).
    pub(super) fn go_to(&self, target: impl FnOnce(i32, i32) -> i32, pan_y: f64) {
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let current = doc.position();
            let n_pages = doc.n_pages();
            let index = target(current, n_pages).clamp(0, n_pages - 1);
            if index == current {
                return;
            }
            if !doc.show_position(index) {
                return;
            }
            state.drag = None;
            state.pan.1 = pan_y;
        }
        self.update_view();
    }

    /// Scroll by `(dx, dy)` logical pixels. Returns whether anything moved.
    fn pan_by(&self, dx: f64, dy: f64) -> bool {
        let Some(layout) = self.layout() else {
            return false;
        };
        // Rounded like the layout rounds it, so "nothing moved" is exact.
        let pan = (
            (layout.pan_x + dx).clamp(0.0, layout.max_pan_x).round(),
            (layout.pan_y + dy).clamp(0.0, layout.max_pan_y).round(),
        );
        if pan == (layout.pan_x, layout.pan_y) {
            return false;
        }
        self.0.state.borrow_mut().pan = pan;
        self.0.canvas.queue_draw();
        true
    }

    /// Arrow keys: scroll a zoomed page, turning the page at its ends.
    pub(super) fn scroll_vertically(&self, dy: f64) {
        let Some(layout) = self.layout() else { return };
        if layout.max_pan_y > 0.0 && self.pan_by(0.0, dy) {
            return;
        }
        if dy > 0.0 {
            self.turn(true, 0.0);
        } else {
            let pan_y = if layout.max_pan_y > 0.0 { PAN_END } else { 0.0 };
            self.turn(false, pan_y);
        }
    }

    /// Scroll a zoomed, horizontally-overflowing page, turning the page at
    /// its ends (there is no horizontal pan target, so always to the top).
    pub(super) fn scroll_horizontally(&self, dx: f64) {
        let Some(layout) = self.layout() else { return };
        if layout.max_pan_x > 0.0 {
            self.pan_by(dx, 0.0);
        } else if dx > 0.0 {
            self.turn(true, 0.0);
        } else {
            self.turn(false, 0.0);
        }
    }

    /// Change the zoom, keeping the page point under `anchor` (default: the
    /// canvas centre) in place. `crisp` renders at the new scale right away
    /// instead of after a short delay (used for single steps, not gestures).
    pub(super) fn zoom_to(&self, zoom: Zoom, anchor: Option<(f64, f64)>, crisp: bool) {
        let Some(layout) = self.layout() else { return };
        let zoom = match zoom {
            Zoom::Fit => Zoom::Fit,
            Zoom::FitWidth => Zoom::FitWidth,
            Zoom::Scale(scale) => Zoom::Scale(layout::clamp_scale(scale)),
        };
        let (ax, ay) = anchor.unwrap_or((
            self.0.canvas.width() as f64 / 2.0,
            self.0.canvas.height() as f64 / 2.0,
        ));
        {
            let mut state = self.0.state.borrow_mut();
            if state.zoom == zoom {
                return;
            }
            state.pan = match zoom {
                // Fitted views start at the top of the page.
                Zoom::Fit | Zoom::FitWidth => (0.0, 0.0),
                Zoom::Scale(scale) => layout.pan_for_zoom(ax, ay, scale),
            };
            state.zoom = zoom;
        }
        self.0.force_render.set(crisp);
        self.update_view();
    }

    /// Positions of the pages commands like delete and rotate work on: the
    /// pages selected in the thumbnails while they are open, otherwise the
    /// current page.
    pub(super) fn chosen_pages(&self) -> Vec<i32> {
        let selected = if self.shows_thumbnails() {
            self.0.sidebar.selected()
        } else {
            Vec::new()
        };
        if selected.is_empty() {
            self.current_page().into_iter().collect()
        } else {
            selected.into_iter().map(|p| p as i32).collect()
        }
    }

    /// Rotate the chosen pages (or every page) by 90°.
    pub(super) fn rotate(&self, all_pages: bool, clockwise: bool) {
        let chosen = self.chosen_pages();
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let pages: Vec<PageRef> = if all_pages {
                doc.pages.as_slice().to_vec()
            } else {
                chosen.iter().filter_map(|&p| doc.pages.get(p)).collect()
            };
            for page in pages {
                doc.turn(page, clockwise);
            }
            state.pan = (0.0, 0.0);
        }
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_rotations(&doc.rotations);
        }
        self.0.force_render.set(true);
        self.update_view();
    }

    /// Delete the chosen pages (those selected in the thumbnails). Like
    /// rotations, this is an unsaved change until the document is saved.
    pub(super) fn delete_pages(&self) {
        let chosen = self.chosen_pages();
        let deleted = self.edit_pages(|doc| {
            let pages: Vec<PageRef> = chosen.iter().filter_map(|&p| doc.pages.get(p)).collect();
            doc.delete(&chosen).then_some(pages)
        });
        let Some(deleted) = deleted else {
            return;
        };
        {
            let mut state = self.0.state.borrow_mut();
            let on_page = match state.selection {
                Selection::Area { page, .. } | Selection::Page(page) => deleted.contains(&page),
                Selection::None | Selection::Document => false,
            };
            if on_page {
                state.selection = Selection::None;
            }
        }
        self.update_view();

        let title = match chosen.as_slice() {
            [position] => format!("Page {} deleted", position + 1),
            _ => format!("{} pages deleted", chosen.len()),
        };
        let toast = adw::Toast::builder()
            .title(title)
            .button_label("_Undo")
            .action_name("win.undo")
            .timeout(5)
            .build();
        self.0.toasts.add_toast(toast);
    }

    /// Move the pages at `positions` into the gap before `gap` (thumbnail
    /// drag and drop), and keep them selected.
    pub(super) fn move_pages(&self, positions: &[i32], gap: i32) {
        // Not while saving: the saved file replaces the document.
        if self.0.saving.get() {
            self.toast("Pages cannot be moved while saving");
            return;
        }
        if let Some(start) = self.edit_pages(|doc| doc.move_pages(positions, gap)) {
            self.0
                .sidebar
                .select_range(start as u32, positions.len() as u32);
            self.update_view();
        }
    }

    /// Insert the pages of `document`, opened from `source`, after the
    /// chosen pages, and select them.
    pub(super) fn insert_pages(&self, source: crate::save::Import, document: poppler::Document) {
        let chosen = self.chosen_pages();
        let Some(n_pages) = self
            .0
            .state
            .borrow()
            .doc
            .as_ref()
            .map(OpenDocument::n_pages)
        else {
            return;
        };
        let n = document.n_pages();
        let after = match chosen[..] {
            [page] => format!("After page {}", page + 1),
            _ => "After the selected pages".to_owned(),
        };
        let pages = match n {
            1 => "its page".to_owned(),
            n => format!("its {n} pages"),
        };
        // The places, in their order in the document; in a document of one
        // page, after it is the end: no need to ask.
        let mut places = vec![(Place::Start, "At the beginning".to_owned())];
        if n_pages > 1 {
            places.push((Place::After, after));
        }
        places.push((Place::End, "At the end".to_owned()));
        let default = if n_pages > 1 {
            Place::After
        } else {
            Place::End
        };

        // A list to choose from, not a button each: the dialog would stack
        // buttons in reverse order when they don't fit side by side.
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let chosen_place = std::rc::Rc::new(std::cell::Cell::new(default));
        let mut group: Option<gtk::CheckButton> = None;
        for (place, label) in places {
            let check = gtk::CheckButton::builder()
                .active(place == default)
                .valign(gtk::Align::Center)
                .build();
            check.set_group(group.as_ref());
            group.get_or_insert_with(|| check.clone());
            let chosen_place = chosen_place.clone();
            check.connect_toggled(move |check| {
                if check.is_active() {
                    chosen_place.set(place);
                }
            });
            let row = adw::ActionRow::builder()
                .title(label)
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            list.append(&row);
        }

        let dialog = adw::AlertDialog::builder()
            .heading(format!("Insert “{}”", source.name))
            .body(format!("Where in this document should {pages} go?"))
            .extra_child(&list)
            .close_response("cancel")
            .default_response("insert")
            .build();
        dialog.add_responses(&[("cancel", "_Cancel"), ("insert", "_Insert")]);
        dialog.set_response_appearance("insert", adw::ResponseAppearance::Suggested);
        let weak = self.weak();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if response != "insert" {
                    return;
                }
                if let Some(viewer) = Self::upgrade(&weak) {
                    let gap = chosen_place.get().gap(&chosen, n_pages);
                    viewer.insert_pages_at(source, document, gap);
                }
            },
        );
    }

    /// Insert the pages of `document`, read from `source`, at `gap` (the
    /// position they start at).
    fn insert_pages_at(&self, source: crate::save::Import, document: poppler::Document, gap: i32) {
        // Not while saving: the saved file replaces the document.
        if self.0.saving.get() {
            self.toast("Pages cannot be inserted while saving");
            return;
        }
        let n = document.n_pages();
        let sidebar = &self.0.sidebar;
        let inserted = self.edit_pages(|doc| {
            let start = doc.insert(source, document.clone(), gap)?;
            // Numbered like `doc.imports`; known before its pages are shown.
            sidebar.add_file(document);
            Some(start)
        });
        let Some(start) = inserted else {
            return;
        };
        self.0.sidebar.select_range(start as u32, n as u32);
        self.update_view();

        let title = match n {
            1 => "1 page inserted".to_owned(),
            n => format!("{n} pages inserted"),
        };
        let toast = adw::Toast::builder()
            .title(title)
            .button_label("_Undo")
            .action_name("win.undo")
            .timeout(5)
            .build();
        self.0.toasts.add_toast(toast);
    }

    /// Undo the last page deletion, move or insertion.
    pub(super) fn undo(&self) {
        if self.edit_pages(|doc| doc.undo().then_some(())).is_some() {
            self.0.markup_popover.popdown();
            self.0.signature_popover.popdown();
            // A field filled in there may be as it was again.
            if let Some(page) = self.0.state.borrow().doc.as_ref().map(|d| d.current) {
                self.0.fields.replace(None);
                self.0.rendered.borrow_mut().retain(|r| r.index != page);
                self.0.sidebar.redraw(page);
            }
            self.sync_redactions();
            self.sync_highlights();
            self.sync_markups();
            self.update_view();
        }
    }

    /// Change which pages are shown, or their order, with `change`; then
    /// update the thumbnails and the search (it counts pages by position).
    fn edit_pages<T>(&self, change: impl FnOnce(&mut OpenDocument) -> Option<T>) -> Option<T> {
        let (result, pages) = {
            let mut state = self.0.state.borrow_mut();
            let doc = state.doc.as_mut()?;
            let result = change(doc)?;
            let pages = doc.pages.as_slice().to_vec();
            state.drag = None;
            state.pan = (0.0, 0.0);
            (result, pages)
        };
        self.0.sidebar.set_pages(&pages);
        self.restart_search();
        Some(result)
    }

    pub(super) fn zoom_step(&self, zoom_in: bool, anchor: Option<(f64, f64)>) {
        if let Some(layout) = self.layout() {
            let scale = layout::step(layout.scale, zoom_in);
            self.zoom_to(Zoom::Scale(scale), anchor, true);
        }
    }

    /// Scroll-event handler: the primary modifier (Ctrl, or Cmd on macOS)
    /// zooms (anchored at the pointer); otherwise
    /// a zoomed page pans and only turns the page once panning hits the
    /// edge, while a fitted page turns right away. A wheel's discrete
    /// notches turn pages immediately; a touchpad's continuous swipes are
    /// accumulated so a real swipe is needed, with a cooldown so one swipe
    /// cannot turn more than one page.
    pub(super) fn on_scroll(
        &self,
        controller: &gtk::EventControllerScroll,
        dx: f64,
        dy: f64,
    ) -> glib::Propagation {
        let Some(layout) = self.layout() else {
            return glib::Propagation::Proceed;
        };
        let wheel = controller.unit() == gdk::ScrollUnit::Wheel;
        let modifiers = controller.current_event_state();

        if commands::is_primary(modifiers) {
            let factor = if wheel {
                1.1_f64.powf(-dy)
            } else {
                (1.0 - dy * 0.01).max(0.1)
            };
            let anchor = self.0.state.borrow().pointer;
            self.zoom_to(Zoom::Scale(layout.scale * factor), anchor, wheel);
            return glib::Propagation::Stop;
        }

        let (dx, dy) = if wheel && modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            (dy, dx)
        } else {
            (dx, dy)
        };
        let zoomed = layout.max_pan_x > 0.0 || layout.max_pan_y > 0.0;
        if zoomed {
            let step = if wheel { WHEEL_SCROLL_STEP } else { 1.0 };
            // A touchpad stops at the page edge; a wheel keeps going and
            // turns the page, like in a single-page reader.
            if self.pan_by(dx * step, dy * step) || !wheel {
                return glib::Propagation::Stop;
            }
        }

        // Page turns, with an accumulator so touchpads need a real swipe.
        let now = glib::monotonic_time();
        let turn = {
            let mut state = self.0.state.borrow_mut();
            state.scroll_acc += if wheel { dy } else { dy / 40.0 };
            if now - state.last_scroll_us < SCROLL_COOLDOWN_US {
                state.scroll_acc = 0.0;
                0
            } else if state.scroll_acc.abs() >= 1.0 {
                let turn = state.scroll_acc.signum() as i32;
                state.scroll_acc = 0.0;
                state.last_scroll_us = now;
                turn
            } else {
                0
            }
        };
        match turn {
            1 => self.turn(true, 0.0),
            -1 => {
                let pan_y = if layout.max_pan_y > 0.0 { PAN_END } else { 0.0 };
                self.turn(false, pan_y)
            }
            _ => {}
        }
        glib::Propagation::Stop
    }
}

/// Where inserted pages go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Start,
    /// After the last of the chosen pages (the selected thumbnails, or the
    /// current page).
    After,
    End,
}

impl Place {
    /// The position the inserted pages start at, in a document of `n_pages`
    /// with `chosen` pages.
    fn gap(self, chosen: &[i32], n_pages: i32) -> i32 {
        match self {
            Place::Start => 0,
            Place::After => chosen.iter().max().map_or(n_pages, |p| p + 1),
            Place::End => n_pages,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Place;

    #[test]
    fn inserted_pages_go_where_chosen() {
        assert_eq!(Place::Start.gap(&[4], 10), 0);
        assert_eq!(Place::End.gap(&[4], 10), 10);
        assert_eq!(Place::After.gap(&[4], 10), 5);
        // After the last of several selected pages.
        assert_eq!(Place::After.gap(&[2, 7, 3], 10), 8);
        // After the last page: at the end.
        assert_eq!(Place::After.gap(&[9], 10), 10);
        assert_eq!(Place::After.gap(&[], 10), 10);
    }
}
