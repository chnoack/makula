//! Where poppler's page coordinates (top-left origin, the page's own
//! rotation applied) lie in a page's user space (what its content uses).

use lopdf::{Document, Object, ObjectId};

use crate::rotation::Rotation;
use crate::save::{inherited, inherited_rotation};

/// Where poppler's page coordinates lie in the page's user space.
pub struct PageSpace {
    /// The crop box, `[x0, y0, x1, y1]` normalized: what poppler shows.
    crop: [f64; 4],
    /// The page's own rotation.
    rotation: Rotation,
    /// The page as poppler shows it, in points.
    size: (f64, f64),
}

impl PageSpace {
    /// The space of page `id`, which poppler renders at `size`. Fails if
    /// the page has no crop or media box to place that rendering in.
    pub fn of(doc: &Document, id: ObjectId, size: (f64, f64)) -> Result<Self, String> {
        let crop = page_box(doc, id, "CropBox")
            .or_else(|| page_box(doc, id, "MediaBox"))
            .ok_or("The page has no size")?;
        Ok(Self {
            crop,
            rotation: Rotation::from_degrees(inherited_rotation(doc, id)),
            size,
        })
    }

    /// Poppler's page point → user space point.
    pub fn to_user(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.crop;
        let (ux, uy) = self.rotation.to_page(x, y, x1 - x0, y1 - y0);
        (x0 + ux, y1 - uy)
    }

    /// A rectangle in poppler's page coordinates → user space.
    pub fn to_user_rect(&self, [x1, y1, x2, y2]: [f64; 4]) -> [f64; 4] {
        let (ax, ay) = self.to_user((x1, y1));
        let (bx, by) = self.to_user((x2, y2));
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }

    /// User space point → poppler's page point.
    pub fn to_page(&self, (x, y): (f64, f64)) -> (f64, f64) {
        let [x0, y0, x1, y1] = self.crop;
        self.rotation.apply(x - x0, y1 - y, x1 - x0, y1 - y0)
    }

    /// A rectangle in user space → poppler's page coordinates.
    pub fn to_page_rect(&self, [x1, y1, x2, y2]: [f64; 4]) -> [f64; 4] {
        let (ax, ay) = self.to_page((x1, y1));
        let (bx, by) = self.to_page((x2, y2));
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }

    /// The matrix that draws an image of the page as poppler shows it (its
    /// unit square) where the page is.
    pub fn image_matrix(&self) -> [f64; 6] {
        let (w, h) = self.size;
        // An image's origin is its bottom-left corner.
        let origin = self.to_user((0.0, h));
        let right = self.to_user((w, h));
        let up = self.to_user((0.0, 0.0));
        [
            right.0 - origin.0,
            right.1 - origin.1,
            up.0 - origin.0,
            up.1 - origin.1,
            origin.0,
            origin.1,
        ]
    }
}

/// The page box `key` of page `id`, normalized, following inheritance.
pub(crate) fn page_box(doc: &Document, id: ObjectId, key: &str) -> Option<[f64; 4]> {
    let value = inherited(doc, id, key)?;
    let array = doc.dereference(value).ok()?.1.as_array().ok()?;
    let mut numbers = [0.0; 4];
    if array.len() != 4 {
        return None;
    }
    for (number, item) in numbers.iter_mut().zip(array) {
        *number = match doc.dereference(item).ok()?.1 {
            Object::Integer(i) => *i as f64,
            Object::Real(r) => *r,
            _ => return None,
        };
    }
    let [a, b, c, d] = numbers;
    Some([a.min(c), b.min(d), a.max(c), b.max(d)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for degrees in [0, 90, 180, 270] {
            let space = PageSpace {
                crop: [100.0, 50.0, 500.0, 650.0],
                rotation: Rotation::from_degrees(degrees),
                size: Rotation::from_degrees(degrees).size(400.0, 600.0),
            };
            let point = (30.0, 70.0);
            let (x, y) = space.to_page(space.to_user(point));
            assert!(
                (x - point.0).abs() < 1e-9 && (y - point.1).abs() < 1e-9,
                "{degrees}°"
            );
        }
        let upright = PageSpace {
            crop: [100.0, 50.0, 500.0, 650.0],
            rotation: Rotation::from_degrees(0),
            size: (400.0, 600.0),
        };
        // The top-left corner shown is the crop box's top-left corner.
        assert_eq!(upright.to_user((0.0, 0.0)), (100.0, 650.0));
    }
}
