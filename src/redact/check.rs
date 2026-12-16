//! Checking a page whose text was removed under redactions, as poppler
//! sees it: nothing of its text may be left under a redaction, the
//! redactions must be filled, and the rest must look as it did.

use std::ops::Range;

use gtk::cairo;
use gtk::glib::translate::ToGlibPtr;

use super::Redaction;

/// How much of a character a redaction may cover, in points and as a share
/// of its height: more than text removal leaves.
const TOUCH: f64 = 0.5;
const TOUCH_SHARE: f64 = 0.15;
/// Pixels per point of the renders compared.
const SCALE: f64 = 2.0;
/// Pixels of a render at most (a huge page is compared at less).
const MAX_PIXELS: f64 = 8e6;
/// How far around a redaction and a removed glyph the page may change,
/// in pixels: antialiasing.
const MARGIN: f64 = 2.0;
/// Renders are compared in blocks of this many pixels square, which may
/// differ this much on average, in a channel (of 255): the edited page from
/// its control closely, the control from the original roughly (renderers
/// draw a string split in two a little differently).
const BLOCK: usize = 4;
const CLOSE: usize = 16;
const ROUGH: usize = 48;

/// Check `edited`, which is `original` with the text under `redactions`
/// removed. `control` is `original` written like `edited` (see
/// `text::Redacted::control`); `removed` are the boxes of the glyphs
/// removed (in poppler's page coordinates).
pub fn verify(
    edited: &poppler::Page,
    control: &poppler::Page,
    original: &poppler::Page,
    redactions: &[Redaction],
    removed: &[[f64; 4]],
) -> Result<(), String> {
    // Characters must keep clear of redactions. A box touching one a
    // little is a character next to it: boxes reach well beyond the ink.
    for (character, [x1, y1, x2, y2]) in characters(edited)? {
        let enough = TOUCH.max(TOUCH_SHARE * (y2 - y1).max(x2 - x1));
        let covered = redactions.iter().any(|r| {
            let [rx1, ry1, rx2, ry2] = r.rect;
            rx2.min(x2) - rx1.max(x1) > enough && ry2.min(y2) - ry1.max(y1) > enough
        });
        if !character.is_whitespace() && covered {
            return Err(format!("text left under a redaction: “{character}”"));
        }
    }

    let (w, h) = original.size();
    let scale = SCALE.min((MAX_PIXELS / (w * h).max(1.0)).sqrt());
    let after = render(edited, scale)?;

    // The redactions are filled.
    for redaction in redactions {
        let fill = redaction.fill.map(|c| (c * 255.0).round() as u8);
        let (xs, ys) = after.pixels(redaction.rect, scale, -MARGIN);
        for y in ys {
            for x in xs.clone() {
                let pixel = after.at(x, y);
                if pixel.iter().zip(fill).any(|(a, b)| a.abs_diff(b) > 3) {
                    return Err("a redaction is not filled".into());
                }
            }
        }
    }

    // The rest is where it was: as in the control, where only the glyphs
    // removed are still there…
    let redacted: Vec<[f64; 4]> = redactions.iter().map(|r| r.rect).collect();
    let mut changing = redacted.clone();
    changing.extend_from_slice(removed);
    let control = render(control, scale)?;
    compare(&control, &after, scale, &changing, CLOSE)
        .map_err(|(x, y)| format!("text moved, at {x:.0}, {y:.0}"))?;
    // …and the control looks like the original: nothing went missing
    // writing it.
    compare(&render(original, scale)?, &control, scale, &redacted, ROUGH)
        .map_err(|(x, y)| format!("the page changed, at {x:.0}, {y:.0}"))
}

/// Whether `a` and `b` look the same outside `areas` (page coordinates):
/// in blocks of `BLOCK` pixels, no more than `tolerance` apart on average.
/// Returns where they differ (in points) if not.
fn compare(
    a: &Render,
    b: &Render,
    scale: f64,
    areas: &[[f64; 4]],
    tolerance: usize,
) -> Result<(), (f64, f64)> {
    let (width, height) = (a.width.min(b.width), a.height.min(b.height));
    let mut skipped = vec![false; a.width * a.height];
    for &area in areas {
        let (xs, ys) = a.pixels(area, scale, MARGIN);
        for y in ys {
            skipped[y * a.width + xs.start..y * a.width + xs.end].fill(true);
        }
    }
    for by in (0..height).step_by(BLOCK) {
        for bx in (0..width).step_by(BLOCK) {
            let mut sum = 0usize;
            for y in by..(by + BLOCK).min(height) {
                for x in bx..(bx + BLOCK).min(width) {
                    if skipped[y * a.width + x] {
                        continue;
                    }
                    let (pa, pb) = (a.at(x, y), b.at(x, y));
                    sum += pa
                        .iter()
                        .zip(pb)
                        .map(|(p, q)| usize::from(p.abs_diff(q)))
                        .max()
                        .unwrap_or(0);
                }
            }
            if sum > tolerance * BLOCK * BLOCK {
                return Err((bx as f64 / scale, by as f64 / scale));
            }
        }
    }
    Ok(())
}

