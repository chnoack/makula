//! The canvas's `gtk::DrawingArea` draw function: lays out the page (via
//! `layout.rs`), gets a rendered bitmap from a background `Worker`, and
//! paints it plus redaction, permanent highlight, selection and search
//! overlays. A small cache (`Rendered`, `RenderJobs`) lets a stale bitmap be
//! reused or scaled while a fresh one renders, so scrolling and zooming
//! never flash white.

use std::time::Duration;

use adw::prelude::*;
use gtk::{cairo, glib};

use super::tool::Tool;
use super::{OpenDocument, State, Viewer};
use crate::highlight::Highlight;
use crate::layout::PageLayout;
use crate::markup::{self, Markup};
use crate::page::PageRef;
use crate::redact::Redaction;
use crate::render::device_scale;
use crate::rotation::Rotation;
use crate::signature;
use crate::worker::{Bitmap, Pending, Poll, RenderRequest, Worker};

/// Delay before re-rendering a page at full quality after a resize.
const RERENDER_DELAY: Duration = Duration::from_millis(120);
/// How long drawing waits for the worker: long enough for ordinary pages,
/// so turning pages never flashes white.
const RENDER_WAIT: Duration = Duration::from_millis(30);
/// How often a slow render is checked for.
const RENDER_POLL: Duration = Duration::from_millis(16);

/// The render request the worker is busy with, if any, and the last one that
/// failed (not retried, or a broken page would be rendered over and over).
#[derive(Default)]
pub(super) struct RenderJobs {
    in_flight: Option<(RenderRequest, Pending<Option<Bitmap>>)>,
    failed: Option<RenderRequest>,
}

impl RenderJobs {
    /// Forget everything about the previous document.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

/// A rendered part of a page. Only the visible area (plus some slack for
/// panning) is rendered, so deep zoom levels stay cheap.
pub(super) struct Rendered {
    pub(super) index: PageRef,
    pub(super) rotation: Rotation,
    /// Device pixels per PDF point.
    pub(super) scale: f64,
    /// The rendered area in device pixels, relative to the page origin.
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) surface: cairo::ImageSurface,
}

impl Rendered {
    fn new(request: RenderRequest, bitmap: Option<Bitmap>) -> Option<Self> {
        Some(Self {
            index: request.page,
            rotation: request.rotation,
            scale: request.scale,
            x: request.x,
            y: request.y,
            width: request.width,
            height: request.height,
            surface: bitmap?.into_surface()?,
        })
    }

    /// Whether this bitmap already covers `area` at the same page, rotation
    /// and scale, so drawing can reuse it instead of asking the worker again.
    fn covers(
        &self,
        index: PageRef,
        rotation: Rotation,
        scale: f64,
        area: (i32, i32, i32, i32),
    ) -> bool {
        let (x0, y0, x1, y1) = area;
        self.index == index
            && self.rotation == rotation
            && (self.scale - scale).abs() < 1e-9
            && self.x <= x0
            && self.y <= y0
            && self.x + self.width >= x1
            && self.y + self.height >= y1
    }
}

impl Viewer {
    /// The canvas's draw function. Computes the page layout, reuses the
    /// cached bitmap if it still covers the visible area (or asks the
    /// worker to render it, falling back to a scaled stale bitmap while
    /// resizing or pinching), then paints it followed by pending
    /// redactions, the text selection and search-match highlights.
    pub(super) fn draw(&self, cr: &cairo::Context, width: f64, height: f64) {
        let Some((layout, facing)) = self.layouts() else {
            return;
        };
        let state = self.0.state.borrow();
        let Some(doc) = state.doc.as_ref() else {
            return;
        };
        // The current page first, so it is rendered first.
        self.draw_page(cr, doc, doc.current, layout, (width, height));
        self.draw_marks(cr, &state, doc, doc.current, &doc.page, layout);
        if let Some(facing) = &facing {
            self.draw_page(cr, doc, facing.page_ref, facing.layout, (width, height));
            self.draw_marks(
                cr,
                &state,
                doc,
                facing.page_ref,
                &facing.page,
                facing.layout,
            );
        }
        self.0.force_render.set(false);
    }

