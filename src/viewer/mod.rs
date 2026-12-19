//! The main window: header bar, page canvas, sidebar and footer, plus the
//! state and signal wiring that ties them to an open document. `canvas.rs`
//! handles pointer input, `draw.rs` paints the page, `find.rs` drives the
//! search bar, and the sibling modules not documented here (`document.rs`,
//! `files.rs`, `highlight.rs`, `navigation.rs`, `redact.rs`) hold the
//! document model and the rest of the interaction logic.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gdk, gio, glib};

use crate::attachments::Attachments;
use crate::commands::{self, COMMANDS, Command};
use crate::contents::Contents;
use crate::dialogs;
use crate::footer::Footer;
use crate::layout::{self, PageLayout, Zoom};
use crate::page::PageRef;
use crate::search::Search;
use crate::selection::Selection;
use crate::sidebar::Sidebar;

mod canvas;
mod document;
mod draw;
mod files;
mod find;
mod forms;
mod highlight;
mod links;
mod markup;
mod navigation;
mod ocr;
mod present;
mod print;
mod redact;
mod sign;
mod tool;

use canvas::{ClickTracker, Drag};
use document::OpenDocument;
use draw::{RenderJobs, Rendered};

/// How far the arrow keys scroll a zoomed page, in logical pixels.
const KEY_SCROLL_STEP: f64 = 64.0;

/// Everything about the open document and the interaction with it.
#[derive(Default)]
struct State {
    doc: Option<OpenDocument>,
    selection: Selection,
    /// Anchor and granularity of an in-progress text-selection drag.
    drag: Option<Drag>,
    clicks: ClickTracker,
    /// When the last scroll event arrived, to tell a fresh gesture from a
    /// continuing one.
    last_scroll_us: i64,
    /// Scroll distance accumulated since the last page turn (trackpads send
    /// many small events, so turning needs a threshold).
    scroll_acc: f64,
    zoom: Zoom,
    pan: (f64, f64),
    /// Two pages side by side.
    two_pages: bool,
    /// The page (position) a file was left at and its scroll offsets in
    /// points, to scroll to once the canvas has its size.
    restore: Option<(i32, (f64, f64))>,
    /// Last known pointer position, for the cursor shape.
    pointer: Option<(f64, f64)>,
    /// The zoom scale when a pinch gesture began, scaled by its delta.
    pinch_start: f64,
    /// The in-document search in progress, if the bar is open (or was,
    /// before it was closed without clearing the matches).
    search: Option<Search>,
    /// Bumped whenever a search starts or stops, to cancel stale workers.
    search_generation: u64,
    /// What dragging on the page does: select text, or draw one
    /// redaction or markup.
    tool: tool::Tool,
    /// The tool armed when the mouse button went down, for its release.
    pressed_with: tool::Tool,
    /// The redaction being dragged: its corners in page points.
    redact_drag: Option<((f64, f64), (f64, f64))>,
    /// The markup rectangle being dragged: its corners in page points.
    markup_drag: Option<((f64, f64), (f64, f64))>,
    /// The markup just drawn, waiting for a color choice in the popover
    /// (its index in `OpenDocument::markups`).
    pending_markup: Option<usize>,
    /// Your signature, once kept or drawn.
    signature: Option<crate::signature::Signature>,
    /// The area the signature is being placed over: its corners in page
    /// points.
    sign_drag: Option<((f64, f64), (f64, f64))>,
    /// The width the last signature was placed or resized to, in points:
    /// the next one is placed as wide.
    sign_width: Option<f64>,
    /// A placed signature being moved or resized.
    sign_edit: Option<sign::SignEdit>,
    /// The placed signature under the pointer, framed to show it can be
    /// moved and resized (its index in `OpenDocument::markups`).
    sign_hover: Option<usize>,
}