/// Each character of `page`'s text with its box, in page coordinates.
/// Fails if poppler gives no box for some characters: the text cannot be
/// checked then.
fn characters(page: &poppler::Page) -> Result<Vec<(char, [f64; 4])>, String> {
    let text: Vec<char> = page.text().map(|t| t.chars().collect()).unwrap_or_default();
    let unchecked = || {
        if text.iter().all(|c| c.is_whitespace()) {
            Ok(Vec::new())
        } else {
            Err("the text's layout is unknown".to_owned())
        }
    };
    let mut rectangles: *mut poppler::ffi::PopplerRectangle = std::ptr::null_mut();
    let mut n: std::os::raw::c_uint = 0;
    // SAFETY: on success, poppler fills in an array of `n` rectangles it
    // allocated with g_malloc; it is read only if not null, copied, then
    // freed here. poppler-rs has no binding for this call.
    let boxes: Vec<[f64; 4]> = unsafe {
        let page: *mut poppler::ffi::PopplerPage = page.to_glib_none().0;
        if poppler::ffi::poppler_page_get_text_layout(page, &mut rectangles, &mut n) == 0 {
            return unchecked();
        }
        if rectangles.is_null() {
            return unchecked();
        }
        let boxes = std::slice::from_raw_parts(rectangles, n as usize)
            .iter()
            .map(|r| [r.x1, r.y1, r.x2, r.y2])
            .collect();
        gtk::glib::ffi::g_free(rectangles.cast());
        boxes
    };
    // One rectangle per character of the text; if not, which box is
    // whose cannot be told.
    if boxes.len() != text.len() {
        return Err("the text's layout does not match the text".into());
    }
    Ok(text
        .into_iter()
        .zip(boxes)
        .map(|(c, [x1, y1, x2, y2])| (c, [x1.min(x2), y1.min(y2), x1.max(x2), y1.max(y2)]))
        .collect())
}

/// A page rendered on white, without annotations.
struct Render {
    width: usize,
    height: usize,
    stride: usize,
    data: Vec<u8>,
}

impl Render {
    /// The pixels of `r` (page coordinates) at `scale`, grown by `grow`.
    fn pixels(&self, r: [f64; 4], scale: f64, grow: f64) -> (Range<usize>, Range<usize>) {
        let clamp = |v: f64, max: usize| (v.max(0.0) as usize).min(max);
        (
            clamp((r[0] * scale - grow).floor(), self.width)
                ..clamp((r[2] * scale + grow).ceil(), self.width),
            clamp((r[1] * scale - grow).floor(), self.height)
                ..clamp((r[3] * scale + grow).ceil(), self.height),
        )
    }

    fn at(&self, x: usize, y: usize) -> [u8; 3] {
        let i = y * self.stride + x * 4;
        let value = u32::from_ne_bytes([
            self.data[i],
            self.data[i + 1],
            self.data[i + 2],
            self.data[i + 3],
        ]);
        [(value >> 16) as u8, (value >> 8) as u8, value as u8]
    }
}

/// Render `page` at `scale`, on white, without annotations: the raw pixels
/// `verify` compares pixel by pixel.
fn render(page: &poppler::Page, scale: f64) -> Result<Render, String> {
    let error = |e: cairo::Error| e.to_string();
    let (w, h) = page.size();
    let width = (w * scale).ceil().max(1.0) as i32;
    let height = (h * scale).ceil().max(1.0) as i32;
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::Rgb24, width, height).map_err(error)?;
    {
        let cr = cairo::Context::new(&surface).map_err(error)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().map_err(error)?;
        cr.scale(scale, scale);
        page.render_full(&cr, false, poppler::RenderAnnotsFlags::NONE);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().map_err(|e| e.to_string())?.to_vec();
    Ok(Render {
        width: width as usize,
        height: height as usize,
        stride,
        data,
    })
}
