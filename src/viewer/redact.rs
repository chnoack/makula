//! Redact mode: dragging rectangles on the canvas over what to remove for
//! good. This only handles the UI side — recording the areas on
//! `OpenDocument` and drawing them (actual drawing is in `draw.rs`). The
//! permanent removal of text and images under them happens later, on save,
//! in `crate::redact`.

use gtk::prelude::*;

use super::Viewer;
use super::draw::Rendered;
use super::tool::Tool;
use crate::redact::Redaction;
use crate::selection::Selection;

/// Smaller drags, in points, are taken as clicks.
const MIN_SIZE: f64 = 2.0;
/// How far outside a redaction its background is sampled, in device pixels.
const SAMPLE_DISTANCE: f64 = 3.0;
/// Background used where none can be sampled.
const WHITE: [f64; 3] = [1.0, 1.0, 1.0];

impl Viewer {
    /// Arm `tool` for one drag, or put an armed one away (`Tool::Select`):
    /// e.g. to cancel it (Esc, or its key again) before it is used. Closes
    /// the markup popover, as there is then nothing pending for it.
    pub(super) fn set_tool(&self, tool: Tool) {
        {
            let mut state = self.0.state.borrow_mut();
            if state.doc.is_none() {
                return;
            }
            state.tool = tool;
            state.redact_drag = None;
            state.markup_drag = None;
            state.sign_drag = None;
            if tool.draws() {
                state.selection = Selection::None;
                state.drag = None;
            }
        }
        self.0.markup_popover.popdown();
        self.0.signature_popover.popdown();
        let cursor = if tool.draws() { "crosshair" } else { "default" };
        self.0.canvas.set_cursor_from_name(Some(cursor));
        self.update_view();
    }

    /// Put the armed tool away once its one drag (or click) is done,
    /// without closing the popover it may have just opened — unlike
    /// `set_tool`.
    pub(super) fn tool_used(&self) {
        {
            let mut state = self.0.state.borrow_mut();
            state.tool = state.tool.used();
            state.redact_drag = None;
            state.markup_drag = None;
            state.sign_drag = None;
        }
        self.0.canvas.set_cursor_from_name(Some("default"));
    }

    /// Start dragging a redaction rectangle at the canvas point `(x, y)`
    /// (ignored if it is off the page).
    pub(super) fn begin_redaction(&self, x: f64, y: f64) {
        let Some(point) = self.redaction_point(x, y) else {
            return;
        };
        self.0.state.borrow_mut().redact_drag = Some((point, point));
        self.0.canvas.queue_draw();
    }

    /// Extend the in-progress drag to the canvas point `(x, y)`.
    pub(super) fn update_redaction(&self, x: f64, y: f64) {
        let Some(point) = self.redaction_point(x, y) else {
            return;
        };
        if let Some((_, end)) = self.0.state.borrow_mut().redact_drag.as_mut() {
            *end = point;
        }
        self.0.canvas.queue_draw();
    }

    /// Add the rectangle dragged, filled like the page around it, then
    /// leave redact mode: one drag per press of `x`, not a mode that stays
    /// on until pressed again or Esc.
    pub(super) fn end_redaction(&self) {
        let drag = self.0.state.borrow_mut().redact_drag.take();
        if let Some((a, b)) = drag {
            let mut redaction = Redaction::new(a, b, WHITE);
            if redaction.width() >= MIN_SIZE && redaction.height() >= MIN_SIZE {
                redaction.fill = self.background(&redaction).unwrap_or(WHITE);
                if let Some(doc) = self.0.state.borrow_mut().doc.as_mut() {
                    doc.redact(redaction);
                }
                self.sync_redactions();
            }
        }
        self.tool_used();
        self.update_view();
    }

