//! Pure geometry: zoom levels and where the page sits inside the canvas.
//!
//! No GTK or poppler types here, so the placement and scrolling math can be
//! unit-tested on its own. `viewer/draw.rs` calls `PageLayout::place` on every
//! repaint to turn the current `Zoom` and pan into pixel coordinates, then
//! uses `visible` to work out what area `worker.rs` needs to render.

/// Zoom limits in logical pixels per PDF point (1.0 = 100 %).
pub const MIN_SCALE: f64 = 0.1;
pub const MAX_SCALE: f64 = 8.0;

/// The zoom steps `+` and `-` walk through.
const STEPS: &[f64] = &[
    0.1, 0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0,
    8.0,
];

/// How the page is scaled to the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Zoom {
    /// Fit the whole page into the window.
    #[default]
    Fit,
    /// Fill the window's width; the page may be taller than the window.
    FitWidth,
    /// A fixed scale in logical pixels per PDF point (1.0 = 100 %).
    Scale(f64),
}

/// Next zoom step after `current`, larger (`in_ == true`) or smaller.
pub fn step(current: f64, in_: bool) -> f64 {
    const EPS: f64 = 1.01;
    let next = if in_ {
        STEPS.iter().copied().find(|&s| s > current * EPS)
    } else {
        STEPS.iter().rev().copied().find(|&s| s * EPS < current)
    };
    next.unwrap_or(if in_ { MAX_SCALE } else { MIN_SCALE })
}

/// Keep a manually entered or computed scale within `MIN_SCALE..=MAX_SCALE`.
pub fn clamp_scale(scale: f64) -> f64 {
    scale.clamp(MIN_SCALE, MAX_SCALE)
}

/// Where a page sits in the canvas at a given zoom and scroll position, with
/// everything `viewer/draw.rs` needs to paint it and drive the scrollbars.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageLayout {
    /// Top-left corner of the page in widget coordinates.
    pub x: f64,
    pub y: f64,
    /// Logical pixels per PDF point.
    pub scale: f64,
    /// Page size in PDF points.
    pub page_w: f64,
    pub page_h: f64,
    /// Scroll offset, clamped to `0..=max_pan`.
    pub pan_x: f64,
    pub pan_y: f64,
    /// How far the content can scroll; 0 when the page fits on that axis.
    pub max_pan_x: f64,
    pub max_pan_y: f64,
    /// Where the page sits within what is shown, in points: (0, 0) for a
    /// page alone, further right or down in a spread of two.
    pub offset: (f64, f64),
}

/// Points between the two pages of a spread.
pub const SPREAD_GAP: f64 = 8.0;

/// Place two pages side by side, `left` and `right` sizes in points, as
/// one spread scaled and scrolled as a whole; each is centred vertically.
/// Returns their layouts.
pub fn place_spread(
    canvas_w: f64,
    canvas_h: f64,
    left: (f64, f64),
    right: (f64, f64),
    zoom: Zoom,
    pan: (f64, f64),
) -> (PageLayout, PageLayout) {
    let width = left.0 + SPREAD_GAP + right.0;
    let height = left.1.max(right.1);
    let spread = PageLayout::place(canvas_w, canvas_h, width, height, zoom, pan);
    let page = |(w, h): (f64, f64), dx: f64| {
        let offset = (dx, (height - h) / 2.0);
        PageLayout {
            x: spread.x + offset.0 * spread.scale,
            y: spread.y + offset.1 * spread.scale,
            page_w: w,
            page_h: h,
            offset,
            ..spread
        }
    };
    (page(left, 0.0), page(right, left.0 + SPREAD_GAP))
}

/// Position on one axis: page origin, clamped pan, maximum pan.
///
/// A page smaller than the canvas on this axis is centred and cannot pan;
/// a larger page is pinned to the canvas edge and `pan` is clamped to how
/// far it can scroll.
fn axis(canvas: f64, size: f64, pan: f64) -> (f64, f64, f64) {
    if size <= canvas {
        (((canvas - size) / 2.0).round(), 0.0, 0.0)
    } else {
        let max = size - canvas;
        let pan = pan.clamp(0.0, max).round();
        (-pan, pan, max)
    }
}

impl PageLayout {
    /// The scale that fits a page into a canvas.
    pub fn fit_scale(canvas_w: f64, canvas_h: f64, page_w: f64, page_h: f64) -> f64 {
        let avail_w = canvas_w.max(1.0);
        let avail_h = canvas_h.max(1.0);
        if page_w > 0.0 && page_h > 0.0 {
            (avail_w / page_w).min(avail_h / page_h)
        } else {
            1.0
        }
    }

