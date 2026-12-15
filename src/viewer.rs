//! The main window: header bar, page canvas and footer.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};

use crate::commands::{self, COMMANDS, Command};
use crate::dialogs;
use crate::footer::Footer;
use crate::layout::PageLayout;
use crate::selection::{Granularity, Selection};

/// Delay before re-rendering a page at full quality after a resize.
const RERENDER_DELAY: Duration = Duration::from_millis(120);
/// Minimum time between two page turns caused by scrolling.
const SCROLL_COOLDOWN_US: i64 = 90_000;

struct OpenDocument {
    document: poppler::Document,
    name: String,
    n_pages: i32,
    /// The page on screen. Kept alive so poppler can cache its text layout.
    page: poppler::Page,
}

/// A page rendered at device resolution.
struct Rendered {
    index: i32,
    width_px: i32,
    height_px: i32,
    surface: cairo::ImageSurface,
}

#[derive(Default)]
struct ClickTracker {
    count: u32,
    time_us: i64,
    x: f64,
    y: f64,
}

impl ClickTracker {
    /// Register a press and return how many presses form the current
    /// multi-click (1 = single, 2 = double, 3 = triple, …).
    fn press(&mut self, x: f64, y: f64) -> u32 {
        let settings = gtk::Settings::default();
        let max_time_us =
            settings.as_ref().map_or(400, |s| s.gtk_double_click_time()) as i64 * 1000;
        let max_dist = settings
            .as_ref()
            .map_or(5, |s| s.gtk_double_click_distance()) as f64;
        let now = glib::monotonic_time();
        let close = (x - self.x).hypot(y - self.y) <= max_dist;
        self.count = if close && now - self.time_us <= max_time_us {
            self.count + 1
        } else {
            1
        };
        self.time_us = now;
        self.x = x;
        self.y = y;
        self.count
    }
}

struct Drag {
    anchor: (f64, f64),
    granularity: Granularity,
}

#[derive(Default)]
struct State {
    doc: Option<OpenDocument>,
    selection: Selection,
    drag: Option<Drag>,
    clicks: ClickTracker,
    last_scroll_us: i64,
}

struct Inner {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    stack: gtk::Stack,
    canvas: gtk::DrawingArea,
    context_menu: gtk::PopoverMenu,
    toasts: adw::ToastOverlay,
    footer: Footer,
    state: RefCell<State>,
    rendered: RefCell<Option<Rendered>>,
    rerender_scheduled: Cell<bool>,
    force_render: Cell<bool>,
}

#[derive(Clone)]
pub struct Viewer(Rc<Inner>);