    /// Draw the bitmap of `index`, placed at `layout`, asking for it to be
    /// rendered as needed.
    fn draw_page(
        &self,
        cr: &cairo::Context,
        doc: &OpenDocument,
        index: PageRef,
        layout: PageLayout,
        (width, height): (f64, f64),
    ) {
        let rotation = doc.rotation_of(index);
        // ---- page bitmap: render the visible area at device resolution ----
        let ds = device_scale(&self.0.canvas);
        let scale = layout.scale * ds;
        let (vx0, vy0, vx1, vy1) = layout.visible(width, height);
        let needed = (
            (vx0 * ds).floor() as i32,
            (vy0 * ds).floor() as i32,
            (vx1 * ds).ceil() as i32,
            (vy1 * ds).ceil() as i32,
        );

        let mut rendered = self.0.rendered.borrow_mut();
        let covered = rendered
            .iter()
            .any(|r| r.covers(index, rotation, scale, needed));
        let rescaling = rendered
            .iter()
            .any(|r| r.index == index && r.rotation == rotation && (r.scale - scale).abs() >= 1e-9);

        if !covered && needed.2 > needed.0 && needed.3 > needed.1 {
            if rescaling && !self.0.force_render.get() {
                // Resizing or pinching: show the old bitmap scaled and
                // re-render once things settle.
                self.schedule_rerender();
            } else {
                // Render the visible area plus slack for panning.
                let slack_x = (width * ds / 4.0) as i32;
                let slack_y = (height * ds / 4.0) as i32;
                let page_px_w = (layout.width() * ds).ceil() as i32;
                let page_px_h = (layout.height() * ds).ceil() as i32;
                let x = (needed.0 - slack_x).max(0);
                let y = (needed.1 - slack_y).max(0);
                let w = (needed.2 + slack_x).min(page_px_w) - x;
                let h = (needed.3 + slack_y).min(page_px_h) - y;
                let request = RenderRequest {
                    page: index,
                    rotation,
                    scale,
                    x,
                    y,
                    width: w.max(1),
                    height: h.max(1),
                };
                if let Some(done) = self.request_render(&doc.view, request) {
                    keep(&mut rendered, done);
                }
            }
        }

        cr.save().ok();
        cr.rectangle(layout.x, layout.y, layout.width(), layout.height());
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill_preserve().ok();
        if let Some(r) = rendered
            .iter()
            .rev()
            .find(|r| r.index == index && r.rotation == rotation)
        {
            cr.clip();
            // Logical pixels per rendered device pixel.
            let f = layout.scale / r.scale;
            cr.translate(layout.x + r.x as f64 * f, layout.y + r.y as f64 * f);
            cr.scale(f, f);
            if cr.set_source_surface(&r.surface, 0.0, 0.0).is_ok() {
                cr.source().set_filter(cairo::Filter::Good);
                cr.paint().ok();
            }
        }
        cr.restore().ok();
    }

