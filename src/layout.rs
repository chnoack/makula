//! Pure geometry: where the page sits inside the canvas.

/// Space between the page and the canvas edge, in logical pixels.
pub const MARGIN: f64 = 28.0;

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
}

impl PageLayout {
    /// Fit a page of `page_w` × `page_h` points into a canvas, centred, keeping
    /// the aspect ratio.
    pub fn fit(canvas_w: f64, canvas_h: f64, page_w: f64, page_h: f64) -> Self {
        let avail_w = (canvas_w - 2.0 * MARGIN).max(1.0);
        let avail_h = (canvas_h - 2.0 * MARGIN).max(1.0);
        let scale = if page_w > 0.0 && page_h > 0.0 {
            (avail_w / page_w).min(avail_h / page_h)
        } else {
            1.0
        };
        let w = page_w * scale;
        let h = page_h * scale;
        Self {
            x: ((canvas_w - w) / 2.0).round(),
            y: ((canvas_h - h) / 2.0).round(),
            scale,
            page_w,
            page_h,
        }
    }

    pub fn width(&self) -> f64 {
        self.page_w * self.scale
    }

    pub fn height(&self) -> f64 {
        self.page_h * self.scale
    }

    pub fn contains(&self, wx: f64, wy: f64) -> bool {
        wx >= self.x && wy >= self.y && wx <= self.x + self.width() && wy <= self.y + self.height()
    }

    /// Widget coordinates → PDF points (top-left origin), clamped to the page.
    pub fn to_page(self, wx: f64, wy: f64) -> (f64, f64) {
        let px = ((wx - self.x) / self.scale).clamp(0.0, self.page_w);
        let py = ((wy - self.y) / self.scale).clamp(0.0, self.page_h);
        (px, py)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_portrait_page_by_height() {
        let l = PageLayout::fit(1000.0, 800.0, 612.0, 792.0);
        assert!((l.height() - (800.0 - 2.0 * MARGIN)).abs() < 1e-6);
        assert!(l.width() < 1000.0);
        assert!((l.x + l.width() / 2.0 - 500.0).abs() <= 0.5);
    }

    #[test]
    fn fits_landscape_page_by_width() {
        let l = PageLayout::fit(600.0, 1000.0, 842.0, 595.0);
        assert!((l.width() - (600.0 - 2.0 * MARGIN)).abs() < 1e-6);
    }

    #[test]
    fn converts_and_clamps() {
        let l = PageLayout::fit(1000.0, 1000.0, 500.0, 500.0);
        let (px, py) = l.to_page(l.x + l.width() / 2.0, l.y + l.height() / 2.0);
        assert!((px - 250.0).abs() < 1e-6 && (py - 250.0).abs() < 1e-6);
        assert_eq!(l.to_page(-50.0, 5000.0), (0.0, 500.0));
        assert!(l.contains(l.x + 1.0, l.y + 1.0));
        assert!(!l.contains(l.x - 1.0, l.y));
    }

    #[test]
    fn tiny_canvas_does_not_panic() {
        let l = PageLayout::fit(0.0, 0.0, 612.0, 792.0);
        assert!(l.scale > 0.0);
    }
}
