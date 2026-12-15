//! The main window: header bar, page canvas and footer.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

use adw::prelude::*;
use gtk::{cairo, gdk, gio, glib};

use crate::commands::{self, COMMANDS, Command};
use crate::dialogs;
use crate::footer::Footer;
use crate::layout::{self, PageLayout, Zoom};
use crate::render::render_area;
use crate::rotation::Rotation;
use crate::save;
use crate::search::{self, Search};
use crate::selection::{Granularity, Selection};
use crate::sidebar::Sidebar;

/// Delay before re-rendering a page at full quality after a resize.
const RERENDER_DELAY: Duration = Duration::from_millis(120);
/// Minimum time between two page turns caused by scrolling.
const SCROLL_COOLDOWN_US: i64 = 250_000;
/// How far the arrow keys scroll a zoomed page, in logical pixels.
const KEY_SCROLL_STEP: f64 = 64.0;
/// Logical pixels per scroll-wheel notch when panning.
const WHEEL_SCROLL_STEP: f64 = 60.0;
/// Pan value meaning "as far as possible" (clamped by the layout).
const PAN_END: f64 = 1e9;

struct OpenDocument {
    file: gio::File,
    document: poppler::Document,
    name: String,
    n_pages: i32,
    /// The page on screen. Kept alive so poppler can cache its text layout.
    page: poppler::Page,
    /// Extra rotation per page, set with r / l / R / L.
    rotations: Vec<Rotation>,
    /// The password the document was opened with (encrypted PDFs only),
    /// kept in memory for saving and reloading.
    password: Option<String>,
}

enum LoadError {
    /// The PDF needs a password, or the one given was wrong.
    Encrypted { name: String },
    /// Any other problem, as a message for the user.
    Failed(String),
}

