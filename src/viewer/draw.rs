//! Drawing the page, the selection and search highlights.

use std::time::Duration;

use adw::prelude::*;
use gtk::{cairo, glib};

use super::Viewer;
use crate::layout::PageLayout;
use crate::render::{device_scale, render_area};
use crate::rotation::Rotation;

/// Delay before re-rendering a page at full quality after a resize.
const RERENDER_DELAY: Duration = Duration::from_millis(120);

/// A rendered part of a page. Only the visible area (plus some slack for
/// panning) is rendered, so deep zoom levels stay cheap.
pub(super) struct Rendered {
    pub(super) index: i32,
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
    fn covers(
        &self,
        index: i32,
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
    pub(super) fn draw(&self, cr: &cairo::Context, width: f64, height: f64) {
        let state = self.0.state.borrow();
        let Some(doc) = state.doc.as_ref() else {
            return;
        };
        let (page_w, page_h) = doc.display_size();
        let layout = PageLayout::place(width, height, page_w, page_h, state.zoom, state.pan);
        let rotation = doc.rotation();

        // ---- page bitmap: render the visible area at device resolution ----
        let ds = device_scale(&self.0.canvas);
        let scale = layout.scale * ds;
        let index = doc.page.index();
        let (vx0, vy0, vx1, vy1) = layout.visible(width, height);
        let needed = (
            (vx0 * ds).floor() as i32,
            (vy0 * ds).floor() as i32,
            (vx1 * ds).ceil() as i32,
            (vy1 * ds).ceil() as i32,
        );

        let mut rendered = self.0.rendered.borrow_mut();
        let covered = rendered
            .as_ref()
            .is_some_and(|r| r.covers(index, rotation, scale, needed));
        let rescaling = rendered.as_ref().is_some_and(|r| {
            r.index == index && r.rotation == rotation && (r.scale - scale).abs() >= 1e-9
        });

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
                match render_area(&doc.page, rotation, scale, x, y, w.max(1), h.max(1)) {
                    Ok(surface) => {
                        *rendered = Some(Rendered {
                            index,
                            rotation,
                            scale,
                            x,
                            y,
                            width: w.max(1),
                            height: h.max(1),
                            surface,
                        })
                    }
                    Err(err) => eprintln!("makula: failed to render page {}: {err}", index + 1),
                }
            }
        }
        self.0.force_render.set(false);

        cr.save().ok();
        cr.rectangle(layout.x, layout.y, layout.width(), layout.height());
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill_preserve().ok();
        if let Some(r) = rendered
            .as_ref()
            .filter(|r| r.index == index && r.rotation == rotation)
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

        // ---- selection highlight (multiplied, so text stays crisp) ----
        let rects = state.selection.highlight_rects(&doc.page, layout.scale);
        if !rects.is_empty() {
            // The rectangles are in unrotated page space at `layout.scale`.
            let (w, h) = doc.page.size();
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
            let page_index = index as usize;
            let matches = search.matches_on(page_index);
            if !matches.is_empty() {
                let (w, h) = doc.page.size();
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