/// The window's widgets and state, shared by all signal handlers.
struct Inner {
    window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    /// Switches between the "no document" page and the sidebar+canvas view.
    stack: gtk::Stack,
    canvas: gtk::DrawingArea,
    context_menu: gtk::PopoverMenu,
    /// Shown next to a markup rectangle just drawn, or clicked again in
    /// markup mode to edit it: a row of border-color swatches and a delete
    /// button above `markup_text_view`, focused as soon as it is shown,
    /// for typing a label into the rectangle. Closes (and commits the
    /// markup) on Esc or a click outside it, both handled by the popover
    /// itself.
    markup_popover: gtk::Popover,
    /// `markup_popover`'s text view, kept here (rather than only local to
    /// `Viewer::setup_markup_popover`) so editing an already-drawn markup
    /// can fill it with that markup's current text before showing it.
    markup_text_view: gtk::TextView,
    /// Shown by a signature just placed, or clicked: its ink colors, a
    /// new signature, and delete.
    signature_popover: gtk::Popover,
    toasts: adw::ToastOverlay,
    footer: Footer,
    split: adw::OverlaySplitView,
    /// The form fields of the page shown, read once per page.
    fields: RefCell<Option<(PageRef, Vec<crate::forms::Field>)>>,
    /// The editor of a text or choice field.
    field_popover: gtk::Popover,
    /// The field being edited, and how to read what was entered: taken
    /// when the editor closes, or by Esc to discard it.
    field_editing: RefCell<Option<FieldEditing>>,
    toolbar: adw::ToolbarView,
    /// The view to come back to, while presenting.
    presenting: RefCell<Option<present::Before>>,
    /// Counts pointer moves while presenting, to hide it once they stop.
    pointer_moves: Cell<u64>,
    sidebar: Sidebar,
    contents: Contents,
    attachments: Attachments,
    /// Thumbnails ("pages") or table of contents ("contents").
    side_stack: gtk::Stack,
    side_switcher: gtk::StackSwitcher,
    search_bar: gtk::SearchBar,
    search_entry: gtk::SearchEntry,
    search_label: gtk::Label,
    state: RefCell<State>,
    /// The bitmap last painted to the canvas, kept to avoid a blank page
    /// while a new one renders (see `draw.rs`).
    rendered: RefCell<Vec<Rendered>>,
    /// What the worker is rendering or last failed, so `draw` does not
    /// resubmit a request already in flight.
    render_jobs: RefCell<RenderJobs>,
    /// A delayed full-quality re-render (after a resize or pinch) is
    /// pending.
    rerender_scheduled: Cell<bool>,
    /// Set once the user chose to close despite unsaved changes.
    force_close: Cell<bool>,
    /// A "save changes?" prompt is open.
    prompting: Cell<bool>,
    /// A file is being written on a worker thread.
    saving: Cell<bool>,
    /// The window was asked to close while saving; close when done.
    close_after_save: Cell<bool>,
    /// "Saving…", shown when writing takes a moment.
    busy_toast: RefCell<Option<adw::Toast>>,
    /// The languages text was last recognized in, for this session.
    ocr_languages: RefCell<Option<Vec<String>>>,
    /// The printer and settings last printed with, for this session.
    print_settings: RefCell<Option<gtk::PrintSettings>>,
    /// The look for a page to recognize, for the footer's hint.
    recognizable: RefCell<ocr::Lookout>,
    /// Render at the current scale on the next draw instead of showing a
    /// scaled stale bitmap.
    force_render: Cell<bool>,
}

/// One document window. Cheap to clone; signal handlers hold weak
/// references, the window owns the last strong one.
#[derive(Clone)]
pub struct Viewer(Rc<Inner>);

impl Viewer {
    /// Build the window: header bar, search bar, canvas, sidebar and
    /// footer, wrapped in an `adw::ToolbarView`; then wire up actions,
    /// keyboard shortcuts, drag-and-drop and the canvas's draw function.
    /// Returns it unpresented; call `present` to show it.
    pub fn new(app: &adw::Application) -> Self {
        let title = adw::WindowTitle::new(crate::APP_NAME, "");
        let header = header_bar(&title);
        let (search_bar, search_entry, search_label) = search_bar();

        let canvas = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .css_classes(["makula-canvas"])
            .build();

        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::Crossfade)
            .build();
        stack.add_named(&empty_page(), Some("empty"));
        // The sidebar shows the thumbnails or the table of contents; the
        // switcher between them only for documents that have one.
        let sidebar = Sidebar::new();
        let contents = Contents::new();
        let side_stack = gtk::Stack::builder().vexpand(true).build();
        side_stack.add_titled(&sidebar.widget, Some("pages"), "Pages");
        side_stack.add_titled(&contents.widget, Some("contents"), "Contents");
        let attachments = Attachments::new();
        side_stack.add_titled(&attachments.widget, Some("attachments"), "Attachments");
        let side_switcher = gtk::StackSwitcher::builder()
            .stack(&side_stack)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .margin_bottom(6)
            .visible(false)
            .build();
        let side = gtk::Box::new(gtk::Orientation::Vertical, 0);
        side.append(&side_switcher);
        side.append(&side_stack);
        let split = adw::OverlaySplitView::builder()
            .sidebar(&side)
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

        let context_menu = gtk::PopoverMenu::from_model(Some(&context_menu_model()));
        context_menu.set_parent(&canvas);
        context_menu.set_has_arrow(false);
        context_menu.set_halign(gtk::Align::Start);

        let markup_popover = gtk::Popover::new();
        markup_popover.set_parent(&canvas);
        markup_popover.set_autohide(true);
        let signature_popover = gtk::Popover::new();
        signature_popover.set_parent(&canvas);
        signature_popover.set_autohide(true);

        // Popovers attached with `set_parent` must be detached before the
        // canvas is freed, or GTK warns when the window closes.
        let field_popover = gtk::Popover::builder()
            .position(gtk::PositionType::Bottom)
            .autohide(true)
            .build();
        field_popover.set_parent(&canvas);
        canvas.connect_destroy({
            let popovers = [
                context_menu.clone().upcast::<gtk::Widget>(),
                markup_popover.clone().upcast(),
                signature_popover.clone().upcast(),
                field_popover.clone().upcast(),
            ];
            move |_| popovers.iter().for_each(|p| p.unparent())
        });