    /// Place a page of `page_w` × `page_h` points in a canvas at the given zoom,
    /// scrolled by `pan` (clamped). Pages smaller than the canvas are centred.
    pub fn place(
        canvas_w: f64,
        canvas_h: f64,
        page_w: f64,
        page_h: f64,
        zoom: Zoom,
        pan: (f64, f64),
    ) -> Self {
        let scale = match zoom {
            Zoom::Fit => Self::fit_scale(canvas_w, canvas_h, page_w, page_h),
            Zoom::FitWidth if page_w > 0.0 => canvas_w.max(1.0) / page_w,
            Zoom::FitWidth => 1.0,
            Zoom::Scale(s) => s,
        };
        let (x, pan_x, max_pan_x) = axis(canvas_w, page_w * scale, pan.0);
        let (y, pan_y, max_pan_y) = axis(canvas_h, page_h * scale, pan.1);
        Self {
            x,
            y,
            scale,
            page_w,
            page_h,
            pan_x,
            pan_y,
            max_pan_x,
            max_pan_y,
            offset: (0.0, 0.0),
        }
    }

    /// On-screen width of the page, in logical pixels.
    pub fn width(&self) -> f64 {
        self.page_w * self.scale
    }

    /// On-screen height of the page, in logical pixels.
    pub fn height(&self) -> f64 {
        self.page_h * self.scale
    }

    /// Whether widget point `(wx, wy)` falls on the page (not in the margin
    /// around it).
    pub fn contains(&self, wx: f64, wy: f64) -> bool {
        wx >= self.x && wy >= self.y && wx <= self.x + self.width() && wy <= self.y + self.height()
    }

    /// Widget coordinates → PDF points (top-left origin), clamped to the page.
    pub fn to_page(self, wx: f64, wy: f64) -> (f64, f64) {
        let px = ((wx - self.x) / self.scale).clamp(0.0, self.page_w);
        let py = ((wy - self.y) / self.scale).clamp(0.0, self.page_h);
        (px, py)
    }

    /// The pan that keeps the page point under widget position `(wx, wy)`
    /// in place after changing the scale to `new_scale`.
    pub fn pan_for_zoom(self, wx: f64, wy: f64, new_scale: f64) -> (f64, f64) {
        let px = (wx - self.x) / self.scale + self.offset.0;
        let py = (wy - self.y) / self.scale + self.offset.1;
        (px * new_scale - wx, py * new_scale - wy)
    }

    /// The pan that brings page point `(px, py)` (rotated, as shown) to
    /// widget position `(wx, wy)`.
    pub fn pan_to(self, (px, py): (f64, f64), (wx, wy): (f64, f64)) -> (f64, f64) {
        (
            (px + self.offset.0) * self.scale - wx,
            (py + self.offset.1) * self.scale - wy,
        )
    }