    /// Draw the marks on `index` (`page` being its poppler page), placed
    /// at `layout`: redactions, highlights, markups, and on the current
    /// page the selection and what is being drawn; and search matches.
    fn draw_marks(
        &self,
        cr: &cairo::Context,
        state: &State,
        doc: &OpenDocument,
        index: PageRef,
        page: &poppler::Page,
        layout: PageLayout,
    ) {
        let current = index == doc.current;
        let rotation = doc.rotation_of(index);
        // ---- redactions: filled as they will be, outlined until saved ----
        let dragged = state
            .tool_drag
            .filter(|_| current && state.tool == Tool::Redact)
            .map(|(a, b)| Redaction::new(a, b, [1.0; 3]));
        let pending: Vec<&Redaction> = doc.redactions_on(index).collect();
        if !pending.is_empty() || dragged.is_some() {
            let (w, h) = page.size();
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.scale(layout.scale, layout.scale);
            cr.transform(rotation.matrix(w, h));
            cr.set_line_width(1.5 / layout.scale);
            cr.set_dash(&[4.0 / layout.scale, 3.0 / layout.scale], 0.0);
            for redaction in pending {
                let [x1, y1, x2, y2] = redaction.rect;
                let [r, g, b] = redaction.fill;
                cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                cr.set_source_rgb(r, g, b);
                cr.fill_preserve().ok();
                cr.set_source_rgb(0.85, 0.1, 0.1);
                cr.stroke().ok();
            }
            if let Some(dragged) = dragged {
                let [x1, y1, x2, y2] = dragged.rect;
                cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                cr.set_source_rgba(0.85, 0.1, 0.1, 0.15);
                cr.fill_preserve().ok();
                cr.set_source_rgb(0.85, 0.1, 0.1);
                cr.stroke().ok();
            }
            cr.restore().ok();
        }

        // ---- highlights: yellow, permanently marking text on saving ----
        let highlighted: Vec<&Highlight> = doc.highlights_on(index).collect();
        if !highlighted.is_empty() {
            let (w, h) = page.size();
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.scale(layout.scale, layout.scale);
            cr.transform(rotation.matrix(w, h));
            cr.set_operator(cairo::Operator::Multiply);
            for highlight in highlighted {
                let [r, g, b] = highlight.color;
                cr.set_source_rgb(r, g, b);
                for &[x1, y1, x2, y2] in &highlight.rects {
                    cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                }
                cr.fill().ok();
            }
            cr.restore().ok();
        }

        // ---- markups: a colored border around a faintly filled interior ----
        let dragged_markup = state
            .tool_drag
            .filter(|_| current && state.tool == Tool::Markup)
            .map(|(a, b)| Markup::new(a, b, markup::DEFAULT_COLOR));
        let marked: Vec<&Markup> = doc.markups_on(index).collect();
        if !marked.is_empty() || dragged_markup.is_some() {
            let (w, h) = page.size();
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.scale(layout.scale, layout.scale);
            cr.transform(rotation.matrix(w, h));
            cr.set_line_width(markup::BORDER_WIDTH);
            for markup in marked {
                if markup.is_signature() {
                    if let Some(ink) = &markup.ink {
                        signature::draw(cr, ink, markup.rect, markup.turn, markup.color, 1.0);
                    }
                    continue;
                }
                let [x1, y1, x2, y2] = markup.rect;
                let [r, g, b] = markup.color;
                cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                cr.set_source_rgba(r, g, b, markup::FILL_ALPHA);
                cr.fill_preserve().ok();
                cr.set_source_rgb(r, g, b);
                cr.stroke().ok();
                draw_markup_text(cr, markup);
            }
            if let Some(dragged) = dragged_markup {
                let [x1, y1, x2, y2] = dragged.rect;
                let [r, g, b] = dragged.color;
                cr.rectangle(x1, y1, x2 - x1, y2 - y1);
                cr.set_source_rgba(r, g, b, markup::FILL_ALPHA);
                cr.fill_preserve().ok();
                cr.set_source_rgb(r, g, b);
                cr.stroke().ok();
            }
            cr.restore().ok();
        }

        // ---- the placed signature pointed at or dragged: a frame, with
        // handles at the corners to resize it ----
        let framed = state.sign_edit.map(|e| e.grab.index).or(state.sign_hover);
        if current
            && let Some((page_ref, markup)) = framed.and_then(|i| doc.markups.get(i))
            && *page_ref == index
            && markup.is_signature()
        {
            let (w, h) = page.size();
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.scale(layout.scale, layout.scale);
            cr.transform(rotation.matrix(w, h));
            let px = 1.0 / layout.scale;
            let [x1, y1, x2, y2] = markup.rect;
            cr.set_line_width(px);
            cr.set_dash(&[4.0 * px, 3.0 * px], 0.0);
            cr.set_source_rgba(0.2, 0.4, 0.8, 0.9);
            cr.rectangle(x1, y1, x2 - x1, y2 - y1);
            cr.stroke().ok();
            cr.set_dash(&[], 0.0);
            for (cx, cy) in signature::corners(markup.rect) {
                let r = 4.0 * px;
                cr.rectangle(cx - r, cy - r, 2.0 * r, 2.0 * r);
                cr.set_source_rgb(1.0, 1.0, 1.0);
                cr.fill_preserve().ok();
                cr.set_source_rgba(0.2, 0.4, 0.8, 0.9);
                cr.stroke().ok();
            }
            cr.restore().ok();
        }

        // ---- the signature being placed: over the area dragged, or
        // following the pointer, faint until it is placed ----
        if current
            && state.tool == Tool::Sign
            && let Some(signature) = &state.signature
        {
            let ends = state.tool_drag.or_else(|| {
                let (x, y) = state.pointer?;
                layout
                    .contains(x, y)
                    .then(|| doc.to_page(layout.to_page(x, y)))
                    .map(|p| (p, p))
            });
            if let Some((a, b)) = ends {
                let size = page.size();
                let width = state.sign_width.unwrap_or(signature::PLACED_WIDTH);
                let (rect, turn) = super::sign::placement(doc, signature, a, b, width);
                cr.save().ok();
                cr.translate(layout.x, layout.y);
                cr.scale(layout.scale, layout.scale);
                cr.transform(rotation.matrix(size.0, size.1));
                let ink = signature::INKS[0].1;
                signature::draw(cr, &signature.ink, rect, turn, ink, 0.5);
                cr.restore().ok();
            }
        }

        // ---- selection highlight (multiplied, so text stays crisp) ----
        let rects = if current {
            state
                .selection
                .highlight_rects(doc.current, &doc.page, layout.scale)
        } else {
            Vec::new()
        };
        if !rects.is_empty() {
            // The rectangles are in unrotated page space at `layout.scale`.
            let (w, h) = page.size();
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.transform(rotation.matrix(w * layout.scale, h * layout.scale));
            cr.set_operator(cairo::Operator::Multiply);
            cr.set_source_rgb(0.68, 0.82, 1.0);
            for (x, y, w, h) in rects {
                cr.rectangle(x, y, w, h);
            }
            cr.fill().ok();
            cr.restore().ok();
        }

        // ---- search matches: yellow, the current one orange ----
        if let Some(search) = state.search.as_ref() {
            let page_index = doc.pages.position_of(index).unwrap_or(-1) as usize;
            let matches = search.matches_on(page_index);
            if !matches.is_empty() {
                let (w, h) = page.size();
                cr.save().ok();
                cr.translate(layout.x, layout.y);
                cr.scale(layout.scale, layout.scale);
                cr.transform(rotation.matrix(w, h));
                cr.set_operator(cairo::Operator::Multiply);
                for (i, m) in matches.iter().enumerate() {
                    if search.current == Some((page_index, i)) {
                        cr.set_source_rgb(1.0, 0.62, 0.15);
                    } else {
                        cr.set_source_rgb(1.0, 0.93, 0.35);
                    }
                    for &(x1, y1, x2, y2) in &m.rects {
                        // A little padding, like a highlighter pen.
                        cr.rectangle(x1 - 1.0, y1 - 1.0, x2 - x1 + 2.0, y2 - y1 + 2.0);
                    }
                    cr.fill().ok();
                }
                cr.restore().ok();
            }
        }
    }

