//! Page rotation in 90° steps, applied on top of the PDF's own rotation.
//!
//! Rotated coordinates are the ones on screen; page coordinates are the
//! unrotated PDF points poppler works with (top-left origin).

use gtk::cairo::Matrix;

/// A clockwise rotation in degrees, always 0, 90, 180 or 270.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rotation(u16);

impl Rotation {
    /// `degrees` clockwise, rounded to a quarter turn (a PDF's `/Rotate`).
    pub fn from_degrees(degrees: i64) -> Self {
        let quarters = (degrees as f64 / 90.0).round() as i64;
        Self((quarters.rem_euclid(4) * 90) as u16)
    }

    /// Rotated by a further 90°, clockwise or counter-clockwise.
    pub fn turned(self, clockwise: bool) -> Self {
        Self((self.0 + if clockwise { 90 } else { 270 }) % 360)
    }

    pub fn degrees(self) -> u16 {
        self.0
    }

    /// Whether width and height are swapped on screen (90° or 270°).
    fn quarter_turned(self) -> bool {
        self.0 % 180 == 90
    }

    /// Size on screen of a `w` × `h` page.
    pub fn size(self, w: f64, h: f64) -> (f64, f64) {
        if self.quarter_turned() {
            (h, w)
        } else {
            (w, h)
        }
    }

    /// Rotated point → page point, for a `w` × `h` (unrotated) page.
    pub fn to_page(self, rx: f64, ry: f64, w: f64, h: f64) -> (f64, f64) {
        match self.0 {
            90 => (ry, h - rx),
            180 => (w - rx, h - ry),
            270 => (w - ry, rx),
            _ => (rx, ry),
        }
    }

    /// Page point → rotated (on-screen) point, for a `w` × `h` page.
    pub fn apply(self, px: f64, py: f64, w: f64, h: f64) -> (f64, f64) {
        self.matrix(w, h).transform_point(px, py)
    }

    /// Affine transform page → rotated space for a `w` × `h` page.
    pub fn matrix(self, w: f64, h: f64) -> Matrix {
        match self.0 {
            90 => Matrix::new(0.0, 1.0, -1.0, 0.0, h, 0.0),
            180 => Matrix::new(-1.0, 0.0, 0.0, -1.0, w, h),
            270 => Matrix::new(0.0, -1.0, 1.0, 0.0, 0.0, w),
            _ => Matrix::identity(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turning_cycles() {
        let r = Rotation::default();
        assert_eq!(r.turned(true).degrees(), 90);
        assert_eq!(r.turned(false).degrees(), 270);
        assert_eq!(r.turned(true).turned(true).turned(true).turned(true), r);
        assert_eq!(r.turned(true).turned(false), r);
    }

    #[test]
    fn size_swaps_on_quarter_turns() {
        let r = Rotation::default();
        assert_eq!(r.size(600.0, 800.0), (600.0, 800.0));
        assert_eq!(r.turned(true).size(600.0, 800.0), (800.0, 600.0));
        assert_eq!(
            r.turned(true).turned(true).size(600.0, 800.0),
            (600.0, 800.0)
        );
    }

    #[test]
    fn matrix_and_inverse_agree() {
        let (w, h) = (600.0, 800.0);
        let mut r = Rotation::default();
        for _ in 0..4 {
            let (rw, rh) = r.size(w, h);
            for (px, py) in [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h), (123.0, 456.0)] {
                let (rx, ry) = r.apply(px, py, w, h);
                // Corners land inside the rotated page …
                assert!(
                    (0.0..=rw).contains(&rx) && (0.0..=rh).contains(&ry),
                    "{r:?}"
                );
                // … and map back to where they came from.
                let back = r.to_page(rx, ry, w, h);
                assert!(
                    (back.0 - px).abs() < 1e-9 && (back.1 - py).abs() < 1e-9,
                    "{r:?}"
                );
            }
            r = r.turned(true);
        }
    }

    #[test]
    fn apply_inverts_to_page() {
        let r = Rotation::default().turned(false);
        let (rx, ry) = r.apply(100.0, 200.0, 600.0, 800.0);
        assert_eq!(r.to_page(rx, ry, 600.0, 800.0), (100.0, 200.0));
    }

    #[test]
    fn clockwise_moves_top_left_to_top_right() {
        let r = Rotation::default().turned(true);
        assert_eq!(r.apply(0.0, 0.0, 600.0, 800.0), (800.0, 0.0));
    }
}
