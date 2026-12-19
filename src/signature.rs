//! Your handwritten signature: drawn once, or taken from a picture, kept
//! for later documents, and placed on pages in the ink chosen.
//!
//! A drawn signature is strokes scaled to fit a box from 0 to 1 each way,
//! drawn the same way on screen (cairo) and in the saved file (PDF path
//! operators), so both look alike. A picture's signature is how much ink
//! covers each of its pixels, the paper left out: a mask the ink is
//! painted through, on screen and as the soft mask of an image in the
//! file.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{cairo, gdk, glib};

use crate::rotation::Rotation;

/// Strokes, each a list of points.
pub type Strokes = Vec<Vec<(f64, f64)>>;

/// How much ink covers each pixel of a picture, from 0 to 255, row by row
/// from the top.
#[derive(Debug, PartialEq, Eq)]
pub struct Coverage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// What a signature is made of.
#[derive(Debug, Clone, PartialEq)]
pub enum Ink {
    /// Drawn on the pad: strokes of points from (0, 0) at the top left to
    /// (1, 1) at the bottom right of the box around them all.
    Strokes(Strokes),
    /// Taken from a picture.
    Picture(Arc<Coverage>),
}

/// A signature, and the shape of the box around it.
#[derive(Debug, Clone, PartialEq)]
pub struct Signature {
    pub ink: Ink,
    /// The box's width divided by its height.
    pub aspect: f64,
}

/// Pictures are kept at most this big, in pixels: sharp enough printed at
/// any size a signature is.
const MAX_PICTURE: (usize, usize) = (1200, 600);

/// Width a signature is placed at by a click, in points, until one is
/// given another size: about 5 cm.
pub const PLACED_WIDTH: f64 = 140.0;

/// The narrowest a signature is made, in points.
const MIN_WIDTH: f64 = 20.0;

/// Drags shorter than this, in points, are clicks: the signature is
/// placed at its usual size.
const MIN_DRAG: f64 = 8.0;

/// The ink colors offered, the default (blue, like a pen) first.
pub const INKS: [(&str, [f64; 3]); 2] = [("Blue", [0.08, 0.2, 0.55]), ("Black", [0.1, 0.1, 0.1])];

/// The first line of the file a signature is kept in.
const HEADER: &str = "makula signature 1";