    /// Show the redactions in the thumbnails.
    pub(super) fn sync_redactions(&self) {
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_redactions(&doc.redactions);
        }
    }

    /// Canvas position → page point, kept on the page.
    fn redaction_point(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let layout = self.layout()?;
        let (px, py) = self.page_point(layout, x, y)?;
        let (w, h) = self.0.state.borrow().doc.as_ref()?.page.size();
        Some((px.clamp(0.0, w), py.clamp(0.0, h)))
    }

    /// The color of the current page just around `redaction`, as rendered.
    fn background(&self, redaction: &Redaction) -> Option<[f64; 3]> {
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        let rendered = self.0.rendered.borrow();
        let rendered: &Rendered = rendered
            .iter()
            .rev()
            .find(|r| r.index == doc.current && r.rotation == doc.rotation())?;
        // Page point → pixel of the rendered bitmap.
        let (w, h) = doc.page.size();
        let [x1, y1, x2, y2] = redaction.rect;
        let corners = [(x1, y1), (x2, y2)].map(|(x, y)| {
            let (rx, ry) = rendered.rotation.apply(x, y, w, h);
            (
                rx * rendered.scale - f64::from(rendered.x),
                ry * rendered.scale - f64::from(rendered.y),
            )
        });
        let area = [
            corners[0].0.min(corners[1].0),
            corners[0].1.min(corners[1].1),
            corners[0].0.max(corners[1].0),
            corners[0].1.max(corners[1].1),
        ];
        let surface = &rendered.surface;
        let (width, height, stride) = (surface.width(), surface.height(), surface.stride());
        let mut color = None;
        surface
            .with_data(|data| {
                color = background_around(data, width, height, stride as usize, area);
            })
            .ok()?;
        color
    }
}

/// The median color of the pixels just outside `area` (`[x1, y1, x2, y2]`,
/// pixels) in a `width` × `height` ARGB32 or RGB24 image; `None` if all of
/// them are outside the image.
pub(super) fn background_around(
    data: &[u8],
    width: i32,
    height: i32,
    stride: usize,
    area: [f64; 4],
) -> Option<[f64; 3]> {
    let [x1, y1, x2, y2] = area;
    let d = SAMPLE_DISTANCE;
    let mut points = Vec::new();
    let steps = 64;
    for i in 0..=steps {
        let t = f64::from(i) / f64::from(steps);
        let x = x1 + (x2 - x1) * t;
        let y = y1 + (y2 - y1) * t;
        points.extend([(x, y1 - d), (x, y2 + d), (x1 - d, y), (x2 + d, y)]);
    }
    let mut channels: [Vec<u8>; 3] = Default::default();
    for (x, y) in points {
        let (x, y) = (x.floor() as i64, y.floor() as i64);
        if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
            continue;
        }
        let at = y as usize * stride + x as usize * 4;
        let Some(pixel) = data
            .get(at..at + 4)
            .and_then(|p| <[u8; 4]>::try_from(p).ok())
        else {
            continue;
        };
        // Native-endian 0xAARRGGBB.
        let value = u32::from_ne_bytes(pixel);
        for (channel, shift) in channels.iter_mut().zip([16, 8, 0]) {
            channel.push((value >> shift) as u8);
        }
    }
    if channels[0].is_empty() {
        return None;
    }
    Some(channels.map(|mut channel| {
        channel.sort_unstable();
        f64::from(channel[channel.len() / 2]) / 255.0
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 20 × 20 image, grey, with a black square in the middle.
    fn image() -> (Vec<u8>, usize) {
        let stride = 20 * 4;
        let mut data = Vec::new();
        for y in 0..20 {
            for x in 0..20 {
                let black = (8..12).contains(&x) && (8..12).contains(&y);
                let v: u32 = if black { 0xFF00_0000 } else { 0xFFC0_C0C0 };
                data.extend(v.to_ne_bytes());
            }
        }
        (data, stride)
    }

    #[test]
    fn samples_the_page_around_not_under() {
        let (data, stride) = image();
        let grey = 0xC0 as f64 / 255.0;
        let around = background_around(&data, 20, 20, stride, [7.0, 7.0, 13.0, 13.0]);
        assert_eq!(around, Some([grey; 3]));
        // At the edge of the image, the samples inside it still count.
        let corner = background_around(&data, 20, 20, stride, [0.0, 0.0, 5.0, 5.0]);
        assert_eq!(corner, Some([grey; 3]));
        // Entirely outside: nothing to sample.
        assert_eq!(
            background_around(&data, 20, 20, stride, [40.0, 40.0, 50.0, 50.0]),
            None
        );
    }
}
