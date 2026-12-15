//! The thumbnail sidebar ("miniature view"), like the one in macOS Preview.
//!
//! A virtualised `GtkListView` shows one item per page. Thumbnails are
//! rendered lazily in idle time, only for items that are actually bound
//! (visible or about to be), and cached until the document or the page's
//! rotation changes.
//!
//! Thumbnails can be dragged to reorder the pages. Each item names its page
//! in the file, so moving or deleting pages moves items without re-rendering
//! them.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};

use crate::render::device_scale;
use crate::rotation::Rotation;
use crate::worker::{Bitmap, Pending, Poll, RenderRequest, Worker};

/// The box a thumbnail is fitted into, in logical pixels.
const THUMB_MAX_W: f64 = 112.0;
const THUMB_MAX_H: f64 = 144.0;
/// Upper bound for cached thumbnails (≈ 250 KiB each on a HiDPI screen).
const CACHE_LIMIT: usize = 400;

/// Logical size of the thumbnail of a `w` × `h` page shown with `rotation`.
pub fn thumb_size(w: f64, h: f64, rotation: Rotation) -> (i32, i32) {
    let (w, h) = rotation.size(w, h);
    if w <= 0.0 || h <= 0.0 {
        return (THUMB_MAX_W as i32, THUMB_MAX_W as i32);
    }
    let scale = (THUMB_MAX_W / w).min(THUMB_MAX_H / h);
    (
        (w * scale).round().max(1.0) as i32,
        (h * scale).round().max(1.0) as i32,
    )
}

/// Distance from the top or bottom edge within which dragging scrolls.
const AUTOSCROLL_EDGE: f64 = 48.0;
/// Fastest autoscroll, in logical pixels per frame.
const AUTOSCROLL_SPEED: f64 = 18.0;

/// How long one idle slice may wait for the worker.
const SLICE: Duration = Duration::from_millis(8);

struct Thumb {
    rotation: Rotation,
    width_px: i32,
    /// `None` if the page could not be rendered (shown blank, not retried).
    surface: Option<cairo::ImageSurface>,
}

/// The thumbnail the worker is rendering.
struct ThumbJob {
    index: u32,
    rotation: Rotation,
    width_px: i32,
    result: Pending<Option<Bitmap>>,
}

type MoveHandler = Box<dyn Fn(u32, u32)>;

#[derive(Default)]
struct State {
    document: RefCell<Option<poppler::Document>>,
    worker: RefCell<Option<Worker>>,
    in_flight: RefCell<Option<ThumbJob>>,
    rotations: RefCell<Vec<Rotation>>,
    cache: RefCell<HashMap<u32, Thumb>>,
    pending: RefCell<VecDeque<u32>>,
    /// Drawing areas currently bound to a page index.
    bound: RefCell<HashMap<u32, glib::WeakRef<gtk::DrawingArea>>>,
    idle_scheduled: Cell<bool>,
    /// Set while the selection is changed programmatically.
    syncing: Cell<bool>,
    /// Position of the thumbnail being dragged, if one is.
    dragging: Cell<Option<u32>>,
    /// Pointer height over the list while dragging, for autoscrolling.
    drag_y: Cell<Option<f64>>,
    /// Called with `(from, to)` positions when a thumbnail is dropped.
    on_move: RefCell<Option<MoveHandler>>,
}

impl State {
    fn rotation(&self, index: u32) -> Rotation {
        self.rotations
            .borrow()
            .get(index as usize)
            .copied()
            .unwrap_or_default()
    }

    fn page_size(&self, index: u32) -> Option<(f64, f64)> {
        let doc = self.document.borrow();
        Some(doc.as_ref()?.page(index as i32)?.size())
    }
}

pub struct Sidebar {
    pub widget: gtk::ScrolledWindow,
    list: gtk::ListView,
    pages: gtk::StringList,
    selection: gtk::SingleSelection,
    state: Rc<State>,
}

