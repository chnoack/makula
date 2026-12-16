//! The actual poppler → cairo rendering of a page area, shared by the page
//! view and the thumbnail sidebar.
//!
//! This is the only place that calls `page.render()`. It never runs on the
//! UI thread directly: `worker.rs` calls `render_area` from its background
//! thread(s) for both full-page and thumbnail requests, so a slow page never
//! freezes the window. `device_scale` is the exception, since it reads a
//! widget and so must run on the UI thread.

use gtk::cairo;
use gtk::prelude::*;

use crate::rotation::Rotation;

/// Render the part `(x, y, width, height)` (device pixels, relative to the
/// rotated page's origin) of a page at `scale` device pixels per point.
///
/// Paints an opaque white background first, since PDF pages can have
/// transparent areas that would otherwise pick up whatever garbage is in the
/// freshly allocated surface.
pub fn render_area(
    page: &poppler::Page,
    rotation: Rotation,
    scale: f64,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> Result<cairo::ImageSurface, cairo::Error> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width, height)?;
    {
        let cr = cairo::Context::new(&surface)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint()?;
        cr.translate(-f64::from(x), -f64::from(y));
        cr.scale(scale, scale);
        let (w, h) = page.size();
        // Rotation is applied in page space, before poppler's own render,
        // so pages turned by the user come out rotated in the bitmap.
        cr.transform(rotation.matrix(w, h));
        page.render(&cr);
    }
    surface.flush();
    Ok(surface)
}

/// Device pixels per logical pixel of the monitor `widget` is shown on
/// (fractional with fractional scaling). Used to size render requests so
/// bitmaps come out crisp on HiDPI and fractionally scaled outputs.
pub fn device_scale(widget: &impl IsA<gtk::Widget>) -> f64 {
    widget
        .native()
        .and_then(|n| n.surface())
        .map_or_else(|| f64::from(widget.scale_factor()), |s| s.scale())
}