        let markup_text_view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::Word)
            .width_request(160)
            .height_request(72)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();

        let viewer = Viewer(Rc::new(Inner {
            window,
            title,
            stack,
            canvas,
            context_menu,
            markup_popover,
            markup_text_view,
            signature_popover,
            toasts,
            footer,
            split,
            fields: RefCell::default(),
            field_popover,
            field_editing: RefCell::default(),
            toolbar: toolbar.clone(),
            presenting: RefCell::default(),
            pointer_moves: Cell::default(),
            sidebar,
            contents,
            attachments,
            side_stack,
            side_switcher,
            search_bar,
            search_entry,
            search_label,
            state: RefCell::default(),
            rendered: RefCell::default(),
            render_jobs: RefCell::default(),
            rerender_scheduled: Cell::new(false),
            force_render: Cell::new(false),
            force_close: Cell::new(false),
            prompting: Cell::new(false),
            saving: Cell::new(false),
            close_after_save: Cell::new(false),
            busy_toast: RefCell::default(),
            ocr_languages: RefCell::default(),
            print_settings: RefCell::default(),
            recognizable: RefCell::default(),
        }));

        let weak = viewer.weak();
        viewer.0.attachments.connect_save(move |index, name| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.save_attachment(index, &name);
            }
        });

        // The table of contents leads to pages of the document's own file.
        let weak = viewer.weak();
        viewer.0.contents.connect_follow(move |target| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.follow(target, 0);
            }
        });
        let weak = viewer.weak();
        viewer
            .0
            .side_stack
            .connect_visible_child_name_notify(move |_| {
                if let Some(viewer) = Self::upgrade(&weak) {
                    viewer.refresh();
                }
            });

        let weak = viewer.weak();
        viewer.0.sidebar.connect_selection_changed(move |target| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.thumbnails_selected(target);
            }
        });

        let weak = viewer.weak();
        viewer.0.sidebar.connect_pages_moved(move |positions, gap| {
            if let Some(viewer) = Self::upgrade(&weak) {
                let positions: Vec<i32> = positions.into_iter().map(|p| p as i32).collect();
                viewer.move_pages(&positions, gap as i32);
            }
        });

        viewer.setup_search();
        viewer.setup_actions();
        viewer.setup_keyboard();
        viewer.setup_canvas();
        viewer.setup_markup_popover();
        viewer.setup_signature_popover();
        viewer.setup_field_editor();
        viewer.setup_drop();
        viewer.refresh();

        // Widgets and timers only hold weak references to the viewer; this
        // handler owns the one strong reference and lets go of it once the
        // window really closes. (The state holds the window, so waiting for
        // "destroy" would wait forever: each would keep the other alive.)
        let owner = RefCell::new(Some(viewer.clone()));
        let weak = viewer.weak();
        viewer.0.window.connect_fullscreened_notify(move |_| {
            if let Some(viewer) = Self::upgrade(&weak) {
                viewer.fullscreen_changed();
            }
        });
        viewer.0.window.connect_close_request(move |_| {
            let Some(viewer) = owner.borrow().clone() else {
                return glib::Propagation::Proceed;
            };
            let decision = viewer.confirm_close();
            if decision == glib::Propagation::Proceed {
                viewer.remember_position();
                owner.take();
            }
            decision
        });
        viewer
    }

    pub fn present(&self) {
        self.0.window.present();
    }

    /// A weak handle for signal closures, so they don't keep the window
    /// alive after it closes.
    fn weak(&self) -> Weak<Inner> {
        Rc::downgrade(&self.0)
    }

    /// Recover the `Viewer` a signal handler closed over, if the window
    /// still exists.
    fn upgrade(weak: &Weak<Inner>) -> Option<Viewer> {
        weak.upgrade().map(Viewer)
    }

    /// Register a `win.*` action for every command, each calling `execute`.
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

    /// Map key presses to commands and activate the matching action, unless
    /// a dialog, the context menu or the search field wants the key instead.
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
                || viewer.markup_popover_visible()
                || viewer.0.signature_popover.is_visible()
                || viewer.field_editor_open()
            {
                return glib::Propagation::Proceed;
            }
            let command = if viewer.is_presenting() {
                commands::for_presenting_key(key, state)
            } else {
                commands::for_key(key, state)
            };
            match command {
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

    /// Open a file dropped anywhere on the window.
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

    /// Run `command`, the single dispatch point for every action, button,
    /// menu entry and shortcut. A no-op if `can_execute` currently forbids it.
    fn execute(&self, command: Command) {
        // Disabled actions never reach here; this also covers direct calls.
        let allowed = {
            let scale = self.layout().map_or(1.0, |l| l.scale);
            self.can_execute(command, &self.0.state.borrow(), scale)
        };
        if !allowed {
            return;
        }
        match command {
            Command::NextPage => self.turn(true, 0.0),
            Command::PrevPage => self.turn(false, 0.0),
            Command::FirstPage => self.go_to(|_, _| 0, 0.0),
            Command::LastPage => self.go_to(|_, n| n - 1, 0.0),
            Command::Back => self.go_back(),
            // With the thumbnails open, ↑ / ↓ move between pages like in Preview.
            Command::ScrollDown if self.0.split.shows_sidebar() => self.turn(true, 0.0),
            Command::ScrollUp if self.0.split.shows_sidebar() => self.turn(false, 0.0),
            Command::ScrollDown => self.scroll_vertically(KEY_SCROLL_STEP),
            Command::ScrollUp => self.scroll_vertically(-KEY_SCROLL_STEP),
            Command::ToggleSidebar => self.show_side("pages"),
            Command::Contents => self.show_side("contents"),
            Command::Present => self.toggle_presenting(),
            Command::TwoPages => self.toggle_two_pages(),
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
                let page = self.0.state.borrow().doc.as_ref().map(|d| d.current);
                if let Some(page) = page {
                    self.set_selection(Selection::Page(page));
                }
            }
            Command::DeletePage => self.delete_pages(),
            Command::InsertPages => self.choose_pages_to_insert(),
            Command::Undo => self.undo(),
            Command::SelectDocument => self.set_selection(Selection::Document),
            // Esc closes the thumbnails first, then clears the selection.
            Command::Redact => {
                let tool = self.0.state.borrow().tool.pressed(tool::Tool::Redact);
                self.set_tool(tool);
            }
            Command::Markup => {
                let tool = self.0.state.borrow().tool.pressed(tool::Tool::Markup);
                self.set_tool(tool);
            }
            Command::Sign => self.sign(),
            Command::NewSignature => self.sign_anew(),
            // Esc puts an armed redact or markup tool away first.
            Command::ClearSelection if self.0.state.borrow().tool.cancelled().is_some() => {
                self.set_tool(tool::Tool::Select)
            }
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
            Command::Highlight => self.highlight_selection(),
            Command::Ocr => self.recognize_text(),
            Command::Open => self.choose_file(),
            Command::Save => self.save(|_, _| {}),
            Command::SaveAs => self.save_as(),
            Command::Print => self.print(),
            Command::Help => {
                let info = self.0.state.borrow().doc.as_ref().map(OpenDocument::info);
                dialogs::show_help(&self.0.window, info);
            }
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

    fn toast(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_timeout(2);
        self.0.toasts.add_toast(toast);
    }

    /// The selected thumbnails changed: show `target`, or, if the current
    /// page is no longer selected, the first selected one.
    fn thumbnails_selected(&self, target: Option<u32>) {
        let target = target.or_else(|| {
            let selected = self.0.sidebar.selected();
            let current = self.current_page()? as u32;
            selected
                .first()
                .copied()
                .filter(|_| !selected.contains(&current))
        });
        if let Some(target) = target {
            self.go_to(|_, _| target as i32, 0.0);
        }
        // The enabled commands depend on the selection.
        self.refresh();
    }

    fn show_sidebar(&self, show: bool) {
        self.0.split.set_show_sidebar(show);
        self.refresh();
    }

    /// Show the sidebar with `view`, "pages" or "contents"; hide it if it
    /// already shows that.
    pub(super) fn show_side(&self, view: &str) {
        let shown = self.0.split.shows_sidebar();
        if shown && self.0.side_stack.visible_child_name().as_deref() == Some(view) {
            self.show_sidebar(false);
        } else {
            self.0.side_stack.set_visible_child_name(view);
            self.show_sidebar(true);
        }
    }

    /// Whether the page thumbnails are on screen: their selection counts
    /// only then.
    pub(super) fn shows_thumbnails(&self) -> bool {
        self.0.split.shows_sidebar()
            && self.0.side_stack.visible_child_name().as_deref() == Some("pages")
    }

    /// Sync the widgets with the state and redraw the page.
    fn update_view(&self) {
        self.refresh();
        self.0.canvas.queue_draw();
    }

    /// Sync title, actions, footer and sidebar with the state.
    fn refresh(&self) {
        self.restore_pan();
        self.refresh_widgets();
        let current = self.current_page();
        if let Some(index) = current {
            self.0.sidebar.select(index as u32);
        }
        let has_outline = self
            .0
            .state
            .borrow()
            .doc
            .as_ref()
            .is_some_and(|d| d.has_outline);
        self.0.footer.set_shown(Command::Contents, has_outline);
        if let Some(current) = current
            && self.0.split.shows_sidebar()
            && self.0.side_stack.visible_child_name().as_deref() == Some("contents")
        {
            let state = self.0.state.borrow();
            if let Some(doc) = state.doc.as_ref() {
                self.0.contents.mark(
                    |target| match target {
                        crate::links::Target::Page { index, .. } => {
                            doc.pages.position_of(crate::page::PageRef::own(*index))
                        }
                        _ => None,
                    },
                    current,
                );
            }
        }
    }

    /// Update the window title, the enabled state of every action, the
    /// search match count and the footer status to match the current state.
    fn refresh_widgets(&self) {
        let state = self.0.state.borrow();
        let scale = self.layout().map_or(1.0, |l| l.scale);
        let situation = self.situation(scale);
        for info in COMMANDS {
            if let Some(action) = self
                .0
                .window
                .lookup_action(info.action)
                .and_then(|a| a.downcast::<gio::SimpleAction>().ok())
            {
                action.set_enabled(enabled(info.command, &state, &situation));
            }
        }

        self.look_for_pages_to_recognize(state.doc.as_ref());
        let Some(doc) = state.doc.as_ref() else {
            self.0.window.set_title(Some(crate::APP_NAME));
            self.0.title.set_title(crate::APP_NAME);
            self.0.title.set_subtitle("");
            self.0.search_label.set_label("");
            self.0.footer.set_status("");
            return;
        };

        let title = if doc.is_edited() {
            format!("{} — Edited", doc.name)
        } else {
            doc.name.clone()
        };
        self.0
            .window
            .set_title(Some(&format!("{title} — {}", crate::APP_NAME)));
        self.0.title.set_title(&title);
        let degrees = doc.rotation().degrees();
        let rotated = if degrees == 0 {
            String::new()
        } else {
            format!(" · {degrees}°")
        };
        let first = first_shown(doc.position(), state.two_pages);
        let pages = if state.two_pages && first + 1 < doc.n_pages() {
            format!("Pages {}–{}", first + 1, first + 2)
        } else {
            format!("Page {}", doc.position() + 1)
        };
        self.0.title.set_subtitle(&format!(
            "{pages} of {} · {}%{rotated}",
            doc.n_pages(),
            (scale * 100.0).round()
        ));

        let search_status = state.search.as_ref().map(|s| {
            let more = if s.is_done() && !s.is_truncated() {
                ""
            } else {
                "+"
            };
            match (s.position(), s.total()) {
                (_, 0) if s.is_done() => "No matches".to_owned(),
                (_, 0) => "Searching…".to_owned(),
                (Some(pos), total) => format!("{pos} of {total}{more}"),
                (None, total) => format!("{total}{more} matches"),
            }
        });
        self.0
            .search_label
            .set_label(search_status.as_deref().unwrap_or(""));
        let pending = doc
            .redactions
            .iter()
            .filter(|(page, _)| doc.pages.position_of(*page).is_some())
            .count();
        let pending_highlights = doc
            .highlights
            .iter()
            .filter(|(page, _)| doc.pages.position_of(*page).is_some())
            .count();
        let pending_markups = doc
            .markups
            .iter()
            .filter(|(page, _)| doc.pages.position_of(*page).is_some())
            .count();
        let status = match (search_status, &state.search) {
            _ if state.tool == tool::Tool::Redact => {
                "Redact: drag once over what to remove when saving · Esc to cancel".to_owned()
            }
            _ if state.tool == tool::Tool::Markup => {
                "Mark: drag once to mark an area · Esc to cancel".to_owned()
            }
            _ if state.tool == tool::Tool::Sign => {
                "Sign: click where your signature goes, or drag the area it fills · Esc to cancel"
                    .to_owned()
            }
            (Some(found), Some(search)) if state.selection.is_none() => {
                format!("“{}”: {found}", search.query)
            }
            _ if state.selection.is_none() && pending > 0 => match pending {
                1 => "1 area to redact when saving".to_owned(),
                n => format!("{n} areas to redact when saving"),
            },
            _ if state.selection.is_none() && pending_highlights > 0 => match pending_highlights {
                1 => "1 highlight to save".to_owned(),
                n => format!("{n} highlights to save"),
            },
            _ if state.selection.is_none() && pending_markups > 0 => match pending_markups {
                1 => "1 mark to save".to_owned(),
                n => format!("{n} marks to save"),
            },
            _ => state.selection.describe(doc.pages.as_slice()),
        };
        self.0.footer.set_status(&status);
    }

    /// Whether `command` can run now: see `enabled`.
    fn can_execute(&self, command: Command, state: &State, scale: f64) -> bool {
        enabled(command, state, &self.situation(scale))
    }

    /// What the widgets say about enabling commands, at zoom `scale`.
    fn situation(&self, scale: f64) -> Situation {
        Situation {
            scale,
            saving: self.0.saving.get(),
            sidebar: self.shows_thumbnails(),
            chosen_pages: self.chosen_pages().len(),
            search_bar: self.0.search_bar.is_search_mode(),
        }
    }
    /// Where and at what scale the current page sits on the canvas, from its
    /// size, the canvas size and the zoom/pan state. `None` with no document.
    fn layout(&self) -> Option<PageLayout> {
        self.layouts().map(|(current, _)| current)
    }

    /// The current page's layout and, in two-page view, the facing page
    /// with its own.
    fn layouts(&self) -> Option<(PageLayout, Option<Facing>)> {
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        let (w, h) = doc.display_size();
        let canvas = (self.0.canvas.width() as f64, self.0.canvas.height() as f64);
        let facing = state.two_pages.then(|| doc.facing()).flatten();
        let Some((page_ref, page, on_left)) = facing else {
            let alone = PageLayout::place(canvas.0, canvas.1, w, h, state.zoom, state.pan);
            return Some((alone, None));
        };
        let other = doc.display_size_of(page_ref, &page);
        let (sizes, current_on_left) = if on_left {
            ((other, (w, h)), false)
        } else {
            (((w, h), other), true)
        };
        let (left, right) =
            layout::place_spread(canvas.0, canvas.1, sizes.0, sizes.1, state.zoom, state.pan);
        let (current, layout) = if current_on_left {
            (left, right)
        } else {
            (right, left)
        };
        Some((
            current,
            Some(Facing {
                page_ref,
                page,
                layout,
            }),
        ))
    }
}

/// A field being edited: its page, its id, and what its editor holds, or
/// what is wrong with it.
type FieldEditing = (
    PageRef,
    i32,
    std::rc::Rc<dyn Fn() -> Result<crate::forms::Value, String>>,
);

/// The first page shown with the page at `position`: itself, or in
/// two-page view the first of its pair.
fn first_shown(position: i32, two_pages: bool) -> i32 {
    if two_pages {
        position - position % 2
    } else {
        position
    }
}

/// The page facing the current one in two-page view.
struct Facing {
    page_ref: PageRef,
    page: poppler::Page,
    layout: PageLayout,
}

/// A button running `command`, with `label` and the command's first
/// shortcut as tooltip.
fn command_button(icon: &str, command: Command, label: &str) -> gtk::Button {
    let info = commands::info(command);
    let tooltip = match info.keys.first() {
        Some(key) => format!("{label} ({})", commands::display_key(key)),
        None => label.to_owned(),
    };
    gtk::Button::builder()
        .icon_name(icon)
        .action_name(format!("win.{}", info.action))
        .tooltip_text(tooltip)
        .build()
}

/// Buttons joined into one group, as in GNOME header bars.
fn linked(buttons: &[gtk::Button]) -> gtk::Box {
    let group = gtk::Box::builder().css_classes(["linked"]).build();
    for button in buttons {
        group.append(button);
    }
    group
}

/// The header bar: thumbnails, open and save on the left; rotation, zoom and
/// page turns on the right.
fn header_bar(title: &adw::WindowTitle) -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(title));

    header.pack_start(&command_button(
        "sidebar-show-symbolic",
        Command::ToggleSidebar,
        "Page Thumbnails",
    ));
    header.pack_start(&command_button(
        "document-open-symbolic",
        Command::Open,
        "Open…",
    ));
    header.pack_start(&command_button(
        "document-save-symbolic",
        Command::Save,
        "Save Changes",
    ));
    // pack_end adds from the right: page turns, zoom, rotation.
    header.pack_end(&linked(&[
        command_button("go-previous-symbolic", Command::PrevPage, "Previous Page"),
        command_button("go-next-symbolic", Command::NextPage, "Next Page"),
    ]));
    header.pack_end(&linked(&[
        command_button("zoom-out-symbolic", Command::ZoomOut, "Zoom Out"),
        command_button("zoom-in-symbolic", Command::ZoomIn, "Zoom In"),
    ]));
    header.pack_end(&linked(&[
        command_button(
            "object-rotate-left-symbolic",
            Command::RotatePageLeft,
            "Rotate Page Left",
        ),
        command_button(
            "object-rotate-right-symbolic",
            Command::RotatePageRight,
            "Rotate Page Right",
        ),
    ]));
    header
}

