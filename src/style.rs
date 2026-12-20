//! Application stylesheet.
//!
//! One CSS string, applied to the whole display on `startup`. Light/dark
//! values mostly ride on libadwaita's `@named` colors; the canvas's own
//! gray has a dark one in `DARK_CSS`, applied while libadwaita's style is
//! dark (GTK before 4.20 knows no `prefers-color-scheme` media query).

use gtk::gdk;

const CSS: &str = r#"
/* ---- Canvas -------------------------------------------------------- */
.makula-canvas {
    background-color: #e6e6e6;
}

/* Presenting: the page alone on black. */
.makula-canvas.makula-presenting {
    background-color: black;
}

/* ---- thumbnail sidebar ------------------------------------------- */
.makula-thumbnails {
    padding: 6px;
}
.makula-thumbnails > row {
    padding: 4px 0;
    border-radius: 8px;
}
.makula-thumbnails .caption {
    color: alpha(@window_fg_color, 0.7);
}
.makula-thumbnails .thumbnail {
    padding: 6px 0;
}
/* Where a dragged thumbnail will go. */
.makula-thumbnails .thumbnail.drop-above {
    box-shadow: inset 0 3px @accent_bg_color;
}
.makula-thumbnails .thumbnail.drop-below {
    box-shadow: inset 0 -3px @accent_bg_color;
}

/* ---- ratatui-style footer ----------------------------------------- */
.makula-footer {
    background-color: alpha(@window_fg_color, 0.04);
    border-top: 1px solid alpha(@window_fg_color, 0.10);
    padding: 2px 6px;
    font-family: monospace;
    font-size: 0.85em;
}
.makula-footer button {
    min-height: 0;
    min-width: 0;
    padding: 2px 6px;
    border-radius: 4px;
}
.makula-footer .hint-desc {
    color: alpha(@window_fg_color, 0.70);
}
.makula-footer .status {
    color: alpha(@window_fg_color, 0.55);
    padding: 0 6px;
}

/* ---- key caps (footer + help) ------------------------------------- */
.keycap {
    font-family: monospace;
    font-weight: bold;
    color: @accent_color;
}
.help-keycap {
    font-family: monospace;
    font-size: 0.9em;
    padding: 1px 7px;
    border-radius: 5px;
    background-color: alpha(@window_fg_color, 0.08);
    box-shadow: inset 0 -1px alpha(@window_fg_color, 0.15);
}
"#;

/// What changes in a dark style, over `CSS`.
const DARK_CSS: &str = r#"
.makula-canvas {
    background-color: #262626;
}
"#;

/// Register `CSS` with the default display, and `DARK_CSS` while the
/// style is dark; called once on `startup`.
pub fn load() {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );

    let dark = gtk::CssProvider::new();
    dark.load_from_string(DARK_CSS);
    let apply = move |manager: &adw::StyleManager| {
        if manager.is_dark() {
            // Over `CSS`.
            gtk::style_context_add_provider_for_display(
                &display,
                &dark,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
            );
        } else {
            gtk::style_context_remove_provider_for_display(&display, &dark);
        }
    };
    let manager = adw::StyleManager::default();
    apply(&manager);
    manager.connect_dark_notify(apply);
}