impl Sidebar {
    pub fn new() -> Self {
        let state = Rc::new(State::default());
        let pages = gtk::StringList::new(&[]);
        let selection = gtk::SingleSelection::builder()
            .model(&pages)
            .autoselect(false)
            .can_unselect(false)
            .build();

        let factory = gtk::SignalListItemFactory::new();
        let weak = Rc::downgrade(&state);
        factory.connect_setup(move |_, item| {
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            let area = gtk::DrawingArea::builder()
                .halign(gtk::Align::Center)
                .build();
            let label = gtk::Label::builder().css_classes(["caption"]).build();
            let cell = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .build();
            cell.add_css_class("thumbnail");
            cell.append(&area);
            cell.append(&label);
            item.set_child(Some(&cell));
            // Deleting or moving a page moves the ones after it.
            item.connect_position_notify(update_label);
            setup_drag_and_drop(&weak, item, &cell);
        });

        let weak = Rc::downgrade(&state);
        factory.connect_bind(move |_, item| {
            let Some(state) = weak.upgrade() else { return };
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            let (Some(index), Some((area, _))) = (item_index(item), item_widgets(item)) else {
                return;
            };
            let rotation = state.rotation(index);
            let (w, h) = state
                .page_size(index)
                .map_or((THUMB_MAX_W as i32, THUMB_MAX_H as i32), |(pw, ph)| {
                    thumb_size(pw, ph, rotation)
                });
            area.set_content_width(w);
            area.set_content_height(h);
            update_label(item);

            let weak = Rc::downgrade(&state);
            area.set_draw_func(move |area, cr, w, h| {
                if let Some(state) = weak.upgrade() {
                    draw_thumb(&state, area, index, cr, w as f64, h as f64);
                }
            });
            area.queue_draw();
            state.bound.borrow_mut().insert(index, area.downgrade());
        });

        let weak = Rc::downgrade(&state);
        factory.connect_unbind(move |_, item| {
            let Some(state) = weak.upgrade() else { return };
            let item = item.downcast_ref::<gtk::ListItem>().expect("a ListItem");
            if let (Some(index), Some((area, _))) = (item_index(item), item_widgets(item)) {
                let mut bound = state.bound.borrow_mut();
                if bound.get(&index).and_then(glib::WeakRef::upgrade).as_ref() == Some(&area) {
                    bound.remove(&index);
                }
            }
        });

        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .css_classes(["navigation-sidebar", "makula-thumbnails"])
            .build();

        let widget = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        setup_autoscroll(&state, &widget);

        Self {
            widget,
            list,
            pages,
            selection,
            state,
        }
    }

    /// Call `f` with the page index whenever the user picks a thumbnail.
    pub fn connect_page_selected(&self, f: impl Fn(u32) + 'static) {
        let state = Rc::downgrade(&self.state);
        self.selection.connect_selected_notify(move |selection| {
            let index = selection.selected();
            if state.upgrade().is_some_and(|s| !s.syncing.get())
                && index != gtk::INVALID_LIST_POSITION
            {
                f(index);
            }
        });
    }

    /// Show the pages of a (new or reloaded) document.
    /// Thumbnails are rendered by `worker`, off the UI thread.
    pub fn set_document(
        &self,
        document: &poppler::Document,
        rotations: &[Rotation],
        worker: Worker,
    ) {
        let state = &self.state;
        state.cache.borrow_mut().clear();
        state.pending.borrow_mut().clear();
        state.in_flight.replace(None);
        state.worker.replace(Some(worker));
        state.document.replace(Some(document.clone()));
        state.rotations.replace(rotations.to_vec());

        // Each item names its page of `document`: deleting pages moves the
        // items but never changes which page an item shows.
        let labels: Vec<String> = (0..document.n_pages()).map(|n| n.to_string()).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        state.syncing.set(true);
        self.pages.splice(0, self.pages.n_items(), &labels);
        state.syncing.set(false);
    }

    /// Update page rotations; thumbnails of changed pages are re-rendered.
    pub fn set_rotations(&self, rotations: &[Rotation]) {
        let changed: Vec<u32> = {
            let old = self.state.rotations.borrow();
            (0..rotations.len())
                .filter(|&i| old.get(i) != rotations.get(i))
                .map(|i| i as u32)
                .collect()
        };
        self.state.rotations.replace(rotations.to_vec());
        // Resize and redraw the visible thumbnails of the changed pages;
        // the others pick up their rotation when they are bound.
        for index in changed {
            let area = self
                .state
                .bound
                .borrow()
                .get(&index)
                .and_then(glib::WeakRef::upgrade);
            if let (Some(area), Some((pw, ph))) = (area, self.state.page_size(index)) {
                let (w, h) = thumb_size(pw, ph, rotations[index as usize]);
                area.set_content_width(w);
                area.set_content_height(h);
                area.queue_draw();
            }
        }
    }

    /// Call `f` with `(from, to)` positions when a thumbnail is dragged
    /// elsewhere: the page at `from` should end up at `to`.
    pub fn connect_page_moved(&self, f: impl Fn(u32, u32) + 'static) {
        self.state.on_move.replace(Some(Box::new(f)));
    }