/// Shown while no document is open.
fn empty_page() -> adw::StatusPage {
    let open_cta = gtk::Button::builder()
        .label("Open Document…")
        .action_name("win.open")
        .halign(gtk::Align::Center)
        .css_classes(["pill", "suggested-action"])
        .build();
    adw::StatusPage::builder()
        .icon_name("x-office-document-symbolic")
        .title("No Document")
        .description("Press <b>o</b> to open a PDF or an image, or drop one here.")
        .child(&open_cta)
        .build()
}

/// The search bar below the header, with its entry and the match count label.
fn search_bar() -> (gtk::SearchBar, gtk::SearchEntry, gtk::Label) {
    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text("Search")
        .hexpand(true)
        .build();
    let search_label = gtk::Label::builder()
        .css_classes(["dim-label", "numeric"])
        .build();
    let search_nav = linked(&[
        command_button("go-up-symbolic", Command::SearchPrev, "Previous Match"),
        command_button("go-down-symbolic", Command::SearchNext, "Next Match"),
    ]);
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
    (search_bar, search_entry, search_label)
}

/// The page's right-click menu.
fn context_menu_model() -> gio::Menu {
    let sections: [&[(&str, Command)]; 5] = [
        &[("Copy", Command::Copy), ("Highlight", Command::Highlight)],
        &[
            ("Select Page", Command::SelectPage),
            ("Select All", Command::SelectDocument),
        ],
        &[
            ("Zoom In", Command::ZoomIn),
            ("Zoom Out", Command::ZoomOut),
            ("Zoom to Fit", Command::ZoomFit),
            ("Zoom to Width", Command::ZoomFitWidth),
            ("Two Pages Side by Side", Command::TwoPages),
            ("Present", Command::Present),
        ],
        &[
            ("Rotate Page Left", Command::RotatePageLeft),
            ("Rotate Page Right", Command::RotatePageRight),
            ("Rotate All Pages Left", Command::RotateAllLeft),
            ("Rotate All Pages Right", Command::RotateAllRight),
            ("Insert Pages From File…", Command::InsertPages),
            ("Redact Areas", Command::Redact),
            ("Mark Areas", Command::Markup),
            ("Sign", Command::Sign),
            ("Sign With a New Signature…", Command::NewSignature),
        ],
        &[
            ("Save Changes", Command::Save),
            ("Save As…", Command::SaveAs),
            ("Print…", Command::Print),
        ],
    ];
    let menu = gio::Menu::new();
    for entries in sections {
        let section = gio::Menu::new();
        for &(label, command) in entries {
            let action = format!("win.{}", commands::info(command).action);
            section.append(Some(label), Some(&action));
        }
        menu.append_section(None, &section);
    }
    menu
}

