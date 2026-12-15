//! Page rendering with poppler.

use gtk::cairo;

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
        cr.translate(-x as f64, -y as f64);
        cr.scale(scale, scale);
        let (w, h) = page.size();
        let (xx, yx, xy, yy, x0, y0) = rotation.matrix(w, h);
        cr.transform(cairo::Matrix::new(xx, yx, xy, yy, x0, y0));
        page.render(&cr);
    }
    surface.flush();
    Ok(surface)
}