impl Viewer {
    pub fn new(app: &adw::Application) -> Self {
        // ---- header bar --------------------------------------------------
        let title = adw::WindowTitle::new(crate::APP_NAME, "");
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));

        let open_button = gtk::Button::builder()
            .icon_name("document-open-symbolic")
            .action_name("win.open")
            .tooltip_text("Open… (o)")
            .build();
        header.pack_start(&open_button);

        let prev = gtk::Button::builder()
            .icon_name("go-previous-symbolic")
            .action_name("win.prev-page")
            .tooltip_text("Previous Page (Page Up)")
            .build();
        let next = gtk::Button::builder()
            .icon_name("go-next-symbolic")
            .action_name("win.next-page")
            .tooltip_text("Next Page (Page Down)")
            .build();
        let nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        nav.add_css_class("linked");
        nav.append(&prev);
        nav.append(&next);
        header.pack_end(&nav);

        // ---- content -----------------------------------------------------
        let canvas = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .css_classes(["makula-canvas"])
            .build();

        let open_cta = gtk::Button::builder()
            .label("Open Document…")
            .action_name("win.open")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        let empty = adw::StatusPage::builder()
            .icon_name("x-office-document-symbolic")
            .title("No Document")
            .description("Press <b>o</b> to open a PDF, or drop one here.")
            .child(&open_cta)
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&canvas, Some("document"));
        stack.set_visible_child_name("empty");

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));

        let footer = Footer::new();

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_bottom_bar(&footer.widget);
        toolbar.set_content(Some(&toasts));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title(crate::APP_NAME)
            .default_width(900)
            .default_height(1080)
            .width_request(360)
            .height_request(320)
            .content(&toolbar)
            .build();

        let menu = gio::Menu::new();
        menu.append(Some("Copy"), Some("win.copy"));
        let select = gio::Menu::new();
        select.append(Some("Select Page"), Some("win.select-page"));
        select.append(Some("Select All"), Some("win.select-document"));
        menu.append_section(None, &select);
        let context_menu = gtk::PopoverMenu::from_model(Some(&menu));
        context_menu.set_parent(&canvas);
        context_menu.set_has_arrow(false);
        context_menu.set_halign(gtk::Align::Start);

        let viewer = Viewer(Rc::new(Inner {
            window,
            title,
            stack,
            canvas,
            context_menu,
            toasts,
            footer,
            state: RefCell::default(),
            rendered: RefCell::default(),
            rerender_scheduled: Cell::new(false),
            force_render: Cell::new(false),
        }));

        viewer.setup_actions();
        viewer.setup_keyboard();
        viewer.setup_canvas();
        viewer.setup_drop();
        viewer.setup_theme();
        viewer.refresh();

        // Widgets only hold weak references to the viewer; this handler owns
        // the strong one, so the state lives exactly as long as the window.
        let keep_alive = viewer.clone();
        viewer.0.window.connect_destroy(move |_| {
            let _ = &keep_alive;
        });
        viewer
    }

    pub fn present(&self) {
        self.0.window.present();
    }

    fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    fn upgrade(weak: &Weak<Inner>) -> Option<Viewer> {
        weak.upgrade().map(Viewer)
    }

    // ---- setup -------------------------------------------------------------

    fn setup_actions(&self) {
        for info in COMMANDS {
            let action = gio::SimpleAction::new(info.action, None);
            let weak = self.weak();
            let command = info.command;
            action.connect_activate(move |_, _| {
                if let Some(viewer) = Self::upgrade(&weak) {
                    viewer.execute(command);
                }
            });
            self.0.window.add_action(&action);
        }
    }

    fn setup_keyboard(&self) {
        let keys = gtk::EventControllerKey::new();
        // Capture phase: our single-letter shortcuts win over focused buttons,
        // but modal dialogs and popovers keep their own keyboard handling.
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.weak();
        keys.connect_key_pressed(move |_, key, _code, state| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::Propagation::Proceed;
            };
            if viewer.0.window.visible_dialog().is_some() || viewer.0.context_menu.is_visible() {
                return glib::Propagation::Proceed;
            }
            match commands::for_key(key, state) {
                Some(command) => {
                    let action = commands::info(command).action;
                    // Disabled actions (e.g. "next" on the last page) are no-ops.
                    let _ = WidgetExt::activate_action(
                        &viewer.0.window,
                        &format!("win.{action}"),
                        None,
                    );
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            }
        });
        self.0.window.add_controller(keys);
    }

    fn setup_canvas(&self) {
        let canvas = &self.0.canvas;

        let weak = self.weak();
        canvas.set_draw_func(move |_, cr, width, height| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.draw(cr, width as f64, height as f64);
            }
        });

        // Text selection by dragging, with double/triple click for words/lines.
        let drag = gtk::GestureDrag::new();
        drag.set_button(gdk::BUTTON_PRIMARY);
        let weak = self.weak();
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.canvas.grab_focus();
                viewer.begin_selection(x, y);
            }
        });
        let weak = self.weak();
        drag.connect_drag_update(move |gesture, dx, dy| {
            if let (Some(viewer), Some((x, y))) = (Self::upgrade(&weak), gesture.start_point()) {
                viewer.update_selection(x + dx, y + dy);
            }
        });
        let weak = self.weak();
        drag.connect_drag_end(move |_, _, _| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.end_selection();
            }
        });
        canvas.add_controller(drag);

        // Context menu.
        let right_click = gtk::GestureClick::new();
        right_click.set_button(gdk::BUTTON_SECONDARY);
        let weak = self.weak();
        right_click.connect_pressed(move |_, _, x, y| {
            if let Some(viewer) = Self::upgrade(&weak)
                && viewer.0.state.borrow().doc.is_some()
            {
                let menu = &viewer.0.context_menu;
                menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
                menu.popup();
            }
        });
        canvas.add_controller(right_click);

        // Page turns with the scroll wheel / touchpad.
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        let weak = self.weak();
        scroll.connect_scroll(move |_, _dx, dy| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::Propagation::Proceed;
            };
            let now = glib::monotonic_time();
            {
                let mut state = viewer.0.state.borrow_mut();
                if now - state.last_scroll_us < SCROLL_COOLDOWN_US {
                    return glib::Propagation::Stop;
                }
                state.last_scroll_us = now;
            }
            if dy > 0.0 {
                viewer.execute(Command::NextPage);
            } else if dy < 0.0 {
                viewer.execute(Command::PrevPage);
            }
            glib::Propagation::Stop
        });
        canvas.add_controller(scroll);

        // I-beam cursor over the page.
        let motion = gtk::EventControllerMotion::new();
        let weak = self.weak();
        motion.connect_motion(move |_, x, y| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let over_page = viewer.layout().is_some_and(|l| l.contains(x, y));
                viewer.0.canvas.set_cursor_from_name(Some(if over_page {
                    "text"
                } else {
                    "default"
                }));
            }
        });
        canvas.add_controller(motion);
    }

    fn setup_drop(&self) {
        let target = gtk::DropTarget::new(gio::File::static_type(), gdk::DragAction::COPY);
        let weak = self.weak();
        target.connect_drop(move |_, value, _, _| {
            match (Self::upgrade(&weak), value.get::<gio::File>()) {
                (Some(viewer), Ok(file)) => {
                    viewer.open(&file);
                    true
                }
                _ => false,
            }
        });
        self.0.toasts.add_controller(target);
    }

    fn setup_theme(&self) {
        let manager = adw::StyleManager::default();
        let apply = {
            let canvas = self.0.canvas.clone();
            move |manager: &adw::StyleManager| {
                if manager.is_dark() {
                    canvas.add_css_class("dark");
                } else {
                    canvas.remove_css_class("dark");
                }
            }
        };
        apply(&manager);
        manager.connect_dark_notify(apply);
    }

    // ---- documents -----------------------------------------------------------

    pub fn open(&self, file: &gio::File) {
        let display_name = file
            .path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| file.uri().to_string());

        let loaded = poppler::Document::from_gfile(file, None, gio::Cancellable::NONE)
            .map_err(|e| e.message().to_string())
            .and_then(|document| {
                let n_pages = document.n_pages();
                let page = document.page(0).ok_or("The document has no pages")?;
                Ok(OpenDocument {
                    document,
                    name: display_name.clone(),
                    n_pages,
                    page,
                })
            });

        match loaded {
            Ok(doc) => {
                {
                    let mut state = self.0.state.borrow_mut();
                    state.doc = Some(doc);
                    state.selection = Selection::None;
                    state.drag = None;
                }
                self.0.rendered.replace(None);
                self.0.stack.set_visible_child_name("document");
                self.0.canvas.grab_focus();
                self.refresh();
                self.0.canvas.queue_draw();
            }
            Err(message) => {
                self.toast(&format!("Could not open “{display_name}”: {message}"));
            }
        }
    }

    fn choose_file(&self) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("PDF Documents"));
        filter.add_mime_type("application/pdf");
        filter.add_suffix("pdf");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);

        let dialog = gtk::FileDialog::builder()
            .title("Open PDF")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();

        let weak = self.weak();
        dialog.open(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |result| {
                if let (Some(viewer), Ok(file)) = (Self::upgrade(&weak), result) {
                    viewer.open(&file);
                }
            },
        );
    }

    // ---- commands --------------------------------------------------------------

    fn execute(&self, command: Command) {
        match command {
            Command::NextPage => self.go_to(|current, _| current + 1),
            Command::PrevPage => self.go_to(|current, _| current - 1),
            Command::FirstPage => self.go_to(|_, _| 0),
            Command::LastPage => self.go_to(|_, n| n - 1),
            Command::SelectPage => {
                let page = self.current_page();
                if let Some(page) = page {
                    self.set_selection(Selection::Page(page));
                }
            }
            Command::SelectDocument => self.set_selection(Selection::Document),
            Command::ClearSelection => self.set_selection(Selection::None),
            Command::Copy => self.copy(),
            Command::Open => self.choose_file(),
            Command::Help => dialogs::show_help(&self.0.window),
            Command::About => dialogs::show_about(&self.0.window),
            Command::Quit => {
                if let Some(app) = self.0.window.application() {
                    app.quit();
                } else {
                    self.0.window.close();
                }
            }
        }
    }

    fn current_page(&self) -> Option<i32> {
        self.0.state.borrow().doc.as_ref().map(|d| d.page.index())
    }

    fn go_to(&self, target: impl FnOnce(i32, i32) -> i32) {
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let current = doc.page.index();
            let index = target(current, doc.n_pages).clamp(0, doc.n_pages - 1);
            if index == current {
                return;
            }
            let Some(page) = doc.document.page(index) else {
                return;
            };
            doc.page = page;
            state.drag = None;
        }
        self.refresh();
        self.0.canvas.queue_draw();
    }

    fn set_selection(&self, selection: Selection) {
        {
            let mut state = self.0.state.borrow_mut();
            if state.doc.is_none() || state.selection == selection {
                return;
            }
            state.selection = selection;
        }
        self.refresh();
        self.0.canvas.queue_draw();
    }

    fn selected_text(&self) -> Option<String> {
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        state.selection.text(&doc.document)
    }

    fn copy(&self) {
        let (has_selection, text) = {
            let has = !self.0.state.borrow().selection.is_none();
            (has, if has { self.selected_text() } else { None })
        };
        match text {
            Some(text) => {
                self.0.window.clipboard().set_text(&text);
                let chars = text.chars().count();
                self.toast(&format!(
                    "Copied {chars} character{}",
                    if chars == 1 { "" } else { "s" }
                ));
            }
            None if has_selection => self.toast("The selection contains no text"),
            None => self.toast("Nothing selected"),
        }
    }

    fn toast(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_timeout(2);
        self.0.toasts.add_toast(toast);
    }

    /// Sync title, action sensitivity and footer status with the state.
    fn refresh(&self) {
        let state = self.0.state.borrow();
        let window = &self.0.window;
        let enable = |name: &str, enabled: bool| {
            if let Some(action) = window
                .lookup_action(name)
                .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
            {
                action.set_enabled(enabled);
            }
        };

        match state.doc.as_ref() {
            Some(doc) => {
                let index = doc.page.index();
                let has_selection = !state.selection.is_none();
                self.0.title.set_title(&doc.name);
                self.0
                    .title
                    .set_subtitle(&format!("Page {} of {}", index + 1, doc.n_pages));
                window.set_title(Some(&format!("{} — {}", doc.name, crate::APP_NAME)));
                enable("prev-page", index > 0);
                enable("first-page", index > 0);
                enable("next-page", index + 1 < doc.n_pages);
                enable("last-page", index + 1 < doc.n_pages);
                enable("select-page", true);
                enable("select-document", true);
                enable("copy", has_selection);
                enable("clear-selection", has_selection);
                self.0
                    .footer
                    .set_status(&state.selection.describe(doc.n_pages));
            }
            None => {
                self.0.title.set_title(crate::APP_NAME);
                self.0.title.set_subtitle("");
                for name in [
                    "prev-page",
                    "first-page",
                    "next-page",
                    "last-page",
                    "select-page",
                    "select-document",
                    "copy",
                    "clear-selection",
                ] {
                    enable(name, false);
                }
                self.0.footer.set_status("");
            }
        }
    }

    // ---- mouse selection ---------------------------------------------------

    fn layout(&self) -> Option<PageLayout> {
        let state = self.0.state.borrow();
        let (w, h) = state.doc.as_ref()?.page.size();
        Some(PageLayout::fit(
            self.0.canvas.width() as f64,
            self.0.canvas.height() as f64,
            w,
            h,
        ))
    }

    fn begin_selection(&self, x: f64, y: f64) {
        let Some(layout) = self.layout() else { return };
        let anchor = layout.to_page(x, y);
        let selection = {
            let mut state = self.0.state.borrow_mut();
            let Some(page) = state.doc.as_ref().map(|d| d.page.index()) else {
                return;
            };
            let clicks = state.clicks.press(x, y);
            let granularity = Granularity::from_clicks(clicks);
            state.drag = Some(Drag {
                anchor,
                granularity,
            });
            if clicks > 1 && layout.contains(x, y) {
                Selection::Area {
                    page,
                    x1: anchor.0,
                    y1: anchor.1,
                    x2: anchor.0,
                    y2: anchor.1,
                    granularity,
                }
            } else {
                Selection::None
            }
        };
        self.set_selection(selection);
    }

    fn update_selection(&self, x: f64, y: f64) {
        let Some(layout) = self.layout() else { return };
        let (x2, y2) = layout.to_page(x, y);
        let selection = {
            let state = self.0.state.borrow();
            let (Some(doc), Some(drag)) = (state.doc.as_ref(), state.drag.as_ref()) else {
                return;
            };
            Selection::Area {
                page: doc.page.index(),
                x1: drag.anchor.0,
                y1: drag.anchor.1,
                x2,
                y2,
                granularity: drag.granularity,
            }
        };
        self.set_selection(selection);
    }

    fn end_selection(&self) {
        self.0.state.borrow_mut().drag = None;
        // X11/Wayland convention: a mouse selection goes to the primary
        // selection, ready for middle-click paste.
        if let Some(text) = self.selected_text() {
            self.0.window.primary_clipboard().set_text(&text);
        }
    }

    // ---- drawing -----------------------------------------------------------

    fn device_scale(&self) -> f64 {
        self.0
            .canvas
            .native()
            .and_then(|n| n.surface())
            .map(|s| s.scale())
            .unwrap_or_else(|| self.0.canvas.scale_factor() as f64)
    }

    fn draw(&self, cr: &cairo::Context, width: f64, height: f64) {
        let state = self.0.state.borrow();
        let Some(doc) = state.doc.as_ref() else {
            return;
        };
        let (page_w, page_h) = doc.page.size();
        let layout = PageLayout::fit(width, height, page_w, page_h);

        draw_page_shadow(cr, &layout);

        // ---- page bitmap ----
        let scale = self.device_scale();
        let width_px = (layout.width() * scale).round().max(1.0) as i32;
        let height_px = (layout.height() * scale).round().max(1.0) as i32;
        let index = doc.page.index();

        let mut rendered = self.0.rendered.borrow_mut();
        let exact = rendered.as_ref().is_some_and(|r| {
            r.index == index && r.width_px == width_px && r.height_px == height_px
        });
        let stale_same_page = rendered.as_ref().is_some_and(|r| r.index == index);

        if !exact {
            if stale_same_page && !self.0.force_render.get() {
                // Resizing: show the old bitmap scaled and re-render shortly.
                self.schedule_rerender();
            } else {
                match render_page(&doc.page, width_px, height_px) {
                    Ok(surface) => {
                        *rendered = Some(Rendered {
                            index,
                            width_px,
                            height_px,
                            surface,
                        })
                    }
                    Err(err) => eprintln!("makula: failed to render page {}: {err}", index + 1),
                }
            }
        }
        self.0.force_render.set(false);

        cr.save().ok();
        cr.rectangle(layout.x, layout.y, layout.width(), layout.height());
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.fill_preserve().ok();
        if let Some(r) = rendered.as_ref().filter(|r| r.index == index) {
            cr.clip();
            cr.translate(layout.x, layout.y);
            cr.scale(
                layout.width() / r.width_px as f64,
                layout.height() / r.height_px as f64,
            );
            if cr.set_source_surface(&r.surface, 0.0, 0.0).is_ok() {
                cr.source().set_filter(cairo::Filter::Good);
                cr.paint().ok();
            }
        }
        cr.restore().ok();

        // ---- selection highlight (multiplied, so text stays crisp) ----
        let rects = state.selection.highlight_rects(&doc.page, layout.scale);
        if !rects.is_empty() {
            cr.save().ok();
            cr.set_operator(cairo::Operator::Multiply);
            cr.set_source_rgb(0.68, 0.82, 1.0);
            for (x, y, w, h) in rects {
                cr.rectangle(layout.x + x, layout.y + y, w, h);
            }
            cr.fill().ok();
            cr.restore().ok();
        }
    }

    fn schedule_rerender(&self) {
        if self.0.rerender_scheduled.replace(true) {
            return;
        }
        let weak = self.weak();
        glib::timeout_add_local_once(RERENDER_DELAY, move || {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.rerender_scheduled.set(false);
                viewer.0.force_render.set(true);
                viewer.0.canvas.queue_draw();
            }
        });
    }
}

fn render_page(
    page: &poppler::Page,
    width_px: i32,
    height_px: i32,
) -> Result<cairo::ImageSurface, cairo::Error> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, width_px, height_px)?;
    {
        let cr = cairo::Context::new(&surface)?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint()?;
        let (w, h) = page.size();
        cr.scale(width_px as f64 / w, height_px as f64 / h);
        page.render(&cr);
    }
    surface.flush();
    Ok(surface)
}

/// A soft, Preview-like drop shadow under the page.
fn draw_page_shadow(cr: &cairo::Context, layout: &PageLayout) {
    cr.save().ok();
    for i in 1..=8 {
        let spread = i as f64;
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.022);
        cr.rectangle(
            layout.x - spread,
            layout.y - spread + 2.0,
            layout.width() + 2.0 * spread,
            layout.height() + 2.0 * spread,
        );
        cr.fill().ok();
    }
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.18);
    cr.set_line_width(1.0);
    cr.rectangle(
        layout.x - 0.5,
        layout.y - 0.5,
        layout.width() + 1.0,
        layout.height() + 1.0,
    );
    cr.stroke().ok();
    cr.restore().ok();
}
