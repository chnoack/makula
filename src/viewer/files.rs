//! Opening, password prompts, saving, Save As and the unsaved-changes prompt.
//!
//! This is where `Viewer::open` lives — `main.rs` calls it from the
//! application's `open` and `activate` signals, and the "Open" action calls
//! it too via `choose_file`. It builds the `OpenDocument` (see
//! `document.rs`) and hands it to the rest of the viewer with
//! `set_document`. Saving runs the actual write (`crate::save`) on a worker
//! thread so a large PDF never freezes the window, then reloads the file so
//! the window reflects exactly what is on disk.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use super::Viewer;
use super::document::{
    LoadError, OpenDocument, display_name, is_image_file, load_pdf_bytes, read_pdf,
};
use crate::export::{self, Format};
use crate::layout::Zoom;
use crate::page::PageRef;
use crate::positions;
use crate::save::{self, SaveError, Signatures};
use crate::selection::Selection;

/// What Save As can write, in the order offered: the PDF, or its pages as
/// images.
const FORMATS: [(&str, Option<Format>); 3] = [
    ("PDF", None),
    ("PNG image", Some(Format::Png)),
    ("JPEG XL image", Some(Format::JpegXl)),
];
/// Resolutions offered for images, in dots per inch; the second is the
/// default.
const RESOLUTIONS: [u32; 4] = [72, 150, 300, 600];

/// `name` with the extension of what it is saved as (`None`: PDF), in
/// place of any it has of those.
fn with_extension(name: &str, format: Option<Format>) -> String {
    let lower = name.to_lowercase();
    let stem = [".pdf", ".png", ".jxl"]
        .iter()
        .find_map(|ext| {
            lower
                .ends_with(ext)
                .then(|| &name[..name.len() - ext.len()])
        })
        .unwrap_or(name);
    format!("{stem}.{}", format.map_or("pdf", Format::extension))
}

/// How long writing may take before a "Saving…" toast appears.
const BUSY_TOAST_DELAY: Duration = Duration::from_millis(500);

