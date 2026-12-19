//! Filling in form fields: a click ticks a checkbox or chooses a radio
//! button; text fields and lists open a popover over the field. Values go
//! to the document at once, and into the file when saving.

use std::rc::Rc;

use adw::prelude::*;
use gtk::gdk;

use super::Viewer;
use crate::forms::{Field, Kind, Value};
use crate::page::PageRef;

impl Viewer {
    /// The fields of the current page, read once per page.
    fn page_fields(&self) -> Option<(PageRef, Vec<Field>)> {
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        // Fields of inserted pages are not filled in: only the own file's.
        if doc.current.file != 0 || doc.image.is_some() {
            return None;
        }
        let mut cache = self.0.fields.borrow_mut();
        if cache.as_ref().is_none_or(|(page, _)| *page != doc.current) {
            let fields = doc
                .own_page(doc.current.index)
                .map(|page| crate::forms::fields(&page))
                .unwrap_or_default();
            *cache = Some((doc.current, fields));
        }
        cache.clone()
    }

    /// The field to fill in under the canvas point `(x, y)`, if any.
    pub(super) fn field_under(&self, x: f64, y: f64) -> Option<(PageRef, Field)> {
        let layout = self.layout()?;
        if !layout.contains(x, y) || self.is_presenting() {
            return None;
        }
        let point = self.page_point(layout, x, y)?;
        let (page, fields) = self.page_fields()?;
        let field = fields
            .into_iter()
            .rev()
            .find(|f| f.fillable() && f.contains(point))?;
        Some((page, field))
    }

    /// What hovering over a field shows: its cursor and tooltip.
    pub(super) fn field_hint(field: &Field) -> (&'static str, Option<String>) {
        let cursor = match field.kind {
            Kind::Text { .. } => "text",
            _ => "pointer",
        };
        (cursor, field.label.clone())
    }

    /// Fill in the field under the canvas point `(x, y)`: tick or choose
    /// it, or open its editor. Returns whether there was one.
    pub(super) fn fill_field_at(&self, x: f64, y: f64) -> bool {
        let Some((page, field)) = self.field_under(x, y) else {
            return false;
        };
        match &field.kind {
            // A radio button chosen stays chosen: another one is clicked
            // instead.
            Kind::Check {
                radio: true,
                on: true,
            } => {}
            Kind::Check { on, .. } => self.fill(page, field.id, Value::On(!on)),
            Kind::Text { .. } | Kind::Choice { .. } => self.edit_field(page, &field),
            Kind::Other => return false,
        }
        true
    }

    /// Give field `id` of `page` `value`, and show it.
    fn fill(&self, page: PageRef, id: i32, value: Value) {
        {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            doc.fill_field(page.index, id, value);
        }
        self.field_changed(page);
    }

    /// Show `page` as its fields are now.
    pub(super) fn field_changed(&self, page: PageRef) {
        // A rendering on its way would show the field as it was.
        self.0.render_jobs.borrow_mut().reset();
        self.0.fields.replace(None);
        self.0.rendered.borrow_mut().retain(|r| r.index != page);
        self.0.sidebar.redraw(page);
        self.update_view();
    }

    /// The area of `field` on the canvas.
    fn field_rect(&self, field: &Field) -> Option<gdk::Rectangle> {
        let layout = self.layout()?;
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        let (w, h) = doc.page.size();
        let [x1, y1, x2, y2] = field.area;
        let (ax, ay) = doc.rotation().apply(x1, y1, w, h);
        let (bx, by) = doc.rotation().apply(x2, y2, w, h);
        let (left, top) = (ax.min(bx), ay.min(by));
        let (width, height) = ((ax - bx).abs(), (ay - by).abs());
        Some(gdk::Rectangle::new(
            (layout.x + left * layout.scale) as i32,
            (layout.y + top * layout.scale) as i32,
            ((width * layout.scale) as i32).max(1),
            ((height * layout.scale) as i32).max(1),
        ))
    }