/// What enabling commands depends on besides `State`: the widgets.
#[derive(Debug, Clone, Copy)]
struct Situation {
    /// The zoom scale.
    scale: f64,
    /// A file is being written (or text recognized).
    saving: bool,
    sidebar: bool,
    /// Pages chosen: selected in the thumbnails, or else the current one.
    chosen_pages: usize,
    search_bar: bool,
}

/// Whether `command` can run in `state` and `situation`: also whether its
/// action, button and footer entry are enabled.
fn enabled(command: Command, state: &State, situation: &Situation) -> bool {
    let Some(doc) = state.doc.as_ref() else {
        return matches!(command, Command::Open | Command::Help | Command::Quit);
    };
    // In two-page view, the first page of the pair shown.
    let index = first_shown(doc.position(), state.two_pages);
    let has_matches = state.search.as_ref().is_some_and(|s| s.total() > 0);
    match command {
        Command::PrevPage | Command::FirstPage => index > 0,
        Command::NextPage | Command::LastPage => {
            index + if state.two_pages { 2 } else { 1 } < doc.n_pages()
        }
        Command::Back => !doc.back.is_empty(),
        Command::Contents => doc.has_outline,
        Command::Present | Command::TwoPages => true,
        // Only for pages selected in the thumbnails, and never all.
        Command::DeletePage => {
            situation.sidebar
                && (situation.chosen_pages as i32) < doc.n_pages()
                && !situation.saving
        }
        Command::Undo => doc.can_undo() && !situation.saving,
        Command::Ocr => !situation.saving,
        Command::ZoomIn => situation.scale < layout::MAX_SCALE,
        Command::ZoomOut => situation.scale > layout::MIN_SCALE,
        Command::ZoomFit => state.zoom != Zoom::Fit,
        Command::Copy | Command::Highlight => !state.selection.is_none(),
        // Esc has something to close or clear.
        Command::ClearSelection => {
            !state.selection.is_none()
                || state.tool.draws()
                || situation.sidebar
                || situation.search_bar
                || state.search.is_some()
        }
        Command::SearchNext | Command::SearchPrev => has_matches,
        // Not while a file is being written: the result replaces the
        // document, and the file must not change underneath.
        Command::Open
        | Command::InsertPages
        | Command::Redact
        | Command::Markup
        | Command::Sign
        | Command::NewSignature
        | Command::Save
        | Command::SaveAs
        | Command::Print
        | Command::RotatePageRight
        | Command::RotatePageLeft
        | Command::RotateAllRight
        | Command::RotateAllLeft => !situation.saving,
        Command::ScrollDown
        | Command::ScrollUp
        | Command::ScrollLeft
        | Command::ScrollRight
        | Command::ToggleSidebar
        | Command::ZoomFitWidth
        | Command::Search
        | Command::SelectPage
        | Command::SelectDocument
        | Command::Help
        | Command::Quit => true,
    }
}