impl Signature {
    /// The signature drawn as `strokes` (in any units, y downwards), or
    /// `None` if nothing was drawn.
    pub fn from_drawing(strokes: &[Vec<(f64, f64)>]) -> Option<Signature> {
        let points = || strokes.iter().flatten();
        let first = points().next()?;
        let (mut x1, mut y1, mut x2, mut y2) = (first.0, first.1, first.0, first.1);
        for &(x, y) in points() {
            (x1, y1, x2, y2) = (x1.min(x), y1.min(y), x2.max(x), y2.max(y));
        }
        // A dot or a straight line still gets a box of some size.
        let (w, h) = ((x2 - x1).max(1.0), (y2 - y1).max(1.0));
        let strokes = strokes
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.iter()
                    .map(|&(x, y)| ((x - x1) / w, (y - y1) / h))
                    .collect()
            })
            .collect();
        Some(Signature {
            ink: Ink::Strokes(strokes),
            aspect: (w / h).clamp(0.2, 20.0),
        })
    }

    /// The signature in a picture of `width` × `height` pixels, `pixels`
    /// as cairo's ARGB32 (premultiplied, native-endian) has them: its
    /// darkness as ink, the paper around it transparent and cropped off.
    pub fn from_picture(width: usize, height: usize, pixels: &[u8]) -> Result<Signature, String> {
        let coverage = Coverage::of_picture(width, height, pixels)?;
        let aspect = coverage.width as f64 / coverage.height as f64;
        Ok(Signature {
            ink: Ink::Picture(Arc::new(coverage)),
            aspect,
        })
    }

    /// The signature in the picture file `file` (PNG, JPEG, …).
    pub fn from_picture_file(file: &gtk::gio::File) -> Result<Signature, String> {
        let texture = gdk::Texture::from_file(file).map_err(|e| e.message().to_owned())?;
        let (width, height) = (texture.width() as usize, texture.height() as usize);
        let mut pixels = vec![0; width * height * 4];
        texture.download(&mut pixels, width * 4);
        Signature::from_picture(width, height, &pixels)
    }

    /// The largest area of the signature's shape inside `rect` (`[x1, y1,
    /// x2, y2]`), centered in it.
    pub fn fit(&self, [x1, y1, x2, y2]: [f64; 4]) -> [f64; 4] {
        let (w, h) = (x2 - x1, y2 - y1);
        let (fw, fh) = if w / h > self.aspect {
            (h * self.aspect, h)
        } else {
            (w, w / self.aspect)
        };
        let (cx, cy) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0);
        [cx - fw / 2.0, cy - fh / 2.0, cx + fw / 2.0, cy + fh / 2.0]
    }

    /// Where a click at `center` places it on a page of `size`: at
    /// `width` (or narrower, on a small page), kept on the page.
    pub fn placed_at(&self, (cx, cy): (f64, f64), width: f64, (pw, ph): (f64, f64)) -> [f64; 4] {
        let w = width.min(pw * 0.8).min(ph * 0.8 * self.aspect);
        let h = w / self.aspect;
        let x = (cx - w / 2.0).clamp(0.0, (pw - w).max(0.0));
        let y = (cy - h / 2.0).clamp(0.0, (ph - h).max(0.0));
        [x, y, x + w, y + h]
    }

    /// Where it goes for a drag from `a` to `b` on a page of `size`:
    /// fitted into the area dragged, or, for a click, around `b` at
    /// `width`.
    pub fn placed(&self, a: (f64, f64), b: (f64, f64), width: f64, size: (f64, f64)) -> [f64; 4] {
        let area = [a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1)];
        if area[2] - area[0] < MIN_DRAG || area[3] - area[1] < MIN_DRAG {
            self.placed_at(b, width, size)
        } else {
            self.fit(area)
        }
    }

    /// The text drawn strokes are kept as: a header, their aspect, and a
    /// line per stroke.
    pub fn to_text(strokes: &Strokes, aspect: f64) -> String {
        let mut text = format!("{HEADER}\naspect {aspect:.4}\n");
        for stroke in strokes {
            let points: Vec<String> = stroke
                .iter()
                .map(|(x, y)| format!("{x:.4},{y:.4}"))
                .collect();
            text.push_str(&points.join(" "));
            text.push('\n');
        }
        text
    }

    pub fn from_text(text: &str) -> Option<Signature> {
        let mut lines = text.lines();
        if lines.next()? != HEADER {
            return None;
        }
        let aspect: f64 = lines.next()?.strip_prefix("aspect ")?.parse().ok()?;
        if !(0.2..=20.0).contains(&aspect) {
            return None;
        }
        let mut strokes = Vec::new();
        for line in lines.filter(|l| !l.trim().is_empty()) {
            let stroke = line
                .split_whitespace()
                .map(|point| {
                    let (x, y) = point.split_once(',')?;
                    let (x, y): (f64, f64) = (x.parse().ok()?, y.parse().ok()?);
                    ((-0.01..=1.01).contains(&x) && (-0.01..=1.01).contains(&y)).then_some((x, y))
                })
                .collect::<Option<Vec<_>>>()?;
            strokes.push(stroke);
        }
        (!strokes.is_empty()).then_some(Signature {
            ink: Ink::Strokes(strokes),
            aspect,
        })
    }

    /// A picture's signature as kept: a PNG of black ink, transparent
    /// where there is none.
    pub fn to_png(coverage: &Coverage) -> Vec<u8> {
        let pixels: Vec<u8> = coverage.data.iter().flat_map(|&a| [0, 0, 0, a]).collect();
        let texture = gdk::MemoryTexture::new(
            coverage.width as i32,
            coverage.height as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(pixels),
            coverage.width * 4,
        );
        texture.save_to_png_bytes().to_vec()
    }

    pub fn from_png(bytes: &[u8]) -> Option<Signature> {
        let texture = gdk::Texture::from_bytes(&glib::Bytes::from(bytes)).ok()?;
        let (width, height) = (texture.width() as usize, texture.height() as usize);
        if width == 0 || height == 0 || width > MAX_PICTURE.0 || height > MAX_PICTURE.1 {
            return None;
        }
        let mut pixels = vec![0; width * height * 4];
        texture.download(&mut pixels, width * 4);
        let data = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&p| (u32::from_ne_bytes(p) >> 24) as u8)
            .collect();
        Some(Signature {
            ink: Ink::Picture(Arc::new(Coverage {
                width,
                height,
                data,
            })),
            aspect: width as f64 / height as f64,
        })
    }

    /// Where drawn strokes are kept: `$XDG_DATA_HOME/makula/signature`;
    /// a picture's signature beside them, as `signature.png`.
    fn paths() -> (PathBuf, PathBuf) {
        let folder = glib::user_data_dir().join("makula");
        (folder.join("signature"), folder.join("signature.png"))
    }

    /// The signature kept, if there is one.
    pub fn load() -> Option<Signature> {
        let (strokes, picture) = Signature::paths();
        std::fs::read_to_string(strokes)
            .ok()
            .and_then(|text| Signature::from_text(&text))
            .or_else(|| Signature::from_png(&std::fs::read(picture).ok()?))
    }

    /// Keep it for later, readable only by you, in place of the one kept.
    pub fn store(&self) -> Result<(), String> {
        let (strokes, picture) = Signature::paths();
        let (path, other, bytes) = match &self.ink {
            Ink::Strokes(s) => (
                strokes,
                picture,
                Signature::to_text(s, self.aspect).into_bytes(),
            ),
            Ink::Picture(coverage) => (picture, strokes, Signature::to_png(coverage)),
        };
        let folder = path.parent().expect("a folder");
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        let temp = folder.join(format!(".signature-{}", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let result = options
            .open(&temp)
            .and_then(|mut file| std::io::Write::write_all(&mut file, &bytes))
            .and_then(|()| std::fs::rename(&temp, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        } else {
            let _ = std::fs::remove_file(other);
        }
        result.map_err(|e| e.to_string())
    }
}

impl Coverage {
    /// The ink in a picture (see `Signature::from_picture`). The paper is
    /// the picture's typical brightness, the ink its darkest: what is as
    /// light as the paper, or nearly, is left out, what is nearly as dark
    /// as the ink is fully covered, and what lies between is partly.
    fn of_picture(width: usize, height: usize, pixels: &[u8]) -> Result<Coverage, String> {
        if width == 0 || height == 0 || pixels.len() < width * height * 4 {
            return Err("The picture is empty".into());
        }
        // Brightness on white paper, where the picture is transparent.
        let light: Vec<u8> = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .take(width * height)
            .map(|&p| {
                let argb = u32::from_ne_bytes(p);
                let clear = 255 - (argb >> 24);
                let [r, g, b] = [16, 8, 0].map(|shift| ((argb >> shift) & 0xff) + clear);
                ((299 * r + 587 * g + 114 * b) / 1000).min(255) as u8
            })
            .collect();
        let mut sorted = light.clone();
        sorted.sort_unstable();
        let paper = f64::from(sorted[sorted.len() / 2]);
        let ink = f64::from(sorted[sorted.len() / 100]);
        if paper - ink < 40.0 {
            return Err("There is no signature to see in the picture".into());
        }
        let none = paper - 0.4 * (paper - ink);
        let full = ink + 0.2 * (paper - ink);
        let cover: Vec<u8> = light
            .iter()
            .map(|&l| ((none - f64::from(l)) / (none - full) * 255.0).clamp(0.0, 255.0) as u8)
            .collect();

        // Cropped to the ink, with a little room around it.
        let inked = |i: usize| cover[i] >= 32;
        let rows: Vec<usize> = (0..height)
            .filter(|&y| (0..width).any(|x| inked(y * width + x)))
            .collect();
        let columns: Vec<usize> = (0..width)
            .filter(|&x| (0..height).any(|y| inked(y * width + x)))
            .collect();
        let (Some(&top), Some(&bottom), Some(&left), Some(&right)) =
            (rows.first(), rows.last(), columns.first(), columns.last())
        else {
            return Err("There is no signature to see in the picture".into());
        };
        let (x1, y1) = (left.saturating_sub(2), top.saturating_sub(2));
        let (x2, y2) = ((right + 3).min(width), (bottom + 3).min(height));

        // Made smaller, if it is big, by averaging squares of pixels.
        let (w, h) = (x2 - x1, y2 - y1);
        let step = w
            .div_ceil(MAX_PICTURE.0)
            .max(h.div_ceil(MAX_PICTURE.1))
            .max(1);
        let (cw, ch) = (w.div_ceil(step), h.div_ceil(step));
        let mut data = Vec::with_capacity(cw * ch);
        for cy in 0..ch {
            for cx in 0..cw {
                let (mut sum, mut n) = (0usize, 0usize);
                for y in (y1 + cy * step)..(y1 + (cy + 1) * step).min(y2) {
                    for x in (x1 + cx * step)..(x1 + (cx + 1) * step).min(x2) {
                        sum += usize::from(cover[y * width + x]);
                        n += 1;
                    }
                }
                data.push((sum / n.max(1)) as u8);
            }
        }
        Ok(Coverage {
            width: cw,
            height: ch,
            data,
        })
    }

    /// As a cairo mask.
    fn surface(&self) -> Option<cairo::ImageSurface> {
        let stride = cairo::Format::A8.stride_for_width(self.width as u32).ok()? as usize;
        let mut bytes = vec![0; stride * self.height];
        for (row, line) in self.data.chunks_exact(self.width).enumerate() {
            bytes[row * stride..row * stride + self.width].copy_from_slice(line);
        }
        cairo::ImageSurface::create_for_data(
            bytes,
            cairo::Format::A8,
            self.width as i32,
            self.height as i32,
            stride as i32,
        )
        .ok()
    }
}

thread_local! {
    /// The cairo mask of the picture drawn last, so redrawing it (as it
    /// follows the pointer, say) does not make it anew.
    static MASK: RefCell<Option<(Arc<Coverage>, cairo::ImageSurface)>> = const { RefCell::new(None) };
}

/// The corners of `rect`: top left, top right, bottom right, bottom left.
pub fn corners([x1, y1, x2, y2]: [f64; 4]) -> [(f64, f64); 4] {
    [(x1, y1), (x2, y1), (x2, y2), (x1, y2)]
}

/// `rect` moved by `(dx, dy)`, kept on a page of `size`.
pub fn moved([x1, y1, x2, y2]: [f64; 4], (dx, dy): (f64, f64), (pw, ph): (f64, f64)) -> [f64; 4] {
    let (w, h) = (x2 - x1, y2 - y1);
    let x = (x1 + dx).clamp(0.0, (pw - w).max(0.0));
    let y = (y1 + dy).clamp(0.0, (ph - h).max(0.0));
    [x, y, x + w, y + h]
}

/// `rect` with its corner `corner` (see `corners`) dragged to `to`, the
/// opposite corner staying put, its shape kept, and kept on a page of
/// `size`.
pub fn resized(rect: [f64; 4], corner: usize, to: (f64, f64), (pw, ph): (f64, f64)) -> [f64; 4] {
    let all = corners(rect);
    let (anchor, dragged) = (all[(corner + 2) % 4], all[corner % 4]);
    let aspect = (rect[2] - rect[0]) / (rect[3] - rect[1]).max(f64::EPSILON);
    // Which way from the anchor the corner lies: that stays so.
    let sx = if dragged.0 >= anchor.0 { 1.0 } else { -1.0 };
    let sy = if dragged.1 >= anchor.1 { 1.0 } else { -1.0 };
    // As far along the diagonal as the pointer is.
    let (dx, dy) = (dragged.0 - anchor.0, dragged.1 - anchor.1);
    let along =
        ((to.0 - anchor.0) * dx + (to.1 - anchor.1) * dy) / (dx * dx + dy * dy).max(f64::EPSILON);
    let wanted = along * dx.abs();
    let room_x = if sx > 0.0 { pw - anchor.0 } else { anchor.0 };
    let room_y = if sy > 0.0 { ph - anchor.1 } else { anchor.1 };
    let w = wanted
        .max(MIN_WIDTH)
        .min(room_x.min(room_y * aspect).max(MIN_WIDTH.min(room_x)));
    let h = w / aspect;
    let (ex, ey) = (anchor.0 + sx * w, anchor.1 + sy * h);
    [
        anchor.0.min(ex),
        anchor.1.min(ey),
        anchor.0.max(ex),
        anchor.1.max(ey),
    ]
}

/// A piece of a stroke's path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Segment {
    Move((f64, f64)),
    Line((f64, f64)),
    /// A cubic Bézier curve: two control points, then its end.
    Curve((f64, f64), (f64, f64), (f64, f64)),
}

/// The smooth path through `stroke`'s points, mapped by `at`: curves
/// through the midpoints between them, bending at each point. A single
/// point is a dot.
pub fn path(stroke: &[(f64, f64)], at: impl Fn((f64, f64)) -> (f64, f64)) -> Vec<Segment> {
    let points: Vec<(f64, f64)> = stroke.iter().map(|&p| at(p)).collect();
    let Some(&first) = points.first() else {
        return Vec::new();
    };
    let mut path = vec![Segment::Move(first)];
    match points.len() {
        1 => path.push(Segment::Line((first.0 + 0.01, first.1))),
        2 => path.push(Segment::Line(points[1])),
        n => {
            let mut from = first;
            for i in 1..n - 1 {
                let (control, next) = (points[i], points[i + 1]);
                let to = ((control.0 + next.0) / 2.0, (control.1 + next.1) / 2.0);
                // The quadratic curve from `from` to `to` bending at
                // `control`, as a cubic one.
                let third = |a: (f64, f64)| {
                    (
                        a.0 + 2.0 / 3.0 * (control.0 - a.0),
                        a.1 + 2.0 / 3.0 * (control.1 - a.1),
                    )
                };
                path.push(Segment::Curve(third(from), third(to), to));
                from = to;
            }
            path.push(Segment::Line(points[n - 1]));
        }
    }
    path
}

/// The pen width of a signature placed `height` points high.
pub fn pen_width(height: f64) -> f64 {
    (height * 0.035).clamp(0.6, 4.0)
}

/// Where a point of a signature's box (0 to 1 each way, from its top
/// left as it is seen) lies in `rect`, in page coordinates, on a page
/// shown turned by `turn`: so that it reads upright as the page is shown.
pub fn in_rect([x1, y1, x2, y2]: [f64; 4], turn: Rotation) -> impl Fn((f64, f64)) -> (f64, f64) {
    let (w, h) = (x2 - x1, y2 - y1);
    // As `Rotation::to_page` turns a point seen back onto the page.
    move |(u, v)| match turn.degrees() {
        90 => (x1 + v * w, y2 - u * h),
        180 => (x2 - u * w, y2 - v * h),
        270 => (x2 - v * w, y1 + u * h),
        _ => (x1 + u * w, y1 + v * h),
    }
}

/// The size `rect` (in page coordinates) is seen at on a page shown
/// turned by `turn`.
pub fn seen_size([x1, y1, x2, y2]: [f64; 4], turn: Rotation) -> (f64, f64) {
    turn.size(x2 - x1, y2 - y1)
}

/// Draw `ink` into `rect`, upright on a page shown turned by `turn`, in
/// the current cairo coordinates (the page's), in `color` at `alpha`.
pub fn draw(
    cr: &cairo::Context,
    ink: &Ink,
    rect: [f64; 4],
    turn: Rotation,
    color: [f64; 3],
    alpha: f64,
) {
    let [r, g, b] = color;
    let at = in_rect(rect, turn);
    let strokes = match ink {
        Ink::Strokes(strokes) => strokes,
        Ink::Picture(coverage) => {
            let surface = MASK.with_borrow_mut(|last| {
                if let Some((drawn, surface)) = last
                    && Arc::ptr_eq(drawn, coverage)
                {
                    return Some(surface.clone());
                }
                let surface = coverage.surface()?;
                *last = Some((coverage.clone(), surface.clone()));
                Some(surface)
            });
            let Some(surface) = surface else {
                return;
            };
            // The picture's pixels onto the page, turned as the box is.
            let origin = at((0.0, 0.0));
            let (right, down) = (at((1.0, 0.0)), at((0.0, 1.0)));
            let (pw, ph) = (coverage.width as f64, coverage.height as f64);
            cr.save().ok();
            cr.transform(cairo::Matrix::new(
                (right.0 - origin.0) / pw,
                (right.1 - origin.1) / pw,
                (down.0 - origin.0) / ph,
                (down.1 - origin.1) / ph,
                origin.0,
                origin.1,
            ));
            cr.set_source_rgba(r, g, b, alpha);
            cr.mask_surface(&surface, 0.0, 0.0).ok();
            cr.restore().ok();
            return;
        }
    };
    cr.save().ok();
    cr.set_source_rgba(r, g, b, alpha);
    stroke(cr, strokes, at, pen_width(seen_size(rect, turn).1));
    cr.restore().ok();
}

/// Stroke `strokes`, their points mapped by `at`, `width` wide and
/// rounded, with the current cairo source.
pub fn stroke(
    cr: &cairo::Context,
    strokes: &[Vec<(f64, f64)>],
    at: impl Fn((f64, f64)) -> (f64, f64),
    width: f64,
) {
    cr.save().ok();
    cr.set_line_width(width);
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    for points in strokes {
        cr.new_path();
        for segment in path(points, &at) {
            match segment {
                Segment::Move((x, y)) => cr.move_to(x, y),
                Segment::Line((x, y)) => cr.line_to(x, y),
                Segment::Curve(a, b, c) => cr.curve_to(a.0, a.1, b.0, b.1, c.0, c.1),
            }
        }
        cr.stroke().ok();
    }
    cr.restore().ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Signature {
        Signature::from_drawing(&[
            vec![(10.0, 50.0), (30.0, 10.0), (50.0, 50.0)],
            vec![(60.0, 30.0)],
            vec![],
        ])
        .unwrap()
    }

    #[test]
    fn a_drawing_is_scaled_to_its_box() {
        let signature = sample();
        assert_eq!(
            signature.ink,
            Ink::Strokes(vec![
                vec![(0.0, 1.0), (0.4, 0.0), (0.8, 1.0)],
                vec![(1.0, 0.5)]
            ])
        );
        assert_eq!(signature.aspect, 50.0 / 40.0);
        assert_eq!(Signature::from_drawing(&[vec![]]), None);
        assert_eq!(Signature::from_drawing(&[]), None);
    }

    #[test]
    fn it_is_kept_as_text_and_read_back() {
        let signature = sample();
        let Ink::Strokes(strokes) = &signature.ink else {
            panic!("strokes");
        };
        let text = Signature::to_text(strokes, signature.aspect);
        assert_eq!(Signature::from_text(&text), Some(signature));
        assert_eq!(
            Signature::from_text("something else\naspect 2\n0,0\n"),
            None
        );
        assert_eq!(
            Signature::from_text("makula signature 1\naspect 2\n0,0 5,5\n"),
            None,
            "points out of the box"
        );
        assert_eq!(Signature::from_text("makula signature 1\naspect 2\n"), None);
    }

    #[test]
    fn it_fits_into_an_area_and_is_placed_on_the_page() {
        let signature = Signature {
            ink: Ink::Strokes(vec![vec![(0.0, 0.0)]]),
            aspect: 2.0,
        };
        // Wider than the signature: as high as the area, centered.
        assert_eq!(
            signature.fit([0.0, 0.0, 100.0, 20.0]),
            [30.0, 0.0, 70.0, 20.0]
        );
        // Higher: as wide.
        assert_eq!(
            signature.fit([0.0, 0.0, 40.0, 100.0]),
            [0.0, 40.0, 40.0, 60.0]
        );
        // A click: centered on it, at the usual width.
        assert_eq!(
            signature.placed_at((300.0, 400.0), PLACED_WIDTH, (600.0, 800.0)),
            [230.0, 365.0, 370.0, 435.0]
        );
        // A drag: fitted into it; a short one is a click.
        assert_eq!(
            signature.placed((100.0, 20.0), (0.0, 0.0), PLACED_WIDTH, (600.0, 800.0)),
            [30.0, 0.0, 70.0, 20.0]
        );
        assert_eq!(
            signature.placed((298.0, 398.0), (300.0, 400.0), PLACED_WIDTH, (600.0, 800.0)),
            [230.0, 365.0, 370.0, 435.0]
        );
        // Near the edge: kept on the page.
        assert_eq!(
            signature.placed_at((0.0, 800.0), PLACED_WIDTH, (600.0, 800.0)),
            [0.0, 730.0, 140.0, 800.0]
        );
    }

    /// A picture `width` × `height` of light grey paper, with dark blue
    /// ink where `ink` says, as cairo's ARGB32 has it.
    fn picture(width: usize, height: usize, ink: impl Fn(usize, usize) -> bool) -> Vec<u8> {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let argb: u32 = if ink(x, y) { 0xff10_2050 } else { 0xffe8_e4dc };
                pixels.extend(argb.to_ne_bytes());
            }
        }
        pixels
    }

    #[test]
    fn a_picture_gives_its_ink_without_the_paper() {
        // A bar of ink from (20, 10) to (79, 19) on 100 × 40 of paper.
        let pixels = picture(100, 40, |x, y| {
            (20..80).contains(&x) && (10..20).contains(&y)
        });
        let signature = Signature::from_picture(100, 40, &pixels).unwrap();
        let Ink::Picture(coverage) = &signature.ink else {
            panic!("a picture");
        };
        // Cropped to the ink, two pixels of room around it.
        assert_eq!((coverage.width, coverage.height), (64, 14));
        assert_eq!(signature.aspect, 64.0 / 14.0);
        let at = |x: usize, y: usize| coverage.data[y * coverage.width + x];
        assert_eq!(at(0, 0), 0, "paper");
        assert_eq!(at(1, 7), 0, "paper");
        assert_eq!(at(2, 2), 255, "ink");
        assert_eq!(at(40, 7), 255, "ink");

        // Transparent pixels are paper too.
        let mut clear = pixels.clone();
        clear[..4].copy_from_slice(&0u32.to_ne_bytes());
        assert!(Signature::from_picture(100, 40, &clear).is_ok());

        // Nothing but paper: no signature.
        let blank = picture(50, 20, |_, _| false);
        assert!(Signature::from_picture(50, 20, &blank).is_err());
        assert!(Signature::from_picture(0, 0, &[]).is_err());
    }

    #[test]
    fn a_big_picture_is_made_smaller() {
        let pixels = picture(3000, 400, |x, y| (y / 10 + x / 10) % 3 == 0);
        let signature = Signature::from_picture(3000, 400, &pixels).unwrap();
        let Ink::Picture(coverage) = &signature.ink else {
            panic!("a picture");
        };
        assert!(coverage.width <= 1200 && coverage.height <= 600);
        assert!((signature.aspect - 3000.0 / 400.0).abs() < 0.1);
    }

    #[test]
    fn a_pictures_signature_is_kept_as_a_png() {
        let pixels = picture(60, 30, |x, y| {
            x > 10 && x < 50 && y > 5 && y < 25 && (x + y) % 4 < 2
        });
        let signature = Signature::from_picture(60, 30, &pixels).unwrap();
        let Ink::Picture(coverage) = &signature.ink else {
            panic!("a picture");
        };
        let png = Signature::to_png(coverage);
        assert!(png.starts_with(b"\x89PNG"));
        assert_eq!(Signature::from_png(&png), Some(signature));
        assert_eq!(Signature::from_png(b"not a picture"), None);
    }

    #[test]
    fn a_placed_signature_is_moved_and_resized() {
        let page = (600.0, 800.0);
        let rect = [100.0, 100.0, 200.0, 150.0];
        assert_eq!(
            moved(rect, (10.0, -20.0), page),
            [110.0, 80.0, 210.0, 130.0]
        );
        // Kept on the page.
        assert_eq!(
            moved(rect, (-500.0, 900.0), page),
            [0.0, 750.0, 100.0, 800.0]
        );

        // The bottom right corner dragged out: twice as big, from the top
        // left, still twice as wide as high.
        assert_eq!(
            resized(rect, 2, (300.0, 200.0), page),
            [100.0, 100.0, 300.0, 200.0]
        );
        // The top left corner dragged in: smaller, towards the bottom right.
        assert_eq!(
            resized(rect, 0, (160.0, 130.0), page),
            [160.0, 130.0, 200.0, 150.0]
        );
        // Dragged across the anchor: as small as it gets, not turned over.
        assert_eq!(
            resized(rect, 2, (0.0, 0.0), page),
            [100.0, 100.0, 120.0, 110.0]
        );
        // Dragged off the page: as big as fits.
        assert_eq!(
            resized(rect, 1, (900.0, -900.0), page),
            [100.0, 0.0, 400.0, 150.0]
        );
    }

    #[test]
    fn its_box_reads_upright_on_a_turned_page() {
        let (w, h) = (600.0, 800.0);
        let rect = [100.0, 200.0, 140.0, 300.0];
        for degrees in [0, 90, 180, 270] {
            let turn = Rotation::from_degrees(degrees);
            let at = in_rect(rect, turn);
            // On screen, the box's top left, top right and bottom left are
            // where they are seen.
            let seen = |p: (f64, f64)| turn.apply(p.0, p.1, w, h);
            let (tl, tr, bl) = (
                seen(at((0.0, 0.0))),
                seen(at((1.0, 0.0))),
                seen(at((0.0, 1.0))),
            );
            assert!(
                tr.0 > tl.0 && (tr.1 - tl.1).abs() < 1e-9,
                "{degrees}: right"
            );
            assert!(bl.1 > tl.1 && (bl.0 - tl.0).abs() < 1e-9, "{degrees}: down");
            // And it fills the rectangle.
            let (sw, sh) = seen_size(rect, turn);
            assert!(((tr.0 - tl.0) - sw).abs() < 1e-9 && ((bl.1 - tl.1) - sh).abs() < 1e-9);
        }
    }

    #[test]
    fn strokes_become_smooth_paths() {
        let id = |p| p;
        assert_eq!(path(&[], id), []);
        assert_eq!(
            path(&[(0.0, 0.0), (1.0, 1.0)], id),
            [Segment::Move((0.0, 0.0)), Segment::Line((1.0, 1.0))]
        );
        let curved = path(&[(0.0, 0.0), (3.0, 3.0), (6.0, 0.0)], id);
        assert_eq!(curved.len(), 3);
        assert_eq!(curved[0], Segment::Move((0.0, 0.0)));
        // Through the midpoint between the second and the third point.
        assert!(matches!(curved[1], Segment::Curve(_, _, (4.5, 1.5))));
        assert_eq!(curved[2], Segment::Line((6.0, 0.0)));
        // Mapped into an area.
        let mapped = path(
            &[(0.0, 0.0), (1.0, 1.0)],
            in_rect([10.0, 20.0, 30.0, 60.0], Rotation::default()),
        );
        assert_eq!(
            mapped,
            [Segment::Move((10.0, 20.0)), Segment::Line((30.0, 60.0))]
        );
    }
}