    /// Ask the worker for `request`. Returns the result if it is ready within
    /// `RENDER_WAIT`; otherwise the page is redrawn once it arrives.
    fn request_render(&self, worker: &Worker, request: RenderRequest) -> Option<Rendered> {
        let mut jobs = self.0.render_jobs.borrow_mut();
        if jobs.in_flight.is_some() || jobs.failed == Some(request) {
            // Busy (the redraw after it finishes asks again) or hopeless.
            return None;
        }
        let pending = worker.render(request);
        match pending.poll(RENDER_WAIT) {
            Poll::Ready(bitmap) => {
                let rendered = Rendered::new(request, bitmap);
                if rendered.is_none() {
                    let page = request.page;
                    eprintln!(
                        "makula: failed to render page {} of file {}",
                        page.index + 1,
                        page.file
                    );
                    jobs.failed = Some(request);
                }
                rendered
            }
            Poll::Waiting => {
                jobs.in_flight = Some((request, pending));
                drop(jobs);
                self.wait_for_render();
                None
            }
            Poll::Failed => None,
        }
    }

    /// Check for the in-flight render until it arrives, then show it.
    fn wait_for_render(&self) {
        let weak = self.weak();
        glib::timeout_add_local(RENDER_POLL, move || {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::ControlFlow::Break;
            };
            let mut jobs = viewer.0.render_jobs.borrow_mut();
            // Gone when the document was replaced meanwhile.
            let Some((request, pending)) = jobs.in_flight.take() else {
                return glib::ControlFlow::Break;
            };
            match pending.poll(Duration::ZERO) {
                Poll::Waiting => {
                    jobs.in_flight = Some((request, pending));
                    return glib::ControlFlow::Continue;
                }
                Poll::Ready(bitmap) => match Rendered::new(request, bitmap) {
                    Some(rendered) => keep(&mut viewer.0.rendered.borrow_mut(), rendered),
                    None => jobs.failed = Some(request),
                },
                Poll::Failed => jobs.failed = Some(request),
            }
            drop(jobs);
            // Draw the result, or ask for what is needed by now.
            viewer.0.canvas.queue_draw();
            glib::ControlFlow::Break
        });
    }

    /// Debounce: ask for one full-quality re-render once resizing or
    /// pinching settles, instead of on every intermediate frame.
    fn schedule_rerender(&self) {
        if self.0.rerender_scheduled.replace(true) {
            return;
        }
        let weak = self.weak();
        glib::timeout_add_local_once(RERENDER_DELAY, move || {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.rerender_scheduled.set(false);
                viewer.0.force_render.set(true);
                viewer.0.canvas.queue_draw();
            }
        });
    }
}

