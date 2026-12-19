//! The search bar UI: opening/closing it, stepping between matches, and
//! driving `search.rs`'s matching page by page on the background `Worker` in
//! idle time, so a slow page never freezes the window.

use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, glib};

use super::{State, Viewer};
use crate::page::PageRef;
use crate::search::{Match, Search};
use crate::worker::{Pending, Poll};

/// How long one idle slice may wait for search results.
const SLICE: Duration = Duration::from_millis(8);

impl Viewer {
    /// Wire the search entry and bar to start, step through and stop a
    /// search, and to hand the keyboard back to the page when closed.
    pub(super) fn setup_search(&self) {
        let entry = &self.0.search_entry;

        let weak = self.weak();
        entry.connect_search_changed(move |entry| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.start_search(&entry.text());
            }
        });
        let weak = self.weak();
        entry.connect_activate(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(true);
            }
        });
        let weak = self.weak();
        entry.connect_next_match(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(true);
            }
        });
        let weak = self.weak();
        entry.connect_previous_match(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(false);
            }
        });
        let weak = self.weak();
        entry.connect_stop_search(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.close_search_bar();
            }
        });

        // Shift+Enter: previous match.
        let keys = gtk::EventControllerKey::new();
        let weak = self.weak();
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            if enter
                && state.contains(gdk::ModifierType::SHIFT_MASK)
                && let Some(viewer) = Self::upgrade(&weak)
            {
                viewer.search_step(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(keys);

        // Closed with its close button: give the keyboard back to the page.
        let weak = self.weak();
        self.0
            .search_bar
            .connect_search_mode_enabled_notify(move |bar| {
                if !bar.is_search_mode()
                    && let Some(viewer) = Self::upgrade(&weak)
                {
                    viewer.0.canvas.grab_focus();
                    viewer.refresh();
                }
            });
    }

    /// Open the search bar, restoring the previous query if any so Enter
    /// continues from where `n`/`N` left off.
    pub(super) fn open_search_bar(&self) {
        // Show the previous query again, so Enter continues where n/N left off.
        let query = self
            .0
            .state
            .borrow()
            .search
            .as_ref()
            .map(|s| s.query.clone());
        self.0.search_bar.set_search_mode(true);
        if let Some(query) = query {
            self.0.search_entry.set_text(&query);
        }
        self.0.search_entry.grab_focus();
        self.0.search_entry.select_region(0, -1);
        self.refresh();
    }

    /// Close the search bar and give the keyboard back to the page.
    pub(super) fn close_search_bar(&self) {
        self.0.search_bar.set_search_mode(false);
        self.0.canvas.grab_focus();
        self.refresh();
    }

    /// Start (or restart) searching for `query`; an empty query stops.
    fn start_search(&self, query: &str) {
        // GtkSearchBar empties the field when it closes; keep the matches
        // then, so n / N go on working.
        if query.is_empty() && !self.0.search_bar.is_search_mode() {
            return;
        }
        let generation = {
            let mut state = self.0.state.borrow_mut();
            if state.search.as_ref().is_some_and(|s| s.query == query) {
                return;
            }
            state.search_generation += 1;
            state.search = match state.doc.as_ref() {
                Some(doc) if !query.is_empty() => Some(Search::new(
                    query,
                    doc.n_pages() as usize,
                    doc.position() as usize,
                )),
                _ => None,
            };
            state.search.is_some().then_some(state.search_generation)
        };
        self.update_view();
        let Some(generation) = generation else { return };

        // Search page by page on the background worker, collecting results
        // in idle time for at most `SLICE` at once: a page that keeps Poppler
        // busy slows the search down, but never freezes the window.
        let weak = self.weak();
        let mut in_flight: Option<(usize, Pending<Vec<Match>>)> = None;
        glib::idle_add_local(move || {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::ControlFlow::Break;
            };
            let started = Instant::now();
            let mut redraw = false;
            let mut jump = false;
            let done = loop {
                if in_flight.is_none() {
                    let mut state = viewer.0.state.borrow_mut();
                    let State {
                        doc,
                        search,
                        search_generation,
                        ..
                    } = &mut *state;
                    let (Some(doc), Some(search)) = (doc.as_ref(), search.as_mut()) else {
                        break true;
                    };
                    if *search_generation != generation {
                        break true;
                    }
                    let Some(index) = search.next_page() else {
                        break true;
                    };
                    // Search positions are pages as shown; the worker
                    // names pages by file.
                    let page = doc.pages.get(index as i32).unwrap_or(PageRef::own(-1));
                    in_flight = Some((index, doc.background.find(page, &search.query)));
                }
                let (index, pending) = in_flight.take().expect("set above");
                let matches = match pending.poll(SLICE.saturating_sub(started.elapsed())) {
                    Poll::Ready(matches) => matches,
                    Poll::Waiting => {
                        in_flight = Some((index, pending));
                        break false;
                    }
                    Poll::Failed => Vec::new(),
                };
                let mut state = viewer.0.state.borrow_mut();
                let State {
                    doc,
                    search,
                    search_generation,
                    ..
                } = &mut *state;
                let (Some(doc), Some(search)) = (doc.as_ref(), search.as_mut()) else {
                    break true;
                };
                if *search_generation != generation {
                    break true;
                }
                jump |= search.record(index, matches);
                redraw |= index == doc.position() as usize;
                if search.is_done() {
                    break true;
                }
                if started.elapsed() >= SLICE {
                    break false;
                }
            };
            if jump {
                viewer.show_current_match();
            } else {
                viewer.refresh();
                if redraw {
                    viewer.0.canvas.queue_draw();
                }
            }
            if done {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Search again after pages were deleted or brought back: the matches
    /// are counted by page position.
    pub(super) fn restart_search(&self) {
        let query = {
            let mut state = self.0.state.borrow_mut();
            let Some(search) = state.search.take() else {
                return;
            };
            state.search_generation += 1;
            search.query
        };
        self.start_search(&query);
    }

    /// Stop searching and remove the highlights.
    pub(super) fn clear_search(&self) {
        {
            let mut state = self.0.state.borrow_mut();
            state.search = None;
            state.search_generation += 1;
        }
        self.0.search_entry.set_text("");
        self.update_view();
    }

    /// Move to the next or previous match and jump to it.
    pub(super) fn search_step(&self, forward: bool) {
        let moved = {
            let mut state = self.0.state.borrow_mut();
            let current = state.doc.as_ref().map_or(0, |d| d.position() as usize);
            state
                .search
                .as_mut()
                .and_then(|s| s.step(forward, current))
                .is_some()
        };
        if moved {
            self.show_current_match();
        }
    }

    /// Turn to the current match and, on a zoomed page, pan it into view.
    fn show_current_match(&self) {
        let target = {
            let state = self.0.state.borrow();
            state.search.as_ref().and_then(|s| {
                let (page, index) = s.current?;
                let (x1, y1, x2, y2) = *s.matches_on(page).get(index)?.rects.first()?;
                Some((page as i32, (x1.midpoint(x2), y1.midpoint(y2))))
            })
        };
        let Some((page, (cx, cy))) = target else {
            return;
        };
        self.go_to(|_, _| page, 0.0);

        if let Some(layout) = self.layout() {
            let mut state = self.0.state.borrow_mut();
            if let Some(doc) = state.doc.as_ref()
                && (layout.max_pan_x > 0.0 || layout.max_pan_y > 0.0)
            {
                let (w, h) = doc.page.size();
                let (rx, ry) = doc.rotation().apply(cx, cy, w, h);
                let middle = (
                    self.0.canvas.width() as f64 / 2.0,
                    self.0.canvas.height() as f64 / 2.0,
                );
                state.pan = layout.pan_to((rx, ry), middle);
            }
        }
        self.update_view();
    }
}
