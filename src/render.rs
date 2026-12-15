//! Page rendering with poppler.

use gtk::cairo;
use gtk::prelude::*;

use crate::rotation::Rotation;

/// Render the part `(x, y, width, height)` (device pixels, relative to the
/// rotated page's origin) of a page at `scale` device pixels per point.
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
        cr.transform(rotation.matrix(w, h));
        page.render(&cr);
    }
    surface.flush();
    Ok(surface)
}

/// Device pixels per logical pixel of the monitor `widget` is shown on
/// (fractional with fractional scaling).
pub fn device_scale(widget: &impl IsA<gtk::Widget>) -> f64 {
    widget
        .native()
        .and_then(|n| n.surface())
        .map_or_else(|| f64::from(widget.scale_factor()), |s| s.scale())
}