    /// Show `pages` (indices into the document), in this order, after pages
    /// were deleted or moved. Only the items that changed are replaced.
    pub fn set_pages(&self, pages: &[i32]) {
        let old: Vec<u32> = (0..self.pages.n_items())
            .filter_map(|i| self.pages.string(i)?.parse().ok())
            .collect();
        let new: Vec<u32> = pages.iter().map(|&p| p as u32).collect();
        let (start, old_end, new_end) = changed_range(&old, &new);
        let labels: Vec<String> = new[start..new_end].iter().map(u32::to_string).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.state.syncing.set(true);
        self.pages
            .splice(start as u32, (old_end - start) as u32, &labels);
        self.state.syncing.set(false);
    }

    /// Highlight the current page and scroll it into view.
    pub fn select(&self, index: u32) {
        if index >= self.pages.n_items() {
            return;
        }
        self.state.syncing.set(true);
        self.selection.set_selected(index);
        self.state.syncing.set(false);
        self.list
            .scroll_to(index, gtk::ListScrollFlags::NONE, None::<gtk::ScrollInfo>);
    }
}

/// The page of the document an item shows.
fn item_index(item: &gtk::ListItem) -> Option<u32> {
    let label = item.item()?.downcast::<gtk::StringObject>().ok()?.string();
    label.parse::<u32>().ok()
}

/// Number the thumbnail by its position: the page number as shown.
fn update_label(item: &gtk::ListItem) {
    let position = item.position();
    if let (true, Some((_, label))) = (position != gtk::INVALID_LIST_POSITION, item_widgets(item)) {
        label.set_label(&(position + 1).to_string());
    }
}

fn item_widgets(item: &gtk::ListItem) -> Option<(gtk::DrawingArea, gtk::Label)> {
    let cell = item.child()?;
    let area = cell.first_child()?.downcast::<gtk::DrawingArea>().ok()?;
    let label = cell.last_child()?.downcast::<gtk::Label>().ok()?;
    Some((area, label))
}

/// The part of `old` that differs from `new`: `(start, old end, new end)`.
fn changed_range(old: &[u32], new: &[u32]) -> (usize, usize, usize) {
    let start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (start, old.len() - end, new.len() - end)
}

/// Let the thumbnail `cell` of `item` be dragged onto another one; dropping
/// it on the upper half of a thumbnail puts it before that one, on the
/// lower half after it.
fn setup_drag_and_drop(state: &std::rc::Weak<State>, item: &gtk::ListItem, cell: &gtk::Box) {
    let drag = gtk::DragSource::builder()
        .actions(gdk::DragAction::MOVE)
        .build();
    let (weak, weak_item) = (state.clone(), item.downgrade());
    drag.connect_prepare(move |_, _, _| {
        let (state, item) = (weak.upgrade()?, weak_item.upgrade()?);
        let position = Some(item.position()).filter(|&p| p != gtk::INVALID_LIST_POSITION)?;
        state.dragging.set(Some(position));
        Some(gdk::ContentProvider::for_value(&position.to_value()))
    });
    let weak_item = item.downgrade();
    drag.connect_drag_begin(move |source, _| {
        if let Some((area, _)) = weak_item.upgrade().as_ref().and_then(item_widgets) {
            let icon = gtk::WidgetPaintable::new(Some(&area));
            source.set_icon(Some(&icon), area.width() / 2, area.height() / 2);
        }
    });
    let weak = state.clone();
    drag.connect_drag_end(move |_, _, _| {
        if let Some(state) = weak.upgrade() {
            state.dragging.set(None);
            state.drag_y.set(None);
        }
    });
    cell.add_controller(drag);

    // Accepts only thumbnails of this window: `dragging` is set just here.
    let drop = gtk::DropTarget::new(u32::static_type(), gdk::DragAction::MOVE);
    let weak = state.clone();
    drop.connect_motion(move |target, _, y| {
        let Some(cell) = target.widget() else {
            return gdk::DragAction::empty();
        };
        if weak.upgrade().is_none_or(|s| s.dragging.get().is_none()) {
            return gdk::DragAction::empty();
        }
        let below = y > f64::from(cell.height()) / 2.0;
        cell.set_css_classes(if below {
            &["thumbnail", "drop-below"]
        } else {
            &["thumbnail", "drop-above"]
        });
        gdk::DragAction::MOVE
    });
    drop.connect_leave(|target| {
        if let Some(cell) = target.widget() {
            cell.set_css_classes(&["thumbnail"]);
        }
    });
    let (weak, weak_item) = (state.clone(), item.downgrade());
    drop.connect_drop(move |target, _, _, y| {
        let Some(cell) = target.widget() else {
            return false;
        };
        cell.set_css_classes(&["thumbnail"]);
        let (Some(state), Some(item)) = (weak.upgrade(), weak_item.upgrade()) else {
            return false;
        };
        let (Some(from), onto) = (state.dragging.take(), item.position()) else {
            return false;
        };
        if onto == gtk::INVALID_LIST_POSITION {
            return false;
        }
        let below = y > f64::from(cell.height()) / 2.0;
        let to = drop_position(from, onto, below);
        if to != from
            && let Some(on_move) = state.on_move.borrow().as_ref()
        {
            on_move(from, to);
        }
        true
    });
    cell.add_controller(drop);
}