/// The name of `file`, for messages.
fn file_label(file: Option<&PathBuf>) -> String {
    file.and_then(|f| f.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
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

impl Viewer {
    /// Open `file`, replacing the document currently shown. The entry point
    /// `main.rs` calls for the application's `open`/`activate` signals and
    /// for the "Open" action.
    pub fn open(&self, file: &gio::File) {
        if self.0.saving.get() {
            // The finished save would replace the new document again.
            self.toast("Please wait until saving is done");
            return;
        }
        if is_image_file(file) {
            match OpenDocument::load_image(file) {
                Ok(doc) => self.show_opened(doc),
                Err(message) => self.toast(&message),
            }
            return;
        }
        self.open_with_password(file, None);
    }

    /// Try to open `file` with `password`. On success, show it. If it is
    /// encrypted, ask for a password (again, if one was already wrong) and
    /// recurse with it; any other failure is reported with a toast.
    fn open_with_password(&self, file: &gio::File, password: Option<&str>) {
        match OpenDocument::load(file, password) {
            Ok(doc) => self.show_opened(doc),
            Err(LoadError::Encrypted { name }) => {
                let file = file.clone();
                self.ask_password(&name, password.is_some(), move |viewer, password| {
                    viewer.open_with_password(&file, Some(password));
                });
            }
            Err(LoadError::Failed(message)) => self.toast(&message),
        }
    }

    /// Show `doc`, just opened: where it was left last time, or else its
    /// first page fitted to the window.
    fn show_opened(&self, doc: OpenDocument) {
        // The file shown so far is left here.
        self.remember_position();
        let left = doc.file.path().and_then(|path| positions::recall(&path));
        {
            let mut state = self.0.state.borrow_mut();
            state.zoom = left.map_or(Zoom::Fit, |l| l.zoom);
            state.pan = (0.0, 0.0);
            state.restore = None;
        }
        let position = left.and_then(|l| doc.pages.position_of(PageRef::own(l.page)));
        self.set_document(doc);
        if let (Some(left), Some(position)) = (left, position) {
            self.go_to(|_, _| position, 0.0);
            self.0.state.borrow_mut().restore = Some((position, left.pan));
            self.update_view();
        }
        self.0.stack.set_visible_child_name("document");
        self.0.canvas.grab_focus();
        self.mention_attachments();
    }

    /// Where the document's file is shown now, to open it there again.
    /// None for pages of other files, which are not saved into it yet.
    fn position_left(&self) -> Option<(std::path::PathBuf, positions::Position)> {
        let layout = self.layout();
        let state = self.0.state.borrow();
        let doc = state.doc.as_ref()?;
        if doc.current.file != 0 {
            return None;
        }
        let pan = match (layout, state.restore) {
            // Not scrolled there yet: as it was.
            (_, Some((_, pan))) => pan,
            (Some(l), None) if l.scale > 0.0 => (l.pan_x / l.scale, l.pan_y / l.scale),
            _ => (0.0, 0.0),
        };
        // Presenting, the view to remember is the one before.
        let presented = self.0.presenting.borrow().as_ref().map(|b| b.zoom);
        let position = positions::Position {
            page: doc.current.index,
            zoom: presented.unwrap_or(state.zoom),
            pan: if presented.is_some() { (0.0, 0.0) } else { pan },
        };
        Some((doc.file.path()?, position))
    }

    /// Remember where the document's file is shown now.
    pub(super) fn remember_position(&self) {
        if let Some((path, position)) = self.position_left() {
            positions::store(&path, position);
        }
    }

    /// Scroll to where the file was left, once the canvas has its size.
    pub(super) fn restore_pan(&self) {
        if self.0.canvas.width() <= 0 {
            return;
        }
        let Some((position, (x, y))) = self.0.state.borrow_mut().restore.take() else {
            return;
        };
        if self.current_page() != Some(position) {
            return;
        }
        if let Some(layout) = self.layout() {
            self.0.state.borrow_mut().pan = (x * layout.scale, y * layout.scale);
            self.0.canvas.queue_draw();
        }
    }

    /// Say that the document just opened has attachments, if it has.
    fn mention_attachments(&self) {
        let count = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            if doc.image.is_some() || !doc.document.has_attachments() {
                return;
            }
            doc.document.n_attachments()
        };
        let title = match count {
            1 => "The document has an attached file".to_owned(),
            n => format!("The document has {n} attached files"),
        };
        let toast = adw::Toast::builder()
            .title(title)
            .button_label("Show")
            .timeout(6)
            .build();
        let weak = self.weak();
        toast.connect_button_clicked(move |_| {
            if let Some(viewer) = Self::upgrade(&weak)
                && !viewer.shows_side("attachments")
            {
                viewer.show_side("attachments");
            }
        });
        self.0.toasts.add_toast(toast);
    }

    /// Whether the sidebar shows `view`.
    pub(super) fn shows_side(&self, view: &str) -> bool {
        self.0.split.shows_sidebar()
            && self.0.side_stack.visible_child_name().as_deref() == Some(view)
    }

    /// Ask where to save attachment `index`, called `name`, and save it
    /// there. It is never opened.
    pub(super) fn save_attachment(&self, index: usize, name: &str) {
        let (document, folder) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (doc.document.clone(), doc.file.parent())
        };
        let mut dialog = gtk::FileDialog::builder()
            .title("Save Attachment")
            .modal(true)
            .initial_name(name);
        if let Some(folder) = &folder {
            dialog = dialog.initial_folder(folder);
        }
        let weak = self.weak();
        dialog.build().save(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |result| {
                let (Some(viewer), Some(path)) =
                    (Self::upgrade(&weak), result.ok().and_then(|f| f.path()))
                else {
                    return;
                };
                let label = file_label(Some(&path));
                match crate::attachments::save(&document, index, &path) {
                    Ok(()) => viewer.toast(&format!("Saved “{label}”")),
                    Err(message) => viewer.toast(&format!("Could not save “{label}”: {message}")),
                }
            },
        );
    }

    /// Ask for the password of the encrypted PDF `name`, then call `then`
    /// with it (not if the dialog is cancelled). `retry`: the last one was
    /// wrong.
    fn ask_password(&self, name: &str, retry: bool, then: impl FnOnce(&Self, &str) + 'static) {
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
        let password = entry.clone();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if response == "open"
                    && let Some(viewer) = Self::upgrade(&weak)
                {
                    then(&viewer, &password.text());
                }
            },
        );
        entry.grab_focus();
    }

    /// Write unsaved changes into the PDF (nothing if there are none), then
    /// call `then` with whether there are no unsaved changes left.
    pub(super) fn save(&self, then: impl FnOnce(&Self, bool) + 'static) {
        self.save_with(Signatures::Keep, then);
    }

    /// `save`, doing `signatures` if saving would invalidate them. If the
    /// write is refused because it would invalidate a signature, asks for
    /// confirmation and retries with `Signatures::Invalidate`.
    fn save_with(&self, signatures: Signatures, then: impl FnOnce(&Self, bool) + 'static) {
        // An image is never written over: it is saved as a PDF beside it.
        if self.is_image() {
            self.save_as();
            return then(self, false);
        }
        let (file, name, edits, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return then(self, true);
            };
            (
                doc.file.clone(),
                doc.name.clone(),
                doc.edits(),
                doc.password.clone(),
            )
        };
        if edits.is_empty() {
            self.toast("No changes to save");
            return then(self, true);
        }
        let Some(path) = file.path() else {
            self.toast("Only local files can be saved");
            return then(self, false);
        };

        let job_password = password.clone();
        let job = move || save::save(&path, &edits, job_password.as_deref(), signatures);
        let busy = format!("Saving “{name}”…");
        self.write_in_background(busy, job, move |viewer, result| {
            let saved = match result {
                Ok(saved) => saved,
                Err(SaveError::Signed) => {
                    return viewer.confirm_invalidating(&name, false, move |viewer, confirmed| {
                        if confirmed {
                            viewer.save_with(Signatures::Invalidate, then);
                        } else {
                            then(viewer, false);
                        }
                    });
                }
                Err(SaveError::Failed(message)) => {
                    viewer.toast(&format!("Could not save “{name}”: {message}"));
                    return then(viewer, false);
                }
            };
            // Reload: the edits now live in the file itself.
            let index = viewer.current_page().unwrap_or(0);
            match viewer.reload(&file, password.as_deref(), index) {
                Ok(()) => viewer.toast(&saved_message(&name, "", &saved)),
                // The changes are on disk; the window is just out of date.
                Err(message) => viewer.toast(&format!("Saved, but reloading failed: {message}")),
            }
            then(viewer, true);
        });
    }

    /// Ask whether to save `name` although that invalidates its digital
    /// signatures (in a `copy`, made with Save As), then call `then` with
    /// the answer. A pending close waits for it.
    fn confirm_invalidating(
        &self,
        name: &str,
        copy: bool,
        then: impl FnOnce(&Self, bool) + 'static,
    ) {
        self.0.close_after_save.set(false);
        let body = if copy {
            "Saving these changes rewrites the whole file, so the signatures in the copy \
             will show as invalid. The original keeps its valid signatures."
        } else {
            "Saving these changes rewrites the whole file, so its signatures will show as \
             invalid. To keep the signed original, use Save As instead."
        };
        let dialog = adw::AlertDialog::builder()
            .heading(format!("“{name}” is digitally signed"))
            .body(body)
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "_Cancel"), ("save", "_Save Anyway")]);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Destructive);
        let weak = self.weak();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if let Some(viewer) = Self::upgrade(&weak) {
                    then(&viewer, response == "save");
                }
            },
        );
    }

    /// Run `job`, which writes a file or works through pages, on a worker
    /// thread so a large PDF never freezes the window; then `done` gets its
    /// result on the main thread. `busy` is shown if it takes a while.
    /// Meanwhile the document can still be read, but not changed or replaced.
    pub(super) fn write_in_background<T: Send + 'static, E: From<String> + Send + 'static>(
        &self,
        busy: String,
        job: impl FnOnce() -> Result<T, E> + Send + 'static,
        done: impl FnOnce(&Self, Result<T, E>) + 'static,
    ) {
        self.0.saving.set(true);
        self.refresh();

        let weak = self.weak();
        glib::timeout_add_local_once(BUSY_TOAST_DELAY, move || {
            if let Some(viewer) = Self::upgrade(&weak)
                && viewer.0.saving.get()
            {
                let toast = adw::Toast::builder().title(busy).timeout(0).build();
                viewer.0.toasts.add_toast(toast.clone());
                viewer.0.busy_toast.replace(Some(toast));
            }
        });

        let weak = self.weak();
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(job)
                .await
                .unwrap_or_else(|_| Err(E::from("the writer crashed".to_owned())));
            // The window cannot close while saving, so the viewer is alive.
            let Some(viewer) = Self::upgrade(&weak) else {
                return;
            };
            viewer.0.saving.set(false);
            if let Some(toast) = viewer.0.busy_toast.take() {
                toast.dismiss();
            }
            done(&viewer, result);
            viewer.refresh();
            if viewer.0.close_after_save.take() {
                viewer.0.window.close();
            }
        });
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
        // Saved, the pages shown are the file's pages in order.
        doc.show(PageRef::own(index));
        self.set_document(doc);
        Ok(())
    }

    /// Show `doc`. Selection and search matches are dropped: they belong to
    /// the previous document, or its old page orientation.
    fn set_document(&self, doc: OpenDocument) {
        self.0.sidebar.set_document(
            doc.document.clone(),
            doc.pages.as_slice(),
            doc.background.clone(),
        );
        self.0
            .contents
            .set_entries(crate::outline::outline(&doc.document));
        let attachments = crate::attachments::list(&doc.document);
        self.0.attachments.set_items(&attachments);
        // Only the views the document has content for.
        let stack = &self.0.side_stack;
        for (name, shown) in [
            ("contents", doc.has_outline),
            ("attachments", !attachments.is_empty()),
        ] {
            if let Some(child) = stack.child_by_name(name) {
                stack.page(&child).set_visible(shown);
                if !shown && stack.visible_child_name().as_deref() == Some(name) {
                    stack.set_visible_child_name("pages");
                }
            }
        }
        self.0
            .side_switcher
            .set_visible(doc.has_outline || !attachments.is_empty());
        {
            let mut state = self.0.state.borrow_mut();
            state.doc = Some(doc);
            state.selection = Selection::None;
            state.drag = None;
            state.search = None;
            state.search_generation += 1;
            state.tool = Default::default();
            state.tool_drag = None;
            state.pending_markup = None;
        }
        self.0.sidebar.set_redactions(&[]);
        self.0.sidebar.set_highlights(&[]);
        self.0.sidebar.set_markups(&[]);
        self.0.markup_popover.popdown();
        self.0.rendered.borrow_mut().clear();
        self.0.render_jobs.borrow_mut().reset();
        self.update_view();
    }

    /// Ask for a name, folder and optional password, then save there.
    pub(super) fn save_as(&self) {
        let (file, name, password, position, n_pages, image) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            let (position, n_pages) = (doc.position(), doc.n_pages());
            (
                doc.file.clone(),
                doc.name.clone(),
                doc.password.clone(),
                position,
                n_pages,
                doc.image.as_ref().and_then(|c| c.image.path()),
            )
        };
        let Some(source) = file.path() else {
            self.toast("Only local files can be saved");
            return;
        };
        // An image: as a PDF of the same name, beside it.
        let (source, name) = match image {
            Some(path) => {
                let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
                (path, format!("{}.pdf", stem.unwrap_or(name)))
            }
            None => (source, name),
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
        let format_row = adw::ComboRow::builder()
            .title("Format")
            .model(&gtk::StringList::new(&FORMATS.map(|(label, _)| label)))
            .build();
        let file_group = adw::PreferencesGroup::new();
        file_group.add(&name_row);
        file_group.add(&folder_row);
        file_group.add(&format_row);

        // For images: which pages, how fine.
        let pages_row = adw::ComboRow::builder()
            .title("Pages")
            .model(&gtk::StringList::new(&[
                format!("Current page ({})", position + 1).as_str(),
                format!("All {n_pages} pages").as_str(),
            ]))
            .build();
        let resolutions = RESOLUTIONS.map(|dpi| format!("{dpi} dpi"));
        let resolution_row = adw::ComboRow::builder()
            .title("Resolution")
            .model(&gtk::StringList::new(
                &resolutions.each_ref().map(String::as_str),
            ))
            .selected(1)
            .build();
        let image_group = adw::PreferencesGroup::builder()
            .description("Pages are saved as they are shown, with the changes not yet saved")
            .visible(false)
            .build();
        image_group.add(&pages_row);
        image_group.add(&resolution_row);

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
        page.add(&image_group);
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
            let format_row = format_row.clone();
            let save = save.clone();
            Rc::new(move || {
                let name = name_row.text();
                let name = name.trim();
                let name_ok =
                    !name.is_empty() && !name.contains('/') && name != "." && name != "..";
                let pdf = FORMATS[format_row.selected() as usize].1.is_none();
                let encrypt = pdf && encrypt_row.is_active();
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
            // Images have no password, but pages and a resolution; the
            // name follows the format.
            let validate = validate.clone();
            let (security_group, image_group) = (security_group.clone(), image_group.clone());
            let name_row = name_row.clone();
            format_row.connect_selected_notify(move |row| {
                let format = FORMATS[row.selected() as usize].1;
                security_group.set_visible(format.is_none());
                image_group.set_visible(format.is_some());
                name_row.set_text(&with_extension(name_row.text().trim(), format));
                validate();
            });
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
                let format = FORMATS[format_row.selected() as usize].1;
                let file_name = with_extension(name_row.text().trim(), format);
                let target = folder.borrow().join(file_name);
                if let Some(format) = format {
                    let pages = match pages_row.selected() {
                        0 => vec![position],
                        _ => (0..n_pages).collect(),
                    };
                    let dpi = RESOLUTIONS[resolution_row.selected() as usize];
                    dialog.close();
                    if let Some(viewer) = Self::upgrade(&weak) {
                        viewer.export_to(target, pages, dpi, format, false);
                    }
                    return;
                }
                let encrypt = encrypt_row
                    .is_active()
                    .then(|| password_row.text().to_string());
                dialog.close();
                if let Some(viewer) = Self::upgrade(&weak) {
                    viewer.save_as_to(target, encrypt, false, Signatures::Keep);
                }
            });
        }
        dialog.present(Some(&self.0.window));
    }

    /// Save `pages` (positions) as images in `format`, `dpi` pixels per
    /// inch, named after `target`; asks first before replacing existing
    /// files unless `confirmed`. The document stays as it is, its changes
    /// still unsaved.
    fn export_to(
        &self,
        target: PathBuf,
        pages: Vec<i32>,
        dpi: u32,
        format: Format,
        confirmed: bool,
    ) {
        let (file, edits, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (doc.file.clone(), doc.edits(), doc.password.clone())
        };
        let Some(source) = file.path() else {
            return;
        };
        let files = export::file_names(&target, pages.len());
        let existing = files.iter().filter(|f| f.exists()).count();
        if !confirmed && existing > 0 {
            let folder = target.parent().map(display_folder).unwrap_or_default();
            let (heading, body) = match existing {
                1 => (
                    format!(
                        "Replace “{}”?",
                        file_label(files.iter().find(|f| f.exists()))
                    ),
                    format!(
                        "A file with this name already exists in “{folder}”. Replacing it overwrites its contents."
                    ),
                ),
                n => (
                    format!("Replace {n} files?"),
                    format!(
                        "Files with these names already exist in “{folder}”. Replacing them overwrites their contents."
                    ),
                ),
            };
            let dialog = adw::AlertDialog::builder()
                .heading(heading)
                .body(body)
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
                        viewer.export_to(target, pages, dpi, format, true);
                    }
                },
            );
            return;
        }

        let name = file_label(files.first());
        let count = pages.len();
        let job = move || {
            export::export(
                &source,
                password.as_deref(),
                &edits,
                &pages,
                f64::from(dpi),
                format,
                &target,
            )
        };
        let busy = format!("Saving “{name}”…");
        self.write_in_background(busy, job, move |viewer, result| match result {
            Ok(_) if count == 1 => viewer.toast(&format!("Saved the page as “{name}”")),
            Ok(files) => viewer.toast(&format!(
                "Saved {count} pages as “{name}” to “{}”",
                file_label(files.last())
            )),
            Err(message) => viewer.toast(&format!("Could not save “{name}”: {message}")),
        });
    }

    /// Save the document as `target`; asks first before replacing another
    /// existing file unless `confirmed`, and before invalidating signatures
    /// unless `signatures` says so.
    fn save_as_to(
        &self,
        target: PathBuf,
        encrypt: Option<String>,
        confirmed: bool,
        signatures: Signatures,
    ) {
        let (file, edits, password) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (doc.file.clone(), doc.edits(), doc.password.clone())
        };
        let redacted = !edits.redactions.is_empty();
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
                        viewer.save_as_to(target, encrypt, true, signatures);
                    }
                },
            );
            return;
        }

        let new_file = gio::File::for_path(&target);
        let job_encrypt = encrypt.clone();
        let job_target = target.clone();
        let job = move || {
            save::save_as(
                &source,
                password.as_deref(),
                &edits,
                &job_target,
                job_encrypt.as_deref(),
                signatures,
            )
        };
        let busy = format!("Saving “{name}”…");
        self.write_in_background(busy, job, move |viewer, result| {
            let saved = match result {
                Ok(saved) => saved,
                Err(SaveError::Signed) => {
                    let copy = !same_file;
                    return viewer.confirm_invalidating(&name, copy, move |viewer, confirmed| {
                        if confirmed {
                            viewer.save_as_to(target, encrypt, true, Signatures::Invalidate);
                        }
                    });
                }
                Err(SaveError::Failed(message)) => {
                    viewer.toast(&format!("Could not save “{name}”: {message}"));
                    return;
                }
            };
            // From now on this window shows the new file.
            let index = viewer.current_page().unwrap_or(0);
            let how = match (encrypt.is_some(), redacted && !same_file) {
                (true, true) => ", encrypted (the original is not redacted)",
                (true, false) => ", encrypted",
                (false, true) => " (the original is not redacted)",
                (false, false) => "",
            };
            match viewer.reload(&new_file, encrypt.as_deref(), index) {
                Ok(()) => viewer.toast(&saved_message(&name, how, &saved)),
                Err(message) => viewer.toast(&format!("Saved, but opening failed: {message}")),
            }
        });
    }

    pub(super) fn is_edited(&self) -> bool {
        self.0
            .state
            .borrow()
            .doc
            .as_ref()
            .is_some_and(OpenDocument::is_edited)
    }

    /// Close-request handler: ask before discarding unsaved changes. Defers
    /// the close while a save is running (so a file is never half-written),
    /// proceeds at once if there is nothing to lose or the close was already
    /// confirmed, and otherwise shows the prompt — unless one is already on
    /// screen, in which case this is a repeat close request to ignore.
    pub(super) fn confirm_close(&self) -> glib::Propagation {
        if self.0.saving.get() {
            // Never leave a file half-written: close once saving is done.
            self.0.close_after_save.set(true);
            return glib::Propagation::Stop;
        }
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
            .body("Your changes to its pages will be lost if you don’t save them.")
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
                let close = |viewer: &Self| {
                    viewer.0.force_close.set(true);
                    viewer.0.window.close();
                };
                match response.as_str() {
                    "save" => viewer.save(move |viewer, saved| {
                        if saved {
                            close(viewer);
                        }
                    }),
                    "discard" => close(&viewer),
                    _ => {}
                }
            },
        );
        glib::Propagation::Stop
    }

    pub(super) fn choose_file(&self) {
        self.choose_pdf("Open", |viewer, file| viewer.open(&file));
    }

    /// Whether the document shown was made of an image.
    fn is_image(&self) -> bool {
        let state = self.0.state.borrow();
        state.doc.as_ref().is_some_and(|doc| doc.image.is_some())
    }

    /// Ask for a PDF whose pages to insert after the chosen pages.
    pub(super) fn choose_pages_to_insert(&self) {
        self.choose_pdf("Insert Pages From", |viewer, file| {
            viewer.insert_file(&file)
        });
    }

    /// Insert the pages of `file` after the chosen pages, asking for its
    /// password if it needs one. The file is read once: saving copies the
    /// pages as they were shown, whatever happens to the file meanwhile.
    fn insert_file(&self, file: &gio::File) {
        let name = display_name(file);
        let read = read_pdf(file).and_then(|bytes| {
            if !is_image_file(file) {
                return Ok(bytes);
            }
            // An image: a page of its own.
            crate::image::to_pdf(&name, &bytes)
                .map(Arc::from)
                .map_err(|e| format!("“{name}”: {e}"))
        });
        match read {
            Ok(bytes) => self.insert_bytes(name, bytes, None),
            Err(message) => self.toast(&message),
        }
    }

    /// Insert the pages of the PDF `bytes`, read from the file `name`. Like
    /// `open_with_password`, asks for a password and retries if needed.
    fn insert_bytes(&self, name: String, bytes: Arc<[u8]>, password: Option<&str>) {
        match load_pdf_bytes(&name, &bytes, password) {
            Ok(document) => {
                let source = save::Import {
                    name,
                    bytes,
                    password: password.map(str::to_owned),
                };
                self.insert_pages(source, document);
            }
            Err(LoadError::Encrypted { .. }) => {
                let heading = name.clone();
                self.ask_password(&heading, password.is_some(), move |viewer, password| {
                    viewer.insert_bytes(name, bytes, Some(password));
                });
            }
            Err(LoadError::Failed(message)) => self.toast(&message),
        }
    }

    /// Ask for a PDF file or an image, then call `then` with it.
    fn choose_pdf(&self, title: &str, then: impl FnOnce(&Self, gio::File) + 'static) {
        let mimes: Vec<&str> = std::iter::once("application/pdf")
            .chain(crate::image::MIME_TYPES.iter().copied())
            .collect();
        let suffixes = [
            "pdf", "png", "jpg", "jpeg", "jxl", "tif", "tiff", "heic", "heif",
        ];
        self.ask_for_file(title, "PDF Documents and Images", &mimes, &suffixes, then);
    }

    /// Ask for a file of the types `mimes` or `suffixes` (`kind` names
    /// them), then call `then` with it.
    pub(super) fn ask_for_file(
        &self,
        title: &str,
        kind: &str,
        mimes: &[&str],
        suffixes: &[&str],
        then: impl FnOnce(&Self, gio::File) + 'static,
    ) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some(kind));
        for mime in mimes {
            filter.add_mime_type(mime);
        }
        for suffix in suffixes {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);

        let dialog = gtk::FileDialog::builder()
            .title(title)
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
                    then(&viewer, file);
                }
            },
        );
    }
}

/// What to say once `name` was saved: `how` (", encrypted"), which
/// redacted pages had to become images, and on which pages recognized text
/// could not replace their text.
fn saved_message(name: &str, how: &str, saved: &save::Saved) -> String {
    let mut message = format!("Saved “{name}”{how}");
    match saved.flattened {
        0 => {}
        1 => message.push_str("; a redacted page became an image"),
        n => message.push_str(&format!("; {n} redacted pages became images")),
    }
    match saved.not_replaced {
        0 => {}
        1 => message.push_str("; the text of a page could not be replaced"),
        n => message.push_str(&format!("; the text of {n} pages could not be replaced")),
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_format() {
        let png = Some(Format::Png);
        assert_eq!(with_extension("report.pdf", png), "report.png");
        assert_eq!(
            with_extension("Report.PDF", Some(Format::JpegXl)),
            "Report.jxl"
        );
        assert_eq!(with_extension("report.png", None), "report.pdf");
        assert_eq!(with_extension("report", png), "report.png");
        assert_eq!(with_extension("report.v2", png), "report.v2.png");
    }
}