#[cfg(test)]
mod tests {
    use gtk::gio;

    use super::*;
    use crate::search::{Match, Search};
    use crate::selection::Selection;

    const IDLE: Situation = Situation {
        scale: 1.0,
        saving: false,
        sidebar: false,
        chosen_pages: 1,
        search_bar: false,
    };

    /// A document of a page per text, in a file `name` of its own.
    fn opened(name: &str, texts: &[&str]) -> State {
        let path = document::insert_tests::pdf(name, texts);
        let doc = OpenDocument::load(&gio::File::for_path(&path), None)
            .ok()
            .unwrap();
        doc.settle();
        State {
            doc: Some(doc),
            ..State::default()
        }
    }

    /// The commands enabled in `state` and `situation`.
    fn on(state: &State, situation: Situation) -> Vec<Command> {
        COMMANDS
            .iter()
            .map(|info| info.command)
            .filter(|&c| enabled(c, state, &situation))
            .collect()
    }

    #[test]
    fn without_a_document_only_open_help_and_quit() {
        let state = State::default();
        let enabled = on(&state, IDLE);
        assert_eq!(enabled.len(), 3, "{enabled:?}");
        for command in [Command::Open, Command::Help, Command::Quit] {
            assert!(enabled.contains(&command), "{command:?}");
        }
    }