/// Where the page at `from` ends up when dropped above or `below` the one at
/// `onto`, counted after it was taken out of the list.
fn drop_position(from: u32, onto: u32, below: bool) -> u32 {
    let to = onto + u32::from(below);
    if from < to { to - 1 } else { to }
}

/// Scroll the list while a thumbnail is dragged near its top or bottom edge,
/// faster the closer it gets.
fn setup_autoscroll(state: &Rc<State>, widget: &gtk::ScrolledWindow) {
    let motion = gtk::DropControllerMotion::new();
    let weak = Rc::downgrade(state);
    let scroller = widget.downgrade();
    motion.connect_motion(move |_, _, y| {
        let Some(state) = weak.upgrade() else { return };
        if state.dragging.get().is_none() || state.drag_y.replace(Some(y)).is_some() {
            return; // not ours, or the ticker runs already
        }
        let (weak, scroller) = (Rc::downgrade(&state), scroller.clone());
        glib::timeout_add_local(Duration::from_millis(16), move || {
            let (Some(state), Some(scroller)) = (weak.upgrade(), scroller.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            let Some(y) = state.drag_y.get() else {
                return glib::ControlFlow::Break;
            };
            let height = f64::from(scroller.height());
            let speed = if y < AUTOSCROLL_EDGE {
                -(AUTOSCROLL_EDGE - y) / AUTOSCROLL_EDGE
            } else if y > height - AUTOSCROLL_EDGE {
                (y - (height - AUTOSCROLL_EDGE)) / AUTOSCROLL_EDGE
            } else {
                0.0
            };
            let adjustment = scroller.vadjustment();
            adjustment.set_value(adjustment.value() + speed.clamp(-1.0, 1.0) * AUTOSCROLL_SPEED);
            glib::ControlFlow::Continue
        });
    });
    let weak = Rc::downgrade(state);
    motion.connect_leave(move |_| {
        if let Some(state) = weak.upgrade() {
            state.drag_y.set(None);
        }
    });
    widget.add_controller(motion);
}

fn draw_thumb(
    state: &Rc<State>,
    area: &gtk::DrawingArea,
    index: u32,
    cr: &cairo::Context,
    w: f64,
    h: f64,
) {
    let rotation = state.rotation(index);
    let width_px = (w * device_scale(area)).round() as i32;

    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.paint().ok();

    let cache = state.cache.borrow();
    match cache.get(&index) {
        Some(thumb) if thumb.rotation == rotation && thumb.width_px == width_px => {
            if let Some(surface) = &thumb.surface {
                cr.save().ok();
                let f = w / f64::from(thumb.width_px);
                cr.scale(f, f);
                if cr.set_source_surface(surface, 0.0, 0.0).is_ok() {
                    cr.source().set_filter(cairo::Filter::Good);
                    cr.paint().ok();
                }
                cr.restore().ok();
            }
        }
        _ => {
            drop(cache);
            request_render(state, index);
        }
    }

    cr.set_source_rgba(0.0, 0.0, 0.0, 0.25);
    cr.set_line_width(1.0);
    cr.rectangle(0.5, 0.5, w - 1.0, h - 1.0);
    cr.stroke().ok();
}

fn request_render(state: &Rc<State>, index: u32) {
    {
        let mut pending = state.pending.borrow_mut();
        let busy = state
            .in_flight
            .borrow()
            .as_ref()
            .is_some_and(|job| job.index == index);
        if !busy && !pending.contains(&index) {
            pending.push_back(index);
        }
    }
    if state.idle_scheduled.replace(true) {
        return;
    }
    let weak = Rc::downgrade(state);
    glib::idle_add_local(move || {
        let Some(state) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if render_slice(&state) {
            glib::ControlFlow::Continue
        } else {
            state.idle_scheduled.set(false);
            glib::ControlFlow::Break
        }
    });
}

/// Hand pending thumbnails to the worker one at a time and collect them,
/// for at most `SLICE`. Returns whether work is left.
fn render_slice(state: &State) -> bool {
    let started = Instant::now();
    loop {
        if state.in_flight.borrow().is_none() && !start_next(state) {
            return false; // nothing left on screen to render
        }
        let job = state.in_flight.take().expect("started above");
        match job.result.poll(SLICE.saturating_sub(started.elapsed())) {
            Poll::Waiting => {
                state.in_flight.replace(Some(job));
                return true;
            }
            Poll::Ready(bitmap) => finish(state, &job, bitmap),
            Poll::Failed => finish(state, &job, None),
        }
        if started.elapsed() >= SLICE {
            return true;
        }
    }
}

/// Send the next pending thumbnail that is still on screen to the worker.
fn start_next(state: &State) -> bool {
    let worker = state.worker.borrow();
    let Some(worker) = worker.as_ref() else {
        return false;
    };
    loop {
        let Some(index) = state.pending.borrow_mut().pop_front() else {
            return false;
        };
        let Some(area) = state
            .bound
            .borrow()
            .get(&index)
            .and_then(glib::WeakRef::upgrade)
        else {
            continue; // scrolled away in the meantime
        };
        let Some((pw, ph)) = state.page_size(index) else {
            continue;
        };
        let rotation = state.rotation(index);
        // Render for the widget's actual size, so the drawn thumbnail always
        // matches what the draw function expects (no re-render loops).
        let ds = device_scale(&area);
        let width_px = (f64::from(area.content_width()) * ds).round().max(1.0) as i32;
        let height_px = (f64::from(area.content_height()) * ds).round().max(1.0) as i32;
        let (rw, _) = rotation.size(pw, ph);
        let request = RenderRequest {
            page: index as i32,
            rotation,
            scale: f64::from(width_px) / rw,
            x: 0,
            y: 0,
            width: width_px,
            height: height_px,
        };
        state.in_flight.replace(Some(ThumbJob {
            index,
            rotation,
            width_px,
            result: worker.render(request),
        }));
        return true;
    }
}

fn finish(state: &State, job: &ThumbJob, bitmap: Option<Bitmap>) {
    {
        let mut cache = state.cache.borrow_mut();
        if cache.len() >= CACHE_LIMIT {
            let bound = state.bound.borrow();
            cache.retain(|i, _| bound.contains_key(i));
        }
        cache.insert(
            job.index,
            Thumb {
                rotation: job.rotation,
                width_px: job.width_px,
                surface: bitmap.and_then(Bitmap::into_surface),
            },
        );
    }
    if let Some(area) = state
        .bound
        .borrow()
        .get(&job.index)
        .and_then(glib::WeakRef::upgrade)
    {
        area.queue_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_fits_the_height() {
        assert_eq!(thumb_size(612.0, 792.0, Rotation::default()), (111, 144));
    }

    #[test]
    fn landscape_fits_the_width() {
        let (w, h) = thumb_size(842.0, 595.0, Rotation::default());
        assert_eq!(w, THUMB_MAX_W as i32);
        assert!(h < w);
    }

    #[test]
    fn rotation_swaps_the_thumbnail() {
        let upright = thumb_size(612.0, 792.0, Rotation::default());
        let turned = thumb_size(612.0, 792.0, Rotation::default().turned(true));
        assert!(turned.0 > turned.1 && upright.0 < upright.1);
    }

    #[test]
    fn drop_positions() {
        // Dropped below the page after it: one step down.
        assert_eq!(drop_position(0, 1, true), 1);
        // Dropped above the page after it: no move.
        assert_eq!(drop_position(0, 1, false), 0);
        // Upwards: before the target, or after it.
        assert_eq!(drop_position(4, 1, false), 1);
        assert_eq!(drop_position(4, 1, true), 2);
        // To the very end and the very start.
        assert_eq!(drop_position(0, 4, true), 4);
        assert_eq!(drop_position(4, 0, false), 0);
    }

    #[test]
    fn only_the_changed_items_are_replaced() {
        // Deleted: nothing comes in, one goes.
        assert_eq!(changed_range(&[0, 1, 2, 3], &[0, 2, 3]), (1, 2, 1));
        // Moved from 0 to 2.
        assert_eq!(changed_range(&[0, 1, 2, 3], &[1, 2, 0, 3]), (0, 3, 3));
        // Unchanged.
        assert_eq!(changed_range(&[0, 1], &[0, 1]), (2, 2, 2));
        // Brought back at the end.
        assert_eq!(changed_range(&[0, 1], &[0, 1, 2]), (2, 2, 3));
    }

    #[test]
    fn degenerate_pages_get_a_square() {
        assert_eq!(thumb_size(0.0, 0.0, Rotation::default()), (112, 112));
    }
}