impl OpenDocument {
    fn load(file: &gio::File, password: Option<&str>) -> Result<Self, LoadError> {
        let name = file
            .path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| file.uri().to_string());
        let document = poppler::Document::from_gfile(file, password, gio::Cancellable::NONE)
            .map_err(|e| {
                if e.matches(poppler::Error::Encrypted) {
                    LoadError::Encrypted { name: name.clone() }
                } else {
                    LoadError::Failed(format!("Could not open “{name}”: {}", e.message()))
                }
            })?;
        let n_pages = document.n_pages();
        let page = document
            .page(0)
            .ok_or_else(|| LoadError::Failed(format!("“{name}” has no pages")))?;
        Ok(OpenDocument {
            file: file.clone(),
            document,
            name,
            n_pages,
            page,
            rotations: vec![Rotation::default(); n_pages.max(0) as usize],
            password: password.map(str::to_owned),
        })
    }

    /// Unsaved changes, as `(page index, degrees clockwise)`.
    fn changes(&self) -> Vec<(usize, u16)> {
        self.rotations
            .iter()
            .enumerate()
            .filter(|(_, r)| r.degrees() != 0)
            .map(|(i, r)| (i, r.degrees()))
            .collect()
    }

    fn is_edited(&self) -> bool {
        self.rotations.iter().any(|r| r.degrees() != 0)
    }

    fn rotation(&self) -> Rotation {
        self.rotations
            .get(self.page.index() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Size of the current page on screen (rotated), in PDF points.
    fn display_size(&self) -> (f64, f64) {
        let (w, h) = self.page.size();
        self.rotation().size(w, h)
    }

    /// Rotated (on-screen) point → unrotated page point.
    fn to_page(&self, (rx, ry): (f64, f64)) -> (f64, f64) {
        let (w, h) = self.page.size();
        self.rotation().to_page(rx, ry, w, h)
    }
}

/// A rendered part of a page. Only the visible area (plus some slack for
/// panning) is rendered, so deep zoom levels stay cheap.
struct Rendered {
    index: i32,
    rotation: Rotation,
    /// Device pixels per PDF point.
    scale: f64,
    /// The rendered area in device pixels, relative to the page origin.
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    surface: cairo::ImageSurface,
}

impl Rendered {
    fn covers(
        &self,
        index: i32,
        rotation: Rotation,
        scale: f64,
        area: (i32, i32, i32, i32),
    ) -> bool {
        let (x0, y0, x1, y1) = area;
        self.index == index
            && self.rotation == rotation
            && (self.scale - scale).abs() < 1e-9
            && self.x <= x0
            && self.y <= y0
            && self.x + self.width >= x1
            && self.y + self.height >= y1
    }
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
    scroll_acc: f64,
    zoom: Zoom,
    pan: (f64, f64),
    pointer: Option<(f64, f64)>,
    pinch_start: f64,
    search: Option<Search>,
    /// Bumped whenever a search starts or stops, to cancel stale workers.
    search_generation: u64,
}

struct Inner {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    stack: gtk::Stack,
    canvas: gtk::DrawingArea,
    context_menu: gtk::PopoverMenu,
    toasts: adw::ToastOverlay,
    footer: Footer,
    split: adw::OverlaySplitView,
    sidebar: Sidebar,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_label: gtk::Label,
    state: RefCell<State>,
    rendered: RefCell<Option<Rendered>>,
    rerender_scheduled: Cell<bool>,
    /// Set once the user chose to close despite unsaved changes.
    force_close: Cell<bool>,
    /// A "save changes?" prompt is open.
    prompting: Cell<bool>,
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
        let sidebar_button = gtk::Button::builder()
            .icon_name("sidebar-show-symbolic")
            .action_name("win.toggle-sidebar")
            .tooltip_text("Page Thumbnails (m)")
            .build();
        header.pack_start(&sidebar_button);
        header.pack_start(&open_button);

        let save_button = gtk::Button::builder()
            .icon_name("document-save-symbolic")
            .action_name("win.save")
            .tooltip_text("Save Changes (s)")
            .build();
        header.pack_start(&save_button);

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

        let zoom_out = gtk::Button::builder()
            .icon_name("zoom-out-symbolic")
            .action_name("win.zoom-out")
            .tooltip_text("Zoom Out (-)")
            .build();
        let zoom_in = gtk::Button::builder()
            .icon_name("zoom-in-symbolic")
            .action_name("win.zoom-in")
            .tooltip_text("Zoom In (+)")
            .build();
        let zoom = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        zoom.add_css_class("linked");
        zoom.append(&zoom_out);
        zoom.append(&zoom_in);
        header.pack_end(&zoom);

        let rotate_left = gtk::Button::builder()
            .icon_name("object-rotate-left-symbolic")
            .action_name("win.rotate-page-left")
            .tooltip_text("Rotate Page Left (l)")
            .build();
        let rotate_right = gtk::Button::builder()
            .icon_name("object-rotate-right-symbolic")
            .action_name("win.rotate-page-right")
            .tooltip_text("Rotate Page Right (r)")
            .build();
        let rotate = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        rotate.add_css_class("linked");
        rotate.append(&rotate_left);
        rotate.append(&rotate_right);
        header.pack_end(&rotate);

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
        // ---- search bar ----------------------------------------------------
        let search_entry = gtk::SearchEntry::builder()
            .placeholder_text("Search")
            .hexpand(true)
            .build();
        let search_label = gtk::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();
        let search_prev = gtk::Button::builder()
            .icon_name("go-up-symbolic")
            .action_name("win.search-prev")
            .tooltip_text("Previous Match (N)")
            .build();
        let search_next = gtk::Button::builder()
            .icon_name("go-down-symbolic")
            .action_name("win.search-next")
            .tooltip_text("Next Match (n)")
            .build();
        let search_nav = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        search_nav.add_css_class("linked");
        search_nav.append(&search_prev);
        search_nav.append(&search_next);
        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        search_row.append(&search_entry);
        search_row.append(&search_label);
        search_row.append(&search_nav);
        let search_bar = gtk::SearchBar::builder()
            .child(
                &adw::Clamp::builder()
                    .maximum_size(560)
                    .child(&search_row)
                    .build(),
            )
            .show_close_button(true)
            .build();
        search_bar.connect_entry(&search_entry);

        let sidebar = Sidebar::new();
        let split = adw::OverlaySplitView::builder()
            .sidebar(&sidebar.widget)
            .content(&canvas)
            .show_sidebar(false)
            .min_sidebar_width(150.0)
            .max_sidebar_width(190.0)
            .sidebar_width_fraction(0.2)
            .build();
        stack.add_named(&split, Some("document"));
        stack.set_visible_child_name("empty");

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));

        let footer = Footer::new();

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&search_bar);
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
        let zoom_menu = gio::Menu::new();
        zoom_menu.append(Some("Zoom In"), Some("win.zoom-in"));
        zoom_menu.append(Some("Zoom Out"), Some("win.zoom-out"));
        zoom_menu.append(Some("Zoom to Fit"), Some("win.zoom-fit"));
        zoom_menu.append(Some("Zoom to Width"), Some("win.zoom-fit-width"));
        menu.append_section(None, &zoom_menu);
        let rotate_menu = gio::Menu::new();
        rotate_menu.append(Some("Rotate Page Left"), Some("win.rotate-page-left"));
        rotate_menu.append(Some("Rotate Page Right"), Some("win.rotate-page-right"));
        rotate_menu.append(Some("Rotate All Pages Left"), Some("win.rotate-all-left"));
        rotate_menu.append(Some("Rotate All Pages Right"), Some("win.rotate-all-right"));
        menu.append_section(None, &rotate_menu);
        let file_menu = gio::Menu::new();
        file_menu.append(Some("Save Changes"), Some("win.save"));
        file_menu.append(Some("Save As…"), Some("win.save-as"));
        menu.append_section(None, &file_menu);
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
            split,
            sidebar,
            search_bar,
            search_entry,
            search_label,
            state: RefCell::default(),
            rendered: RefCell::default(),
            rerender_scheduled: Cell::new(false),
            force_render: Cell::new(false),
            force_close: Cell::new(false),
            prompting: Cell::new(false),
        }));

        let weak = viewer.weak();
        viewer.0.sidebar.connect_page_selected(move |index| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.go_to(|_, _| index as i32, 0.0);
            }
        });

        viewer.setup_search();
        viewer.setup_actions();
        viewer.setup_keyboard();
        viewer.setup_canvas();
        viewer.setup_drop();
        viewer.setup_theme();
        viewer.refresh();

        let weak = viewer.weak();
        viewer
            .0
            .window
            .connect_close_request(move |_| match Self::upgrade(&weak) {
                Some(viewer) => viewer.confirm_close(),
                None => glib::Propagation::Proceed,
            });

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
            // Typing in the search field: let the field have the keys.
            let in_search = GtkWindowExt::focus(&viewer.0.window)
                .is_some_and(|w: gtk::Widget| w.is_ancestor(&viewer.0.search_bar));
            if in_search
                || viewer.0.window.visible_dialog().is_some()
                || viewer.0.context_menu.is_visible()
            {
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

        // The zoom percentage depends on the canvas size.
        let weak = self.weak();
        canvas.connect_resize(move |_, _, _| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.refresh();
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

        // Scroll: pan a zoomed page, otherwise turn pages; Ctrl+scroll zooms.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let weak = self.weak();
        scroll.connect_scroll_begin(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.state.borrow_mut().scroll_acc = 0.0;
            }
        });
        let weak = self.weak();
        scroll.connect_scroll(move |controller, dx, dy| match Self::upgrade(&weak) {
            Some(viewer) => viewer.on_scroll(controller, dx, dy),
            None => glib::Propagation::Proceed,
        });
        canvas.add_controller(scroll);

        // Touchpad pinch zoom.
        let pinch = gtk::GestureZoom::new();
        let weak = self.weak();
        pinch.connect_begin(move |_, _| {
            if let Some(viewer) = Self::upgrade(&weak)
                && let Some(layout) = viewer.layout()
            {
                viewer.0.state.borrow_mut().pinch_start = layout.scale;
            }
        });
        let weak = self.weak();
        pinch.connect_scale_changed(move |gesture, delta| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let start = viewer.0.state.borrow().pinch_start;
                let anchor = gesture.bounding_box_center();
                viewer.zoom_to(Zoom::Scale(start * delta), anchor, false);
            }
        });
        canvas.add_controller(pinch);

        // I-beam cursor over the page.
        let motion = gtk::EventControllerMotion::new();
        let weak = self.weak();
        motion.connect_motion(move |_, x, y| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.0.state.borrow_mut().pointer = Some((x, y));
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

    fn setup_search(&self) {
        let entry = &self.0.search_entry;

        let weak = self.weak();
        entry.connect_search_changed(move |entry| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.start_search(&entry.text());
            }
        });
        let weak = self.weak();
        entry.connect_activate(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(true);
            }
        });
        let weak = self.weak();
        entry.connect_next_match(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(true);
            }
        });
        let weak = self.weak();
        entry.connect_previous_match(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.search_step(false);
            }
        });
        let weak = self.weak();
        entry.connect_stop_search(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.close_search_bar();
            }
        });

        // Shift+Enter: previous match.
        let keys = gtk::EventControllerKey::new();
        let weak = self.weak();
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
            if enter
                && state.contains(gdk::ModifierType::SHIFT_MASK)
                && let Some(viewer) = Self::upgrade(&weak)
            {
                viewer.search_step(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        entry.add_controller(keys);

        // Closed with its close button: give the keyboard back to the page.
        let weak = self.weak();
        self.0
            .search_bar
            .connect_search_mode_enabled_notify(move |bar| {
                if !bar.is_search_mode()
                    && let Some(viewer) = Self::upgrade(&weak)
                {
                    viewer.0.canvas.grab_focus();
                    viewer.refresh();
                }
            });
    }

    fn open_search_bar(&self) {
        // Show the previous query again, so Enter continues where n/N left off.
        let query = self
            .0
            .state
            .borrow()
            .search
            .as_ref()
            .map(|s| s.query.clone());
        self.0.search_bar.set_search_mode(true);
        if let Some(query) = query {
            self.0.search_entry.set_text(&query);
        }
        self.0.search_entry.grab_focus();
        self.0.search_entry.select_region(0, -1);
        self.refresh();
    }

    fn close_search_bar(&self) {
        self.0.search_bar.set_search_mode(false);
        self.0.canvas.grab_focus();
        self.refresh();
    }

    /// Start (or restart) searching for `query`; an empty query stops.
    fn start_search(&self, query: &str) {
        // GtkSearchBar empties the field when it closes; keep the matches
        // then, so n / N go on working.
        if query.is_empty() && !self.0.search_bar.is_search_mode() {
            return;
        }
        let generation = {
            let mut state = self.0.state.borrow_mut();
            if state.search.as_ref().is_some_and(|s| s.query == query) {
                return;
            }
            state.search_generation += 1;
            state.search = match state.doc.as_ref() {
                Some(doc) if !query.is_empty() => Some(Search::new(
                    query,
                    doc.n_pages as usize,
                    doc.page.index() as usize,
                )),
                _ => None,
            };
            state.search.is_some().then_some(state.search_generation)
        };
        self.refresh();
        self.0.canvas.queue_draw();
        let Some(generation) = generation else { return };

        // Search page by page in idle time, a few milliseconds per slice.
        let weak = self.weak();
        glib::idle_add_local(move || {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::ControlFlow::Break;
            };
            let started = std::time::Instant::now();
            let mut redraw = false;
            let mut jump = false;
            let done = loop {
                let mut state = viewer.0.state.borrow_mut();
                let State {
                    doc,
                    search,
                    search_generation,
                    ..
                } = &mut *state;
                let (Some(doc), Some(search)) = (doc.as_ref(), search.as_mut()) else {
                    break true;
                };
                if *search_generation != generation {
                    break true;
                }
                let Some(index) = search.next_page() else {
                    break true;
                };
                let matches = doc
                    .document
                    .page(index as i32)
                    .map(|page| search::find_on_page(&page, &search.query))
                    .unwrap_or_default();
                jump |= search.record(index, matches);
                redraw |= index == doc.page.index() as usize;
                if search.is_done() {
                    break true;
                }
                if started.elapsed() > Duration::from_millis(8) {
                    break false;
                }
            };
            if jump {
                viewer.show_current_match();
            } else {
                viewer.refresh();
                if redraw {
                    viewer.0.canvas.queue_draw();
                }
            }
            if done {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Stop searching and remove the highlights.
    fn clear_search(&self) {
        {
            let mut state = self.0.state.borrow_mut();
            state.search = None;
            state.search_generation += 1;
        }
        self.0.search_entry.set_text("");
        self.refresh();
        self.0.canvas.queue_draw();
    }

    fn search_step(&self, forward: bool) {
        let moved = {
            let mut state = self.0.state.borrow_mut();
            let current = state.doc.as_ref().map_or(0, |d| d.page.index() as usize);
            state
                .search
                .as_mut()
                .and_then(|s| s.step(forward, current))
                .is_some()
        };
        if moved {
            self.show_current_match();
        }
    }

    /// Turn to the current match and, on a zoomed page, pan it into view.
    fn show_current_match(&self) {
        let target = {
            let state = self.0.state.borrow();
            state.search.as_ref().and_then(|s| {
                let (page, index) = s.current?;
                let (x1, y1, x2, y2) = *s.matches_on(page).get(index)?.rects.first()?;
                Some((page as i32, ((x1 + x2) / 2.0, (y1 + y2) / 2.0)))
            })
        };
        let Some((page, (cx, cy))) = target else {
            return;
        };
        self.go_to(|_, _| page, 0.0);

        if let Some(layout) = self.layout() {
            let mut state = self.0.state.borrow_mut();
            if let Some(doc) = state.doc.as_ref()
                && (layout.max_pan_x > 0.0 || layout.max_pan_y > 0.0)
            {
                let (w, h) = doc.page.size();
                let (rx, ry) = doc.rotation().apply(cx, cy, w, h);
                state.pan = (
                    rx * layout.scale - self.0.canvas.width() as f64 / 2.0,
                    ry * layout.scale - self.0.canvas.height() as f64 / 2.0,
                );
            }
        }
        self.refresh();
        self.0.canvas.queue_draw();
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
        self.open_with_password(file, None);
    }

    fn open_with_password(&self, file: &gio::File, password: Option<&str>) {
        match OpenDocument::load(file, password) {
            Ok(doc) => {
                {
                    let mut state = self.0.state.borrow_mut();
                    state.doc = Some(doc);
                    state.selection = Selection::None;
                    state.search = None;
                    state.search_generation += 1;
                    state.drag = None;
                    state.zoom = Zoom::Fit;
                    state.pan = (0.0, 0.0);
                }
                self.0.rendered.replace(None);
                self.sync_sidebar_document();
                self.0.stack.set_visible_child_name("document");
                self.0.canvas.grab_focus();
                self.refresh();
                self.0.canvas.queue_draw();
            }
            Err(LoadError::Encrypted { name }) => {
                self.ask_password(file, &name, password.is_some())
            }
            Err(LoadError::Failed(message)) => self.toast(&message),
        }
    }

    /// Ask for the password of an encrypted PDF, then open it with it.
    fn ask_password(&self, file: &gio::File, name: &str, retry: bool) {
        let entry = gtk::PasswordEntry::builder()
            .show_peek_icon(true)
            .activates_default(true)
            .placeholder_text("Password")
            .build();
        let dialog = adw::AlertDialog::builder()
            .heading(format!("“{name}” is password-protected"))
            .body(if retry {
                "The password was incorrect. Please try again."
            } else {
                "Enter the password to open this document."
            })
            .extra_child(&entry)
            .close_response("cancel")
            .default_response("open")
            .build();
        dialog.add_responses(&[("cancel", "_Cancel"), ("open", "_Open")]);
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);

        let weak = self.weak();
        let file = file.clone();
        let password = entry.clone();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if response == "open"
                    && let Some(viewer) = Self::upgrade(&weak)
                {
                    viewer.open_with_password(&file, Some(&password.text()));
                }
            },
        );
        entry.grab_focus();
    }

    /// Write unsaved changes into the PDF. Does nothing if there are none.
    /// Returns `false` if the changes could not be written.
    fn save(&self) -> bool {
        let (file, name, changes, index, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return true;
            };
            (
                doc.file.clone(),
                doc.name.clone(),
                doc.changes(),
                doc.page.index(),
                doc.password.clone(),
            )
        };
        if changes.is_empty() {
            self.toast("No changes to save");
            return true;
        }
        let Some(path) = file.path() else {
            self.toast("Only local files can be saved");
            return false;
        };
        if let Err(message) = save::save_rotations(&path, &changes, password.as_deref()) {
            self.toast(&format!("Could not save “{name}”: {message}"));
            return false;
        }

        // Reload: the rotation now lives in the file itself.
        match self.reload(&file, password.as_deref(), index) {
            Ok(()) => self.toast(&format!("Saved “{name}”")),
            // The changes are on disk; the window is just out of date.
            Err(message) => self.toast(&format!("Saved, but reloading failed: {message}")),
        }
        true
    }

    /// Show `file` again after it was written, at page `index`, without
    /// unsaved changes.
    fn reload(&self, file: &gio::File, password: Option<&str>, index: i32) -> Result<(), String> {
        let mut doc = match OpenDocument::load(file, password) {
            Ok(doc) => doc,
            Err(LoadError::Encrypted { .. }) => {
                return Err("the password was not accepted".into());
            }
            Err(LoadError::Failed(message)) => return Err(message),
        };
        if let Some(page) = doc.document.page(index) {
            doc.page = page;
        }
        {
            let mut state = self.0.state.borrow_mut();
            state.doc = Some(doc);
            // Selections and matches are stored in the old page orientation.
            state.selection = Selection::None;
            state.drag = None;
            state.search = None;
            state.search_generation += 1;
        }
        self.0.rendered.replace(None);
        self.sync_sidebar_document();
        self.refresh();
        self.0.canvas.queue_draw();
        Ok(())
    }

    /// Ask for a name, folder and optional password, then save there.
    fn save_as(&self) {
        let (file, name, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (doc.file.clone(), doc.name.clone(), doc.password.clone())
        };
        let Some(source) = file.path() else {
            self.toast("Only local files can be saved");
            return;
        };
        let folder = Rc::new(RefCell::new(
            source.parent().map(Path::to_owned).unwrap_or_default(),
        ));

        let cancel = gtk::Button::with_mnemonic("_Cancel");
        let save = gtk::Button::builder()
            .label("_Save")
            .use_underline(true)
            .css_classes(["suggested-action"])
            .build();
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);

        let name_row = adw::EntryRow::builder()
            .title("Name")
            .text(&name)
            .activates_default(true)
            .build();
        let folder_row = adw::ActionRow::builder()
            .title("Folder")
            .subtitle(display_folder(&folder.borrow()))
            .activatable(true)
            .build();
        folder_row.add_suffix(&gtk::Image::from_icon_name("folder-open-symbolic"));
        let file_group = adw::PreferencesGroup::new();
        file_group.add(&name_row);
        file_group.add(&folder_row);

        let encrypt_row = adw::SwitchRow::builder()
            .title("Encrypt")
            .subtitle("Require a password to open the PDF")
            .active(password.is_some())
            .build();
        let password_row = adw::PasswordEntryRow::builder()
            .title("Password")
            .activates_default(true)
            .build();
        let verify_row = adw::PasswordEntryRow::builder()
            .title("Verify Password")
            .activates_default(true)
            .build();
        if let Some(password) = &password {
            // Keep the current password unless it is changed.
            password_row.set_text(password);
            verify_row.set_text(password);
        }
        for row in [&password_row, &verify_row] {
            encrypt_row
                .bind_property("active", row, "visible")
                .sync_create()
                .build();
        }
        let security_group = adw::PreferencesGroup::new();
        security_group.add(&encrypt_row);
        security_group.add(&password_row);
        security_group.add(&verify_row);

        let page = adw::PreferencesPage::new();
        page.add(&file_group);
        page.add(&security_group);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title("Save As")
            .content_width(460)
            .child(&toolbar)
            .default_widget(&save)
            .focus_widget(&name_row)
            .build();

        // Save is possible with a name and, when encrypting, two equal
        // non-empty passwords.
        let validate = {
            let (name_row, encrypt_row) = (name_row.clone(), encrypt_row.clone());
            let (password_row, verify_row) = (password_row.clone(), verify_row.clone());
            let save = save.clone();
            Rc::new(move || {
                let name = name_row.text();
                let name = name.trim();
                let name_ok =
                    !name.is_empty() && !name.contains('/') && name != "." && name != "..";
                let encrypt = encrypt_row.is_active();
                let (password, verify) = (password_row.text(), verify_row.text());
                if encrypt && !verify.is_empty() && password != verify {
                    verify_row.add_css_class("error");
                } else {
                    verify_row.remove_css_class("error");
                }
                save.set_sensitive(
                    name_ok && (!encrypt || (!password.is_empty() && password == verify)),
                );
            })
        };
        validate();
        for row in [
            name_row.upcast_ref::<gtk::Editable>(),
            password_row.upcast_ref(),
            verify_row.upcast_ref(),
        ] {
            let validate = validate.clone();
            row.connect_changed(move |_| validate());
        }
        {
            let validate = validate.clone();
            encrypt_row.connect_active_notify(move |_| validate());
        }

        {
            let window = self.0.window.clone();
            let folder = folder.clone();
            folder_row.connect_activated(move |row| {
                let chooser = gtk::FileDialog::builder()
                    .title("Choose a Folder")
                    .modal(true)
                    .initial_folder(&gio::File::for_path(&*folder.borrow()))
                    .build();
                let (folder, row) = (folder.clone(), row.clone());
                chooser.select_folder(Some(&window), gio::Cancellable::NONE, move |result| {
                    if let Some(path) = result.ok().and_then(|f| f.path()) {
                        row.set_subtitle(&display_folder(&path));
                        folder.replace(path);
                    }
                });
            });
        }
        {
            let dialog = dialog.clone();
            cancel.connect_clicked(move |_| {
                dialog.close();
            });
        }
        {
            let weak = self.weak();
            let dialog = dialog.clone();
            save.connect_clicked(move |_| {
                let mut file_name = name_row.text().trim().to_owned();
                if !file_name.to_lowercase().ends_with(".pdf") {
                    file_name.push_str(".pdf");
                }
                let target = folder.borrow().join(file_name);
                let encrypt = encrypt_row
                    .is_active()
                    .then(|| password_row.text().to_string());
                dialog.close();
                if let Some(viewer) = Self::upgrade(&weak) {
                    viewer.save_as_to(target, encrypt, false);
                }
            });
        }
        dialog.present(Some(&self.0.window));
    }

    /// Save the document as `target`; asks first before replacing another
    /// existing file unless `confirmed`.
    fn save_as_to(&self, target: PathBuf, encrypt: Option<String>, confirmed: bool) {
        let (file, changes, index, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (
                doc.file.clone(),
                doc.changes(),
                doc.page.index(),
                doc.password.clone(),
            )
        };
        let Some(source) = file.path() else {
            return;
        };
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();

        let same_file = match (source.canonicalize(), target.canonicalize()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        if !confirmed && !same_file && target.exists() {
            let folder = target.parent().map(display_folder).unwrap_or_default();
            let dialog = adw::AlertDialog::builder()
                .heading(format!("Replace “{name}”?"))
                .body(format!(
                    "A file with this name already exists in “{folder}”. \
                     Replacing it overwrites its contents."
                ))
                .close_response("cancel")
                .default_response("cancel")
                .build();
            dialog.add_responses(&[("cancel", "_Cancel"), ("replace", "_Replace")]);
            dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
            let weak = self.weak();
            dialog.choose(
                Some(&self.0.window),
                gio::Cancellable::NONE,
                move |response| {
                    if response == "replace"
                        && let Some(viewer) = Self::upgrade(&weak)
                    {
                        viewer.save_as_to(target, encrypt, true);
                    }
                },
            );
            return;
        }

        if let Err(message) = save::save_as(
            &source,
            password.as_deref(),
            &changes,
            &target,
            encrypt.as_deref(),
        ) {
            self.toast(&format!("Could not save “{name}”: {message}"));
            return;
        }
        // From now on this window shows the new file.
        let new_file = gio::File::for_path(&target);
        match self.reload(&new_file, encrypt.as_deref(), index) {
            Ok(()) if encrypt.is_some() => self.toast(&format!("Saved “{name}”, encrypted")),
            Ok(()) => self.toast(&format!("Saved “{name}”")),
            Err(message) => self.toast(&format!("Saved, but opening failed: {message}")),
        }
    }

    fn is_edited(&self) -> bool {
        self.0
            .state
            .borrow()
            .doc
            .as_ref()
            .is_some_and(OpenDocument::is_edited)
    }

    /// Close-request handler: ask before discarding unsaved changes.
    fn confirm_close(&self) -> glib::Propagation {
        if self.0.force_close.get() || !self.is_edited() {
            return glib::Propagation::Proceed;
        }
        if self.0.prompting.replace(true) {
            // A prompt is already open; keep the window.
            return glib::Propagation::Stop;
        }

        let name = self
            .0
            .state
            .borrow()
            .doc
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_default();
        let dialog = adw::AlertDialog::builder()
            .heading(format!("Save changes to “{name}”?"))
            .body("Your page rotations will be lost if you don’t save them.")
            .close_response("cancel")
            .default_response("save")
            .build();
        dialog.add_responses(&[
            ("cancel", "_Cancel"),
            ("discard", "_Don’t Save"),
            ("save", "_Save"),
        ]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);

        let weak = self.weak();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                let Some(viewer) = Self::upgrade(&weak) else {
                    return;
                };
                viewer.0.prompting.set(false);
                let close = match response.as_str() {
                    "save" => viewer.save(),
                    "discard" => true,
                    _ => false,
                };
                if close {
                    viewer.0.force_close.set(true);
                    viewer.0.window.close();
                }
            },
        );
        glib::Propagation::Stop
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
            Command::NextPage => self.go_to(|current, _| current + 1, 0.0),
            Command::PrevPage => self.go_to(|current, _| current - 1, 0.0),
            Command::FirstPage => self.go_to(|_, _| 0, 0.0),
            Command::LastPage => self.go_to(|_, n| n - 1, 0.0),
            // With the thumbnails open, ↑ / ↓ move between pages like in Preview.
            Command::ScrollDown if self.0.split.shows_sidebar() => {
                self.go_to(|current, _| current + 1, 0.0)
            }
            Command::ScrollUp if self.0.split.shows_sidebar() => {
                self.go_to(|current, _| current - 1, 0.0)
            }
            Command::ScrollDown => self.scroll_vertically(KEY_SCROLL_STEP),
            Command::ScrollUp => self.scroll_vertically(-KEY_SCROLL_STEP),
            Command::ToggleSidebar => self.show_sidebar(!self.0.split.shows_sidebar()),
            Command::ScrollRight => self.scroll_horizontally(KEY_SCROLL_STEP),
            Command::ScrollLeft => self.scroll_horizontally(-KEY_SCROLL_STEP),
            Command::ZoomIn => self.zoom_step(true, None),
            Command::ZoomOut => self.zoom_step(false, None),
            Command::ZoomFit => self.zoom_to(Zoom::Fit, None, true),
            Command::ZoomFitWidth => {
                let fit_width = self.0.state.borrow().zoom == Zoom::FitWidth;
                let zoom = if fit_width { Zoom::Fit } else { Zoom::FitWidth };
                self.zoom_to(zoom, None, true);
            }
            Command::RotatePageRight => self.rotate(false, true),
            Command::RotatePageLeft => self.rotate(false, false),
            Command::RotateAllRight => self.rotate(true, true),
            Command::RotateAllLeft => self.rotate(true, false),
            Command::SelectPage => {
                let page = self.current_page();
                if let Some(page) = page {
                    self.set_selection(Selection::Page(page));
                }
            }
            Command::SelectDocument => self.set_selection(Selection::Document),
            // Esc closes the thumbnails first, then clears the selection.
            Command::ClearSelection if self.0.search_bar.is_search_mode() => {
                self.close_search_bar()
            }
            Command::ClearSelection if self.0.split.shows_sidebar() => self.show_sidebar(false),
            Command::ClearSelection => {
                self.set_selection(Selection::None);
                if self.0.state.borrow().search.is_some() {
                    self.clear_search();
                }
            }
            Command::Search => self.open_search_bar(),
            Command::SearchNext => self.search_step(true),
            Command::SearchPrev => self.search_step(false),
            Command::Copy => self.copy(),
            Command::Open => self.choose_file(),
            Command::Save => {
                self.save();
            }
            Command::SaveAs => self.save_as(),
            Command::Help => dialogs::show_help(&self.0.window),
            Command::About => dialogs::show_about(&self.0.window),
            Command::Quit => {
                // Close every window; each one asks about unsaved changes
                // and the application exits when the last one is gone.
                match self.0.window.application() {
                    Some(app) => app.windows().iter().for_each(|w| w.close()),
                    None => self.0.window.close(),
                }
            }
        }
    }

    fn current_page(&self) -> Option<i32> {
        self.0.state.borrow().doc.as_ref().map(|d| d.page.index())
    }

    /// Turn to the page `target(current, n_pages)`, scrolled vertically to
    /// `pan_y` (0 = top, `PAN_END` = bottom).
    fn go_to(&self, target: impl FnOnce(i32, i32) -> i32, pan_y: f64) {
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
            state.pan.1 = pan_y;
        }
        self.refresh();
        self.0.canvas.queue_draw();
    }

    // ---- zoom & scrolling ----------------------------------------------------

    /// Scroll by `(dx, dy)` logical pixels. Returns whether anything moved.
    fn pan_by(&self, dx: f64, dy: f64) -> bool {
        let Some(layout) = self.layout() else {
            return false;
        };
        // Rounded like the layout rounds it, so "nothing moved" is exact.
        let pan = (
            (layout.pan_x + dx).clamp(0.0, layout.max_pan_x).round(),
            (layout.pan_y + dy).clamp(0.0, layout.max_pan_y).round(),
        );
        if pan == (layout.pan_x, layout.pan_y) {
            return false;
        }
        self.0.state.borrow_mut().pan = pan;
        self.0.canvas.queue_draw();
        true
    }

    /// Arrow keys: scroll a zoomed page, turning the page at its ends.
    fn scroll_vertically(&self, dy: f64) {
        let Some(layout) = self.layout() else { return };
        if layout.max_pan_y > 0.0 && self.pan_by(0.0, dy) {
            return;
        }
        if dy > 0.0 {
            self.go_to(|current, _| current + 1, 0.0);
        } else {
            let pan_y = if layout.max_pan_y > 0.0 { PAN_END } else { 0.0 };
            self.go_to(|current, _| current - 1, pan_y);
        }
    }

    fn scroll_horizontally(&self, dx: f64) {
        let Some(layout) = self.layout() else { return };
        if layout.max_pan_x > 0.0 {
            self.pan_by(dx, 0.0);
        } else if dx > 0.0 {
            self.go_to(|current, _| current + 1, 0.0);
        } else {
            self.go_to(|current, _| current - 1, 0.0);
        }
    }

    /// Change the zoom, keeping the page point under `anchor` (default: the
    /// canvas centre) in place. `crisp` renders at the new scale right away
    /// instead of after a short delay (used for single steps, not gestures).
    fn zoom_to(&self, zoom: Zoom, anchor: Option<(f64, f64)>, crisp: bool) {
        let Some(layout) = self.layout() else { return };
        let zoom = match zoom {
            Zoom::Fit => Zoom::Fit,
            Zoom::FitWidth => Zoom::FitWidth,
            Zoom::Scale(scale) => Zoom::Scale(layout::clamp_scale(scale)),
        };
        let (ax, ay) = anchor.unwrap_or((
            self.0.canvas.width() as f64 / 2.0,
            self.0.canvas.height() as f64 / 2.0,
        ));
        {
            let mut state = self.0.state.borrow_mut();
            if state.zoom == zoom {
                return;
            }
            state.pan = match zoom {
                // Fitted views start at the top of the page.
                Zoom::Fit | Zoom::FitWidth => (0.0, 0.0),
                Zoom::Scale(scale) => layout.pan_for_zoom(ax, ay, scale),
            };
            state.zoom = zoom;
        }
        self.0.force_render.set(crisp);
        self.refresh();
        self.0.canvas.queue_draw();
    }

    /// Rotate the current page (or every page) by 90°.
    fn rotate(&self, all_pages: bool, clockwise: bool) {
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            let current = doc.page.index() as usize;
            for (index, rotation) in doc.rotations.iter_mut().enumerate() {
                if all_pages || index == current {
                    *rotation = rotation.turned(clockwise);
                }
            }
            state.pan = (0.0, 0.0);
        }
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_rotations(&doc.rotations);
        }
        self.0.force_render.set(true);
        self.refresh();
        self.0.canvas.queue_draw();
    }

    fn zoom_step(&self, zoom_in: bool, anchor: Option<(f64, f64)>) {
        if let Some(layout) = self.layout() {
            let scale = layout::step(layout.scale, zoom_in);
            self.zoom_to(Zoom::Scale(scale), anchor, true);
        }
    }

    fn on_scroll(
        &self,
        controller: &gtk::EventControllerScroll,
        dx: f64,
        dy: f64,
    ) -> glib::Propagation {
        let Some(layout) = self.layout() else {
            return glib::Propagation::Proceed;
        };
        let wheel = controller.unit() == gdk::ScrollUnit::Wheel;
        let modifiers = controller.current_event_state();

        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
            let factor = if wheel {
                1.1_f64.powf(-dy)
            } else {
                (1.0 - dy * 0.01).max(0.1)
            };
            let anchor = self.0.state.borrow().pointer;
            self.zoom_to(Zoom::Scale(layout.scale * factor), anchor, wheel);
            return glib::Propagation::Stop;
        }

        let (dx, dy) = if wheel && modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
            (dy, dx)
        } else {
            (dx, dy)
        };
        let zoomed = layout.max_pan_x > 0.0 || layout.max_pan_y > 0.0;
        if zoomed {
            let step = if wheel { WHEEL_SCROLL_STEP } else { 1.0 };
            // A touchpad stops at the page edge; a wheel keeps going and
            // turns the page, like in a single-page reader.
            if self.pan_by(dx * step, dy * step) || !wheel {
                return glib::Propagation::Stop;
            }
        }

        // Page turns, with an accumulator so touchpads need a real swipe.
        let now = glib::monotonic_time();
        let turn = {
            let mut state = self.0.state.borrow_mut();
            state.scroll_acc += if wheel { dy } else { dy / 40.0 };
            if now - state.last_scroll_us < SCROLL_COOLDOWN_US {
                state.scroll_acc = 0.0;
                0
            } else if state.scroll_acc.abs() >= 1.0 {
                let turn = state.scroll_acc.signum() as i32;
                state.scroll_acc = 0.0;
                state.last_scroll_us = now;
                turn
            } else {
                0
            }
        };
        match turn {
            1 => self.go_to(|current, _| current + 1, 0.0),
            -1 => {
                let pan_y = if layout.max_pan_y > 0.0 { PAN_END } else { 0.0 };
                self.go_to(|current, _| current - 1, pan_y)
            }
            _ => {}
        }
        glib::Propagation::Stop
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

    fn show_sidebar(&self, show: bool) {
        self.0.split.set_show_sidebar(show);
        self.refresh();
    }

    /// Hand the current document to the thumbnail sidebar.
    fn sync_sidebar_document(&self) {
        if let Some(doc) = self.0.state.borrow().doc.as_ref() {
            self.0.sidebar.set_document(&doc.document, &doc.rotations);
        }
    }

    /// Sync title, actions, footer and sidebar with the state.
    fn refresh(&self) {
        self.refresh_widgets();
        let current = self.current_page();
        if let Some(index) = current {
            self.0.sidebar.select(index as u32);
        }
    }

    fn refresh_widgets(&self) {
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
                let scale = self.layout().map_or(1.0, |l| l.scale);
                let title = if doc.is_edited() {
                    format!("{} — Edited", doc.name)
                } else {
                    doc.name.clone()
                };
                self.0.title.set_title(&title);
                let degrees = doc.rotation().degrees();
                let rotated = if degrees == 0 {
                    String::new()
                } else {
                    format!(" · {degrees}°")
                };
                self.0.title.set_subtitle(&format!(
                    "Page {} of {} · {}%{rotated}",
                    index + 1,
                    doc.n_pages,
                    (scale * 100.0).round()
                ));
                enable("zoom-in", scale < layout::MAX_SCALE);
                enable("zoom-out", scale > layout::MIN_SCALE);
                enable("zoom-fit", state.zoom != Zoom::Fit);
                enable("zoom-fit-width", true);
                for name in [
                    "scroll-up",
                    "scroll-down",
                    "scroll-left",
                    "scroll-right",
                    "rotate-page-right",
                    "rotate-page-left",
                    "rotate-all-right",
                    "rotate-all-left",
                    "save",
                    "save-as",
                ] {
                    enable(name, true);
                }
                window.set_title(Some(&format!("{title} — {}", crate::APP_NAME)));
                enable("prev-page", index > 0);
                enable("first-page", index > 0);
                enable("next-page", index + 1 < doc.n_pages);
                enable("last-page", index + 1 < doc.n_pages);
                enable("select-page", true);
                enable("select-document", true);
                enable("copy", has_selection);
                let search_status = state.search.as_ref().map(|s| {
                    let more = if s.is_done() { "" } else { "+" };
                    match (s.position(), s.total()) {
                        (_, 0) if s.is_done() => "No matches".to_owned(),
                        (_, 0) => "Searching…".to_owned(),
                        (Some(pos), total) => format!("{pos} of {total}{more}"),
                        (None, total) => format!("{total}{more} matches"),
                    }
                });
                let has_matches = state.search.as_ref().is_some_and(|s| s.total() > 0);
                self.0
                    .search_label
                    .set_label(search_status.as_deref().unwrap_or(""));
                enable(
                    "clear-selection",
                    has_selection
                        || self.0.split.shows_sidebar()
                        || self.0.search_bar.is_search_mode()
                        || state.search.is_some(),
                );
                enable("toggle-sidebar", true);
                enable("search", true);
                enable("search-next", has_matches);
                enable("search-prev", has_matches);
                let status = match (&search_status, has_selection) {
                    (Some(found), false) => format!(
                        "“{}”: {found}",
                        state.search.as_ref().map_or("", |s| s.query.as_str())
                    ),
                    _ => state.selection.describe(doc.n_pages),
                };
                self.0.footer.set_status(&status);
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
                    "zoom-in",
                    "zoom-out",
                    "zoom-fit",
                    "zoom-fit-width",
                    "scroll-up",
                    "scroll-down",
                    "scroll-left",
                    "scroll-right",
                    "rotate-page-right",
                    "rotate-page-left",
                    "rotate-all-right",
                    "rotate-all-left",
                    "save",
                    "save-as",
                    "toggle-sidebar",
                    "search",
                    "search-next",
                    "search-prev",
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
        let (w, h) = state.doc.as_ref()?.display_size();
        Some(PageLayout::place(
            self.0.canvas.width() as f64,
            self.0.canvas.height() as f64,
            w,
            h,
            state.zoom,
            state.pan,
        ))
    }

    /// Widget position → unrotated page point.
    fn page_point(&self, layout: PageLayout, x: f64, y: f64) -> Option<(f64, f64)> {
        let state = self.0.state.borrow();
        Some(state.doc.as_ref()?.to_page(layout.to_page(x, y)))
    }

    fn begin_selection(&self, x: f64, y: f64) {
        let Some(layout) = self.layout() else { return };
        let Some(anchor) = self.page_point(layout, x, y) else {
            return;
        };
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
        let Some((x2, y2)) = self.page_point(layout, x, y) else {
            return;
        };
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
        let (page_w, page_h) = doc.display_size();
        let layout = PageLayout::place(width, height, page_w, page_h, state.zoom, state.pan);
        let rotation = doc.rotation();

        // ---- page bitmap: render the visible area at device resolution ----
        let ds = self.device_scale();
        let scale = layout.scale * ds;
        let index = doc.page.index();
        let (vx0, vy0, vx1, vy1) = layout.visible(width, height);
        let needed = (
            (vx0 * ds).floor() as i32,
            (vy0 * ds).floor() as i32,
            (vx1 * ds).ceil() as i32,
            (vy1 * ds).ceil() as i32,
        );

        let mut rendered = self.0.rendered.borrow_mut();
        let covered = rendered
            .as_ref()
            .is_some_and(|r| r.covers(index, rotation, scale, needed));
        let rescaling = rendered.as_ref().is_some_and(|r| {
            r.index == index && r.rotation == rotation && (r.scale - scale).abs() >= 1e-9
        });

        if !covered && needed.2 > needed.0 && needed.3 > needed.1 {
            if rescaling && !self.0.force_render.get() {
                // Resizing or pinching: show the old bitmap scaled and
                // re-render once things settle.
                self.schedule_rerender();
            } else {
                // Render the visible area plus slack for panning.
                let slack_x = (width * ds / 4.0) as i32;
                let slack_y = (height * ds / 4.0) as i32;
                let page_px_w = (layout.width() * ds).ceil() as i32;
                let page_px_h = (layout.height() * ds).ceil() as i32;
                let x = (needed.0 - slack_x).max(0);
                let y = (needed.1 - slack_y).max(0);
                let w = (needed.2 + slack_x).min(page_px_w) - x;
                let h = (needed.3 + slack_y).min(page_px_h) - y;
                match render_area(&doc.page, rotation, scale, x, y, w.max(1), h.max(1)) {
                    Ok(surface) => {
                        *rendered = Some(Rendered {
                            index,
                            rotation,
                            scale,
                            x,
                            y,
                            width: w.max(1),
                            height: h.max(1),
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
        if let Some(r) = rendered
            .as_ref()
            .filter(|r| r.index == index && r.rotation == rotation)
        {
            cr.clip();
            // Logical pixels per rendered device pixel.
            let f = layout.scale / r.scale;
            cr.translate(layout.x + r.x as f64 * f, layout.y + r.y as f64 * f);
            cr.scale(f, f);
            if cr.set_source_surface(&r.surface, 0.0, 0.0).is_ok() {
                cr.source().set_filter(cairo::Filter::Good);
                cr.paint().ok();
            }
        }
        cr.restore().ok();

        // ---- selection highlight (multiplied, so text stays crisp) ----
        let rects = state.selection.highlight_rects(&doc.page, layout.scale);
        if !rects.is_empty() {
            // The rectangles are in unrotated page space at `layout.scale`.
            let (w, h) = doc.page.size();
            let (xx, yx, xy, yy, x0, y0) = rotation.matrix(w * layout.scale, h * layout.scale);
            cr.save().ok();
            cr.translate(layout.x, layout.y);
            cr.transform(cairo::Matrix::new(xx, yx, xy, yy, x0, y0));
            cr.set_operator(cairo::Operator::Multiply);
            cr.set_source_rgb(0.68, 0.82, 1.0);
            for (x, y, w, h) in rects {
                cr.rectangle(x, y, w, h);
            }
            cr.fill().ok();
            cr.restore().ok();
        }

        // ---- search matches: yellow, the current one orange ----
        if let Some(search) = state.search.as_ref() {
            let page_index = index as usize;
            let matches = search.matches_on(page_index);
            if !matches.is_empty() {
                let (w, h) = doc.page.size();
                let (xx, yx, xy, yy, x0, y0) = rotation.matrix(w, h);
                cr.save().ok();
                cr.translate(layout.x, layout.y);
                cr.scale(layout.scale, layout.scale);
                cr.transform(cairo::Matrix::new(xx, yx, xy, yy, x0, y0));
                cr.set_operator(cairo::Operator::Multiply);
                for (i, m) in matches.iter().enumerate() {
                    if search.current == Some((page_index, i)) {
                        cr.set_source_rgb(1.0, 0.62, 0.15);
                    } else {
                        cr.set_source_rgb(1.0, 0.93, 0.35);
                    }
                    for &(x1, y1, x2, y2) in &m.rects {
                        // A little padding, like a highlighter pen.
                        cr.rectangle(x1 - 1.0, y1 - 1.0, x2 - x1 + 2.0, y2 - y1 + 2.0);
                    }
                    cr.fill().ok();
                }
                cr.restore().ok();
            }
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

/// A folder for display, with the home folder shortened to `~`.
fn display_folder(path: &Path) -> String {
    let home = glib::home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}