/// How many rendered pages are kept: those shown, and one more to show
/// scaled while a new rendering is on its way.
const KEPT_RENDERINGS: usize = 3;

/// Keep `done`, in place of any older rendering of its page.
fn keep(rendered: &mut Vec<Rendered>, done: Rendered) {
    rendered.retain(|r| r.index != done.index);
    rendered.push(done);
    if rendered.len() > KEPT_RENDERINGS {
        rendered.remove(0);
    }
}

/// Draw `markup`'s text (if any) centered in its rectangle, word-wrapped:
/// the block of lines vertically centered, each line horizontally centered
/// on its own. `cr` is already translated, scaled and rotated into
/// unrotated page-point space, the same space `markup.rect` is in; this
/// only saves/restores around its own clip and font changes, leaving that
/// transform alone. Only an approximation of what `crate::markup` draws
/// into the saved PDF (a different, non-interactive font-metrics path):
/// close enough for a live preview, not meant to match pixel-for-pixel.
fn draw_markup_text(cr: &cairo::Context, markup: &Markup) {
    if markup.text.is_empty() {
        return;
    }
    let [x1, y1, x2, y2] = markup.rect;
    let (w, h) = (x2 - x1, y2 - y1);
    let avail_w = (w - 2.0 * markup::TEXT_PADDING).max(0.0);
    let avail_h = (h - 2.0 * markup::TEXT_PADDING).max(0.0);

    cr.save().ok();
    cr.rectangle(x1, y1, w, h);
    cr.clip();
    cr.select_font_face(
        "sans-serif",
        cairo::FontSlant::Normal,
        cairo::FontWeight::Normal,
    );
    let [r, g, b] = markup.color;
    cr.set_source_rgb(r, g, b);

    // Shrink the font, rewrapping at each size, until every line fits the
    // width and the whole block fits the height, or it hits the floor.
    let mut size: f64 = markup::MAX_TEXT_SIZE;
    let mut lines;
    loop {
        cr.set_font_size(size);
        lines = markup::wrap_words(&markup.text, avail_w, |line| {
            cr.text_extents(line).map(|e| e.width()).unwrap_or(0.0)
        });
        let widest = lines
            .iter()
            .filter_map(|line| cr.text_extents(line).ok())
            .map(|extents| extents.width())
            .fold(0.0_f64, f64::max);
        let block_h = lines.len() as f64 * size * markup::LINE_SPACING;
        if (widest <= avail_w && block_h <= avail_h) || size <= markup::MIN_TEXT_SIZE {
            break;
        }
        size *= 0.9;
    }

    let line_height = size * markup::LINE_SPACING;
    let block_h = lines.len() as f64 * line_height;
    let ascent = cr.font_extents().map(|e| e.ascent()).unwrap_or(size * 0.8);
    let mut y = y1 + (h - block_h) / 2.0 + ascent;
    for line in &lines {
        let line_w = cr.text_extents(line).map(|e| e.width()).unwrap_or(0.0);
        cr.move_to(x1 + (w - line_w) / 2.0, y);
        cr.show_text(line).ok();
        y += line_height;
    }
    cr.restore().ok();
}