    #[test]
    fn two_pages_turn_by_pairs() {
        assert_eq!(first_shown(0, true), 0);
        assert_eq!(first_shown(1, true), 0);
        assert_eq!(first_shown(4, true), 4);
        assert_eq!(first_shown(5, false), 5);

        let mut state = opened("enabled-two-pages", &["one", "two", "three"]);
        state.two_pages = true;
        // Pages 1–2: on to page 3, alone.
        assert!(enabled(Command::NextPage, &state, &IDLE));
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        // The second page of the pair is no further on.
        state.doc.as_mut().unwrap().show_position(1);
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        assert!(enabled(Command::NextPage, &state, &IDLE));
        // Page 3: the last, alone.
        state.doc.as_mut().unwrap().show_position(2);
        assert!(!enabled(Command::NextPage, &state, &IDLE));
        assert!(enabled(Command::PrevPage, &state, &IDLE));
        assert!(state.doc.as_ref().unwrap().facing().is_none());
        // Page 2 faces page 1, on its left.
        state.doc.as_mut().unwrap().show_position(1);
        let (page, _, on_left) = state.doc.as_ref().unwrap().facing().unwrap();
        assert_eq!(Some(page), state.doc.as_ref().unwrap().pages.get(0));
        assert!(on_left);
    }

