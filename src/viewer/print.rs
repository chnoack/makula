//! Printing: the document as saving would write it, so unsaved changes,
//! redactions above all, are printed as they will be.

use adw::prelude::*;
use gtk::{gio, glib};

use super::Viewer;
use crate::save;

/// A page `w` × `h` points fitted into an area `area_w` × `area_h` and
/// centred: the scale and the offset of its top-left corner.
pub(super) fn fit(w: f64, h: f64, area_w: f64, area_h: f64) -> (f64, f64, f64) {
    if w <= 0.0 || h <= 0.0 {
        return (1.0, 0.0, 0.0);
    }
    let scale = (area_w / w).min(area_h / h);
    (
        scale,
        (area_w - w * scale) / 2.0,
        (area_h - h * scale) / 2.0,
    )
}

impl Viewer {
    /// Prepare the document as it would be saved, then open the print
    /// dialog for it.
    pub(super) fn print(&self) {
        let (file, edits, password, current, name) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (
                doc.file.clone(),
                doc.edits(),
                doc.password.clone(),
                doc.position(),
                doc.name.clone(),
            )
        };
        let Some(source) = file.path() else {
            self.toast("Only local files can be printed");
            return;
        };
        let weak = self.weak();
        glib::spawn_future_local(async move {
            let prepared = {
                let password = password.clone();
                gio::spawn_blocking(move || save::edited(&source, password.as_deref(), &edits))
                    .await
                    .unwrap_or_else(|_| Err("preparing it failed".to_owned()))
            };
            let Some(viewer) = Self::upgrade(&weak) else {
                return;
            };
            let document = prepared.and_then(|pdf| {
                poppler::Document::from_bytes(&glib::Bytes::from_owned(pdf), password.as_deref())
                    .map_err(|e| e.message().to_owned())
            });
            match document {
                Ok(document) => viewer.print_document(document, current, &name),
                Err(message) => viewer.toast(&format!("Could not print “{name}”: {message}")),
            }
        });
    }

    /// Open the print dialog for `document`, page `current` being the one
    /// on screen.
    fn print_document(&self, document: poppler::Document, current: i32, name: &str) {
        let operation = gtk::PrintOperation::builder()
            .n_pages(document.n_pages())
            .current_page(current)
            .job_name(name)
            .unit(gtk::Unit::Points)
            .embed_page_setup(true)
            .allow_async(true)
            .build();
        if let Some(settings) = self.0.print_settings.borrow().as_ref() {
            operation.set_print_settings(Some(settings));
        }

        // Landscape pages on landscape paper.
        let pages = document.clone();
        operation.connect_request_page_setup(move |_, _, index, setup| {
            if let Some(page) = crate::page::poppler_page(&pages, index) {
                let (w, h) = page.size();
                setup.set_orientation(if w > h {
                    gtk::PageOrientation::Landscape
                } else {
                    gtk::PageOrientation::Portrait
                });
            }
        });
        let pages = document;
        operation.connect_draw_page(move |_, context, index| {
            let Some(page) = crate::page::poppler_page(&pages, index) else {
                return;
            };
            let (w, h) = page.size();
            let (scale, x, y) = fit(w, h, context.width(), context.height());
            let cr = context.cairo_context();
            cr.translate(x, y);
            cr.scale(scale, scale);
            page.render_for_printing(&cr);
        });

        let weak = self.weak();
        let label = name.to_owned();
        operation.connect_done(move |operation, result| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return;
            };
            match result {
                gtk::PrintOperationResult::Apply => {
                    viewer.0.print_settings.replace(operation.print_settings());
                }
                gtk::PrintOperationResult::Error => {
                    let message = operation
                        .error()
                        .map_or_else(String::new, |e| e.message().to_owned());
                    viewer.toast(&format!("Could not print “{label}”: {message}"));
                }
                _ => {}
            }
        });
        if let Err(e) = operation.run(gtk::PrintOperationAction::PrintDialog, Some(&self.0.window))
        {
            self.toast(&format!("Could not print “{name}”: {}", e.message()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_fitted_and_centred() {
        // A4 portrait on a portrait area: fills the width, centred
        // vertically.
        let (scale, x, y) = fit(595.0, 842.0, 500.0, 800.0);
        assert!((scale - 500.0 / 595.0).abs() < 1e-9);
        assert!(x.abs() < 1e-9);
        assert!((y - (800.0 - 842.0 * scale) / 2.0).abs() < 1e-9);
        // A wide page fills the width of a wide area.
        let (scale, x, _) = fit(842.0, 595.0, 800.0, 500.0);
        assert!((scale - 500.0 / 595.0).abs() < 1e-9);
        assert!(x > 0.0);
        // A degenerate page does not divide by zero.
        assert_eq!(fit(0.0, 10.0, 100.0, 100.0), (1.0, 0.0, 0.0));
    }
}