    /// The visible part of the page in page-logical pixels
    /// (`x0, y0, x1, y1`, relative to the page's top-left corner).
    pub fn visible(&self, canvas_w: f64, canvas_h: f64) -> (f64, f64, f64, f64) {
        (
            (-self.x).max(0.0),
            (-self.y).max(0.0),
            (canvas_w - self.x).min(self.width()),
            (canvas_h - self.y).min(self.height()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fit(w: f64, h: f64, pw: f64, ph: f64) -> PageLayout {
        PageLayout::place(w, h, pw, ph, Zoom::Fit, (0.0, 0.0))
    }

    #[test]
    fn fits_portrait_page_by_height() {
        let l = fit(1000.0, 800.0, 612.0, 792.0);
        assert!((l.height() - 800.0).abs() < 1e-6);
        assert!(l.width() < 1000.0);
        assert!((l.x + l.width() / 2.0 - 500.0).abs() <= 0.5);
        assert_eq!((l.max_pan_x, l.max_pan_y), (0.0, 0.0));
    }

    #[test]
    fn fits_landscape_page_by_width() {
        let l = fit(600.0, 1000.0, 842.0, 595.0);
        assert!((l.width() - 600.0).abs() < 1e-6);
    }

    #[test]
    fn converts_and_clamps() {
        let l = fit(1000.0, 1000.0, 500.0, 500.0);
        let (px, py) = l.to_page(l.x + l.width() / 2.0, l.y + l.height() / 2.0);
        assert!((px - 250.0).abs() < 1e-6 && (py - 250.0).abs() < 1e-6);
        assert_eq!(l.to_page(-50.0, 5000.0), (0.0, 500.0));
        assert!(l.contains(l.x + 1.0, l.y + 1.0));
        assert!(!l.contains(l.x - 1.0, l.y));
    }

    #[test]
    fn tiny_canvas_does_not_panic() {
        let l = fit(0.0, 0.0, 612.0, 792.0);
        assert!(l.scale > 0.0);
    }

    #[test]
    fn zoomed_page_pans_and_clamps() {
        // 500 pt page at 4x = 2000 px in an 800 px canvas.
        let l = PageLayout::place(800.0, 800.0, 500.0, 500.0, Zoom::Scale(4.0), (0.0, 0.0));
        assert_eq!((l.x, l.y), (0.0, 0.0));
        assert_eq!(l.max_pan_x, 2000.0 - 800.0);

        let l = PageLayout::place(800.0, 800.0, 500.0, 500.0, Zoom::Scale(4.0), (1e9, -50.0));
        assert_eq!(l.pan_x, l.max_pan_x);
        assert_eq!(l.pan_y, 0.0);
        // Scrolled to the far right: the page's right edge meets the canvas edge.
        assert_eq!(l.x + l.width(), 800.0);
    }

    #[test]
    fn fit_width_fills_the_width_and_scrolls_vertically() {
        let l = PageLayout::place(800.0, 600.0, 612.0, 792.0, Zoom::FitWidth, (0.0, 0.0));
        assert_eq!((l.x, l.width()), (0.0, 800.0));
        assert_eq!(l.y, 0.0);
        assert!(l.max_pan_y > 0.0);
        assert_eq!(l.max_pan_x, 0.0);

        // A landscape page that fits by width stays vertically centred.
        let l = PageLayout::place(800.0, 600.0, 842.0, 595.0, Zoom::FitWidth, (0.0, 0.0));
        assert_eq!(l.width(), 800.0);
        assert_eq!(l.max_pan_y, 0.0);
        assert!(l.y > 0.0);
    }

    #[test]
    fn small_zoom_is_centred() {
        let l = PageLayout::place(800.0, 800.0, 500.0, 500.0, Zoom::Scale(0.5), (300.0, 300.0));
        assert_eq!((l.x, l.y), (275.0, 275.0));
        assert_eq!((l.pan_x, l.pan_y), (0.0, 0.0));
    }

    #[test]
    fn zoom_keeps_anchor_in_place() {
        let before = PageLayout::place(800.0, 800.0, 500.0, 500.0, Zoom::Scale(2.0), (100.0, 50.0));
        let (wx, wy) = (400.0, 300.0);
        let point = before.to_page(wx, wy);
        let pan = before.pan_for_zoom(wx, wy, 3.0);
        let after = PageLayout::place(800.0, 800.0, 500.0, 500.0, Zoom::Scale(3.0), pan);
        let moved = after.to_page(wx, wy);
        assert!((point.0 - moved.0).abs() < 0.5 && (point.1 - moved.1).abs() < 0.5);
    }

    #[test]
    fn visible_region() {
        let l = PageLayout::place(800.0, 600.0, 500.0, 500.0, Zoom::Scale(4.0), (500.0, 300.0));
        let (x0, y0, x1, y1) = l.visible(800.0, 600.0);
        assert_eq!((x1 - x0, y1 - y0), (800.0, 600.0));
        assert_eq!(x0, 500.0);
    }

    #[test]
    fn spreads_are_placed_side_by_side() {
        // Two A4 pages fitted into 1000 × 600: the spread's height fits.
        let a4 = (595.0, 842.0);
        let (left, right) = place_spread(1000.0, 600.0, a4, a4, Zoom::Fit, (0.0, 0.0));
        let scale = 600.0 / 842.0;
        assert!((left.scale - scale).abs() < 1e-9);
        assert_eq!(left.scale, right.scale);
        assert!((right.x - (left.x + (595.0 + SPREAD_GAP) * scale)).abs() < 1e-9);
        assert_eq!(left.y, right.y);
        // Centred as a whole.
        let spread_w = (2.0 * 595.0 + SPREAD_GAP) * scale;
        assert!((left.x - ((1000.0 - spread_w) / 2.0).round()).abs() < 1e-9);
        // A smaller page is centred vertically next to a larger one.
        let (_, small) = place_spread(1000.0, 600.0, a4, (595.0, 421.0), Zoom::Fit, (0.0, 0.0));
        assert_eq!(small.offset, (595.0 + SPREAD_GAP, 210.5));
        // Zooming keeps the point under the pointer on the right page.
        let (_, right) = place_spread(1000.0, 600.0, a4, a4, Zoom::Scale(2.0), (300.0, 100.0));
        let (wx, wy) = (500.0, 300.0);
        let point = right.to_page(wx, wy);
        let pan = right.pan_for_zoom(wx, wy, 3.0);
        let (_, zoomed) = place_spread(1000.0, 600.0, a4, a4, Zoom::Scale(3.0), pan);
        let after = zoomed.to_page(wx, wy);
        assert!((after.0 - point.0).abs() < 0.5 && (after.1 - point.1).abs() < 0.5);
    }

    #[test]
    fn zoom_steps() {
        assert_eq!(step(1.0, true), 1.1);
        assert_eq!(step(1.0, false), 0.9);
        assert_eq!(step(1.03, true), 1.1);
        assert_eq!(step(0.8, true), 0.9);
        assert_eq!(step(0.8, false), 0.75);
        assert_eq!(step(8.0, true), MAX_SCALE);
        assert_eq!(step(0.1, false), MIN_SCALE);
    }
}