    #[test]
    fn nothing_changes_the_document_while_saving() {
        let state = opened("enabled-saving", &["one", "two", "three"]);
        let saving = Situation {
            saving: true,
            sidebar: true,
            ..IDLE
        };
        for command in [
            Command::Open,
            Command::InsertPages,
            Command::Redact,
            Command::Markup,
            Command::Sign,
            Command::NewSignature,
            Command::Save,
            Command::SaveAs,
            Command::Print,
            Command::RotatePageRight,
            Command::RotatePageLeft,
            Command::RotateAllRight,
            Command::RotateAllLeft,
            Command::DeletePage,
            Command::Undo,
            Command::Ocr,
        ] {
            assert!(
                !enabled(command, &state, &saving),
                "{command:?} while saving"
            );
        }
        // Reading goes on.
        for command in [
            Command::NextPage,
            Command::Search,
            Command::ZoomIn,
            Command::Help,
        ] {
            assert!(
                enabled(command, &state, &saving),
                "{command:?} while saving"
            );
        }
        // Idle, editing can start.
        for command in [
            Command::Save,
            Command::Ocr,
            Command::Redact,
            Command::RotateAllLeft,
        ] {
            assert!(enabled(command, &state, &IDLE), "{command:?}");
        }
    }

    #[test]
    fn what_needs_something_to_act_on() {
        let mut state = opened("enabled-rules", &["one", "two", "three"]);
        // A table of contents only where the document has one.
        assert!(!enabled(Command::Contents, &state, &IDLE));
        state.doc.as_mut().unwrap().has_outline = true;
        assert!(enabled(Command::Contents, &state, &IDLE));
        state.doc.as_mut().unwrap().has_outline = false;

        // Back only once a link was followed.
        assert!(!enabled(Command::Back, &state, &IDLE));
        let page = state.doc.as_ref().unwrap().current;
        state.doc.as_mut().unwrap().back.push((page, 0.0));
        assert!(enabled(Command::Back, &state, &IDLE));
        state.doc.as_mut().unwrap().back.clear();

        // Page turns stop at the ends.
        assert!(!enabled(Command::PrevPage, &state, &IDLE));
        assert!(!enabled(Command::FirstPage, &state, &IDLE));
        assert!(enabled(Command::NextPage, &state, &IDLE));
        state.doc.as_mut().unwrap().show_position(2);
        assert!(!enabled(Command::NextPage, &state, &IDLE));
        assert!(!enabled(Command::LastPage, &state, &IDLE));
        assert!(enabled(Command::PrevPage, &state, &IDLE));

        // Deleting: only with the thumbnails open, and never every page.
        assert!(!enabled(Command::DeletePage, &state, &IDLE));
        let sidebar = |chosen_pages| Situation {
            sidebar: true,
            chosen_pages,
            ..IDLE
        };
        assert!(enabled(Command::DeletePage, &state, &sidebar(2)));
        assert!(!enabled(Command::DeletePage, &state, &sidebar(3)));

        // Undo once there is a change.
        assert!(!enabled(Command::Undo, &state, &IDLE));
        assert!(state.doc.as_mut().unwrap().delete(&[0]));
        assert!(enabled(Command::Undo, &state, &IDLE));

        // Zoom stops at its limits; fitting again needs a zoom.
        let at = |scale| Situation { scale, ..IDLE };
        assert!(!enabled(Command::ZoomIn, &state, &at(layout::MAX_SCALE)));
        assert!(!enabled(Command::ZoomOut, &state, &at(layout::MIN_SCALE)));
        assert!(
            enabled(Command::ZoomIn, &state, &IDLE) && enabled(Command::ZoomOut, &state, &IDLE)
        );
        assert!(!enabled(Command::ZoomFit, &state, &IDLE));
        state.zoom = Zoom::Scale(2.0);
        assert!(enabled(Command::ZoomFit, &state, &IDLE));

        // Copying and highlighting need a selection; Esc something to close.
        assert!(!enabled(Command::Copy, &state, &IDLE));
        assert!(!enabled(Command::Highlight, &state, &IDLE));
        assert!(!enabled(Command::ClearSelection, &state, &IDLE));
        state.selection = Selection::Document;
        assert!(
            enabled(Command::Copy, &state, &IDLE) && enabled(Command::Highlight, &state, &IDLE)
        );
        assert!(enabled(Command::ClearSelection, &state, &IDLE));
        state.selection = Selection::None;
        state.tool = tool::Tool::Redact;
        assert!(
            enabled(Command::ClearSelection, &state, &IDLE),
            "Esc disarms a tool"
        );
        state.tool = tool::Tool::Select;
        let bar = Situation {
            search_bar: true,
            ..IDLE
        };
        assert!(
            enabled(Command::ClearSelection, &state, &bar),
            "Esc closes the search"
        );

        // Jumping between matches needs some.
        assert!(!enabled(Command::SearchNext, &state, &IDLE));
        let mut search = Search::new("one", 3, 0);
        search.record(0, Vec::new());
        state.search = Some(search);
        assert!(!enabled(Command::SearchNext, &state, &IDLE), "no matches");
        assert!(
            enabled(Command::ClearSelection, &state, &IDLE),
            "Esc clears the search"
        );
        let mut search = Search::new("one", 3, 0);
        search.record(0, vec![Match { rects: Vec::new() }]);
        state.search = Some(search);
        assert!(
            enabled(Command::SearchNext, &state, &IDLE)
                && enabled(Command::SearchPrev, &state, &IDLE)
        );
    }
}