    /// Set up the field editor's popover, once: Esc discards what was
    /// entered; any other way of closing it keeps it.
    pub(super) fn setup_field_editor(&self) {
        let popover = &self.0.field_popover;
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = self.weak();
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return gtk::glib::Propagation::Proceed;
            };
            if key == gdk::Key::Escape {
                viewer.0.field_editing.replace(None);
                viewer.0.field_popover.popdown();
                return gtk::glib::Propagation::Stop;
            }
            gtk::glib::Propagation::Proceed
        });
        popover.add_controller(keys);

        let weak = self.weak();
        popover.connect_closed(move |_| {
            let Some(viewer) = Self::upgrade(&weak) else {
                return;
            };
            viewer.0.canvas.grab_focus();
            let Some((page, id, value)) = viewer.0.field_editing.take() else {
                return;
            };
            let value = match value() {
                Ok(value) => value,
                Err(problem) => {
                    viewer.toast(&format!("Not kept: {problem}"));
                    return;
                }
            };
            let unchanged = {
                let state = viewer.0.state.borrow();
                state
                    .doc
                    .as_ref()
                    .and_then(|doc| doc.own_page(page.index))
                    .and_then(|p| crate::forms::value(&p, id))
                    == Some(value.clone())
            };
            if !unchanged {
                viewer.fill(page, id, value);
            }
        });
    }

    /// Open the editor of a text or choice field over it.
    fn edit_field(&self, page: PageRef, field: &Field) {
        let popover = &self.0.field_popover;
        if let Some(rect) = self.field_rect(field) {
            popover.set_pointing_to(Some(&rect));
        }
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        if let Some(label) = &field.label {
            content.append(
                &gtk::Label::builder()
                    .label(label)
                    .xalign(0.0)
                    .wrap(true)
                    .max_width_chars(40)
                    .css_classes(["heading"])
                    .build(),
            );
        }
        // What gets the keys first, and what the editor holds when closed.
        let (focus, value): (gtk::Widget, Rc<dyn Fn() -> Result<Value, String>>) = match &field.kind
        {
            Kind::Text {
                multiline: true,
                text,
                rule,
                ..
            } => {
                let view = gtk::TextView::builder()
                    .wrap_mode(gtk::WrapMode::WordChar)
                    .accepts_tab(false)
                    .build();
                view.buffer().set_text(text);
                let scrolled = gtk::ScrolledWindow::builder()
                    .child(&view)
                    .min_content_width(320)
                    .min_content_height(120)
                    .build();
                content.append(&scrolled);
                let note = problem_note(&content);
                content.append(
                    &gtk::Label::builder()
                        .label("Ctrl+Enter or a click elsewhere keeps it, Esc does not")
                        .css_classes(["dim-label", "caption"])
                        .build(),
                );
                let text_of = |buffer: &gtk::TextBuffer| {
                    let (start, end) = buffer.bounds();
                    buffer.text(&start, &end, false).to_string()
                };
                let check = {
                    let (rule, note) = (rule.clone(), note.clone());
                    move |text: &str| show_problem(&note, &scrolled, rule.problem(text))
                };
                check(text);
                let checked = check.clone();
                view.buffer().connect_changed(move |buffer| {
                    checked(&text_of(buffer));
                });
                let keys = gtk::EventControllerKey::new();
                let close = popover.downgrade();
                let buffer = view.buffer();
                keys.connect_key_pressed(move |_, key, _, state| {
                    let enter = matches!(key, gdk::Key::Return | gdk::Key::KP_Enter);
                    if enter && state.contains(gdk::ModifierType::CONTROL_MASK) {
                        if !check(&text_of(&buffer))
                            && let Some(p) = close.upgrade()
                        {
                            p.popdown();
                        }
                        return gtk::glib::Propagation::Stop;
                    }
                    gtk::glib::Propagation::Proceed
                });
                view.add_controller(keys);
                let focus = view.clone().upcast();
                let rule = rule.clone();
                (
                    focus,
                    Rc::new(move || {
                        let text = text_of(&view.buffer());
                        match rule.problem(&text) {
                            Some(problem) => Err(problem),
                            None => Ok(Value::Text(text)),
                        }
                    }),
                )
            }
            Kind::Text {
                text,
                password,
                max_len,
                rule,
                ..
            } => {
                let entry = gtk::Entry::builder()
                    .text(text)
                    .visibility(!password)
                    .width_chars(30)
                    .build();
                if let Some(max) = max_len {
                    entry.set_max_length(*max);
                }
                content.append(&entry);
                let note = problem_note(&content);
                let check = {
                    let (rule, note) = (rule.clone(), note.clone());
                    move |entry: &gtk::Entry| {
                        show_problem(&note, entry, rule.problem(&entry.text()))
                    }
                };
                check(&entry);
                let checked = check.clone();
                entry.connect_changed(move |entry| {
                    checked(entry);
                });
                // Enter keeps only what the form takes.
                let close = popover.downgrade();
                entry.connect_activate(move |entry| {
                    if check(entry) {
                        entry.error_bell();
                    } else if let Some(p) = close.upgrade() {
                        p.popdown();
                    }
                });
                let focus = entry.clone().upcast();
                let rule = rule.clone();
                (
                    focus,
                    Rc::new(move || {
                        let text = entry.text().to_string();
                        match rule.problem(&text) {
                            Some(problem) => Err(problem),
                            None => Ok(Value::Text(text)),
                        }
                    }),
                )
            }
            Kind::Choice {
                items,
                chosen,
                editable,
                multiple,
                text,
                ..
            } => self.choice_editor(popover, &content, items, chosen, *editable, *multiple, text),
            _ => return,
        };
        popover.set_child(Some(&content));
        self.0.field_editing.replace(Some((page, field.id, value)));
        popover.popup();
        focus.grab_focus();
    }

    /// The editor of a choice field: a list to choose from (several, with
    /// checkboxes, if it allows), and an entry if text may be typed in.
    #[allow(clippy::too_many_arguments)]
    fn choice_editor(
        &self,
        popover: &gtk::Popover,
        content: &gtk::Box,
        items: &[String],
        chosen: &[i32],
        editable: bool,
        multiple: bool,
        text: &str,
    ) -> (gtk::Widget, Rc<dyn Fn() -> Result<Value, String>>) {
        let entry = editable.then(|| {
            let entry = gtk::Entry::builder()
                .text(if chosen.is_empty() { text } else { "" })
                .placeholder_text("Type, or choose below")
                .build();
            let close = popover.downgrade();
            entry.connect_activate(move |_| {
                if let Some(p) = close.upgrade() {
                    p.popdown();
                }
            });
            content.append(&entry);
            entry
        });
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let checks: Vec<gtk::CheckButton> = items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let check = gtk::CheckButton::builder()
                    .label(item)
                    .active(chosen.contains(&(i as i32)))
                    .build();
                list.append(&check);
                check
            })
            .collect();
        if !multiple {
            // One at a time, like radio buttons; choosing closes the list.
            for check in &checks[1.min(checks.len())..] {
                check.set_group(checks.first());
            }
            for check in &checks {
                let (close, entry) = (popover.downgrade(), entry.clone());
                check.connect_toggled(move |check| {
                    if check.is_active() {
                        if let Some(entry) = &entry {
                            entry.set_text("");
                        }
                        if let Some(p) = close.upgrade() {
                            p.popdown();
                        }
                    }
                });
            }
        }
        let scrolled = gtk::ScrolledWindow::builder()
            .child(&list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .min_content_width(240)
            .build();
        content.append(&scrolled);
        let focus = match (&entry, checks.first()) {
            (Some(entry), _) => entry.clone().upcast(),
            (None, Some(check)) => check.clone().upcast(),
            (None, None) => list.clone().upcast(),
        };
        let value = Rc::new(move || {
            if let Some(typed) = entry.as_ref().map(|e| e.text().to_string())
                && !typed.is_empty()
            {
                return Ok(Value::ChoiceText(typed));
            }
            let chosen: Vec<i32> = checks
                .iter()
                .enumerate()
                .filter(|(_, c)| c.is_active())
                .map(|(i, _)| i as i32)
                .collect();
            Ok(Value::Chosen(chosen))
        });
        (focus, value)
    }

    /// Whether a field's editor is open: it gets the keys.
    pub(super) fn field_editor_open(&self) -> bool {
        self.0.field_popover.is_visible()
    }
}

/// A label under an editor for what is wrong with its text; hidden while
/// nothing is.
fn problem_note(content: &gtk::Box) -> gtk::Label {
    let note = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(40)
        .visible(false)
        .css_classes(["error", "caption"])
        .build();
    content.append(&note);
    note
}

/// Show `problem` in `note`, and mark `editor` as wrong while there is
/// one. Returns whether there is.
fn show_problem(
    note: &gtk::Label,
    editor: &impl IsA<gtk::Widget>,
    problem: Option<String>,
) -> bool {
    let wrong = problem.is_some();
    note.set_label(problem.as_deref().unwrap_or(""));
    note.set_visible(wrong);
    if wrong {
        editor.add_css_class("error");
    } else {
        editor.remove_css_class("error");
    }
    wrong
}
