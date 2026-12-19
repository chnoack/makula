//! Recognizing text (`t`): choosing pages and languages, running Tesseract
//! in the background with its progress, and keeping what it found as an
//! unsaved change. The work itself is in `crate::ocr`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};

use super::Viewer;
use super::document::OpenDocument;
use crate::commands::Command;
use crate::ocr::{self, Job, Progress, Recognized, Source, tesseract};
use crate::page::PageRef;

/// The languages chosen until the user chooses others, where Tesseract has
/// them.
const PRESET: [&str; 2] = ["deu", "eng"];

/// How often the progress is shown anew.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// How long a look for a page to recognize may hold up the window at a
/// time.
const LOOK_SLICE: Duration = Duration::from_millis(5);

/// The look for a page without text, for the footer to offer `t`: which
/// document state it is for, and its run.
#[derive(Debug, Default)]
pub(super) struct Lookout {
    /// The file, the pages shown and how many recognitions there were.
    looked_at: Option<(String, Vec<PageRef>, usize)>,
    run: u64,
}

/// The pages to recognize.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pages {
    Current,
    Selected,
    All,
}

impl Viewer {
    /// Ask which pages to recognize, in which languages, and whether to
    /// replace text they have; then recognize them.
    pub(super) fn recognize_text(&self) {
        if self.0.saving.get() || self.0.state.borrow().doc.is_none() {
            return;
        }
        let installed = match tesseract::languages() {
            Ok(installed) if installed.is_empty() => {
                return self.toast("Tesseract has no language data installed");
            }
            Ok(installed) => installed,
            Err(_) => return self.explain_tesseract(),
        };
        let chosen_languages: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(
            self.0
                .ocr_languages
                .borrow()
                .clone()
                .unwrap_or_else(|| PRESET.map(str::to_owned).to_vec())
                .into_iter()
                .filter(|l| installed.contains(l))
                .collect(),
        ));

        // The pages: the selected ones, if more than one is.
        let selected = self.chosen_pages();
        let mut choices = vec![(Pages::Current, "This page".to_owned())];
        if selected.len() > 1 {
            choices.push((
                Pages::Selected,
                format!("The {} selected pages", selected.len()),
            ));
        }
        choices.push((Pages::All, "All pages".to_owned()));
        let default = if selected.len() > 1 {
            Pages::Selected
        } else {
            Pages::All
        };
        let pages = Rc::new(Cell::new(default));
        let page_list = boxed_list();
        let mut group: Option<gtk::CheckButton> = None;
        for (choice, label) in choices {
            let check = gtk::CheckButton::builder()
                .active(choice == default)
                .valign(gtk::Align::Center)
                .build();
            check.set_group(group.as_ref());
            group.get_or_insert_with(|| check.clone());
            let pages = pages.clone();
            check.connect_toggled(move |check| {
                if check.is_active() {
                    pages.set(choice);
                }
            });
            let row = adw::ActionRow::builder()
                .title(label)
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            page_list.append(&row);
        }

        let replace = adw::SwitchRow::builder()
            .title("Replace Existing Text")
            .subtitle("Recognize scans again that already have recognized text")
            .build();
        // Only where there is text to replace: hidden until a look at the
        // pages in the background finds some.
        let replace_list = boxed_list();
        replace_list.append(&replace);
        replace_list.set_visible(false);
        self.find_replaceable_text(&replace_list);

        let dialog = adw::AlertDialog::builder()
            .heading("Recognize Text")
            .body(
                "Tesseract recognizes the text, so it can be searched, selected and \
                 copied. It is added to the file when you save.",
            )
            .close_response("cancel")
            .default_response("recognize")
            .build();
        dialog.add_responses(&[("cancel", "_Cancel"), ("recognize", "_Recognize")]);
        dialog.set_response_appearance("recognize", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("recognize", !chosen_languages.borrow().is_empty());

        let language_list = boxed_list();
        let mut named: Vec<(String, String)> = installed
            .iter()
            .map(|code| (language_name(code), code.clone()))
            .collect();
        named.sort();
        for (name, code) in named {
            let check = gtk::CheckButton::builder()
                .active(chosen_languages.borrow().contains(&code))
                .valign(gtk::Align::Center)
                .build();
            let chosen = chosen_languages.clone();
            let dialog = dialog.downgrade();
            check.connect_toggled(move |check| {
                let mut chosen = chosen.borrow_mut();
                chosen.retain(|l| *l != code);
                if check.is_active() {
                    chosen.push(code.clone());
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled("recognize", !chosen.is_empty());
                }
            });
            let row = adw::ActionRow::builder()
                .title(name)
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            language_list.append(&row);
        }
        let languages = gtk::ScrolledWindow::builder()
            .child(&language_list)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(220)
            .build();

        let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
        content.append(&page_list);
        content.append(&replace_list);
        content.append(
            &gtk::Label::builder()
                .label("Languages")
                .xalign(0.0)
                .css_classes(["heading"])
                .build(),
        );
        content.append(&languages);
        dialog.set_extra_child(Some(&content));

        let weak = self.weak();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if response != "recognize" {
                    return;
                }
                let Some(viewer) = Self::upgrade(&weak) else {
                    return;
                };
                // Kept in the order chosen.
                let languages = chosen_languages.borrow().clone();
                viewer.0.ocr_languages.replace(Some(languages.clone()));
                let positions = match pages.get() {
                    Pages::Current => viewer.current_page().into_iter().collect(),
                    Pages::Selected => selected.clone(),
                    Pages::All => (0..viewer.n_pages()).collect(),
                };
                viewer.recognize_pages(&positions, replace.is_active(), languages);
            },
        );
    }

    /// Show `switch` once one of the pages shown turns out to have text
    /// that recognized text could replace (an earlier recognition's).
    fn find_replaceable_text(&self, switch: &gtk::ListBox) {
        let (sources, pages) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            let Some(sources) = sources(doc) else {
                return;
            };
            (sources, doc.pages.as_slice().to_vec())
        };
        let switch = switch.downgrade();
        glib::spawn_future_local(async move {
            let found =
                gio::spawn_blocking(move || ocr::has_replaceable_text(&sources, &pages)).await;
            if let (Ok(Ok(true)), Some(switch)) = (found, switch.upgrade()) {
                switch.set_visible(true);
            }
        });
    }

    /// Show `t` in the footer once one of the pages of `doc` turns out to
    /// have no text, not recognized yet. Looks anew when the pages or what
    /// was recognized change, a page at a time while the window is idle,
    /// so a long document with text throughout never holds it up.
    pub(super) fn look_for_pages_to_recognize(&self, doc: Option<&OpenDocument>) {
        let looked_at = doc.map(|doc| {
            let pages = doc.pages.as_slice().to_vec();
            (doc.file.uri().to_string(), pages, doc.recognized_count())
        });
        let run = {
            let mut lookout = self.0.recognizable.borrow_mut();
            if lookout.looked_at == looked_at {
                return;
            }
            lookout.looked_at = looked_at.clone();
            lookout.run += 1;
            lookout.run
        };
        self.0.footer.set_shown(Command::Ocr, false);
        let Some((_, pages, _)) = looked_at else {
            return;
        };
        let mut next = 0;
        let weak = self.weak();
        glib::idle_add_local(move || {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::ControlFlow::Break;
            };
            // Looked at again since, or for another document.
            if viewer.0.recognizable.borrow().run != run {
                return glib::ControlFlow::Break;
            }
            let state = viewer.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return glib::ControlFlow::Break;
            };
            let start = std::time::Instant::now();
            while next < pages.len() && start.elapsed() < LOOK_SLICE {
                let page = pages[next];
                next += 1;
                if !doc.is_recognized(page) && !has_text(doc, page) {
                    viewer.0.footer.set_shown(Command::Ocr, true);
                    return glib::ControlFlow::Break;
                }
            }
            if next < pages.len() {
                glib::ControlFlow::Continue
            } else {
                glib::ControlFlow::Break
            }
        });
    }

    fn n_pages(&self) -> i32 {
        let state = self.0.state.borrow();
        state.doc.as_ref().map_or(0, |doc| doc.n_pages())
    }

    /// Recognize the pages at `positions` in `languages`: those without
    /// text, or with `replace` all of them, their text replaced.
    fn recognize_pages(&self, positions: &[i32], replace: bool, languages: Vec<String>) {
        let pages = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            pages_to_recognize(doc, positions, replace)
        };
        if pages.is_empty() {
            return self.toast(if positions.len() == 1 {
                "The page already has text; replace it to recognize it anyway"
            } else {
                "The pages already have text; replace it to recognize them anyway"
            });
        }
        self.recognize(pages, languages);
    }

    /// Recognize `pages` (each with whether it has text, which goes) in
    /// `languages` in the background, showing how far it got, then keep
    /// what was found.
    fn recognize(&self, pages: Vec<(PageRef, bool)>, languages: Vec<String>) {
        let (sources, jobs) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            let Some(sources) = sources(doc) else {
                return self.toast("Only local files can be recognized");
            };
            let jobs: Vec<Job> = pages
                .iter()
                .map(|&(page, _)| Job {
                    page,
                    redactions: doc.redactions_on(page).copied().collect(),
                })
                .collect();
            (sources, jobs)
        };
        let progress = Arc::new(Progress::default());
        // The pages to recognize, and how many were left out: the text of a
        // page that is not a scan stays, and never makes it an image.
        let job = {
            let progress = progress.clone();
            let pages = pages.clone();
            move || -> Result<_, String> {
                let with_text: Vec<PageRef> = pages
                    .iter()
                    .filter(|(_, has_text)| *has_text)
                    .map(|(page, _)| *page)
                    .collect();
                let scans = ocr::replaceable(&sources, &with_text)?;
                let skipped: Vec<PageRef> = with_text
                    .iter()
                    .zip(scans)
                    .filter(|(_, scan)| !scan)
                    .map(|(page, _)| *page)
                    .collect();
                let jobs: Vec<Job> = jobs
                    .into_iter()
                    .filter(|job| !skipped.contains(&job.page))
                    .collect();
                progress.set_total(jobs.len());
                if jobs.is_empty() {
                    return Ok((Vec::new(), skipped.len()));
                }
                let found = ocr::recognize(sources, jobs, &languages, &progress)?;
                Ok((found, skipped.len()))
            }
        };
        self.write_in_background(
            "Recognizing text…".to_owned(),
            job,
            move |viewer, result| {
                let (found, skipped) = match result {
                    Ok(found) => found,
                    Err(message) if message == tesseract::CANCELLED => {
                        return viewer.toast("Text recognition cancelled");
                    }
                    Err(message) => {
                        return viewer.toast(&format!("Could not recognize text: {message}"));
                    }
                };
                let count = found.len();
                let with_text = found.iter().filter(|(_, lines)| !lines.is_empty()).count();
                let found = found
                    .into_iter()
                    .map(|(page, lines)| {
                        let replace = pages.iter().any(|&(p, has_text)| p == page && has_text);
                        (page, Recognized { lines, replace })
                    })
                    .collect();
                if let Some(doc) = viewer.0.state.borrow_mut().doc.as_mut() {
                    doc.recognized(found);
                }
                viewer.update_view();
                let mut message = match (with_text, count) {
                    (_, 0) => "No text recognized".to_owned(),
                    (0, _) => "No text found".to_owned(),
                    (1, 1) => "Text recognized".to_owned(),
                    (n, total) if n == total => format!("Text recognized on {n} pages"),
                    (n, total) => format!("Text recognized on {n} of {total} pages"),
                };
                match skipped {
                    0 => {}
                    1 => message.push_str("; a page with visible text was left as it is"),
                    n => message.push_str(&format!(
                        "; {n} pages with visible text were left as they are"
                    )),
                }
                viewer.toast(&message);
            },
        );
        self.show_progress(progress);
    }

    /// Show how far the recognition got in its busy message, which gets a
    /// button to cancel it, until it ends.
    fn show_progress(&self, progress: Arc<Progress>) {
        let weak = self.weak();
        glib::timeout_add_local(PROGRESS_INTERVAL, move || {
            let Some(viewer) = Self::upgrade(&weak) else {
                return glib::ControlFlow::Break;
            };
            if !viewer.0.saving.get() {
                return glib::ControlFlow::Break;
            }
            // Shown once recognizing takes a moment.
            if let Some(toast) = viewer.0.busy_toast.borrow().as_ref() {
                toast.set_title(&match progress.total() {
                    0 => "Recognizing text…".to_owned(),
                    total => format!("Recognizing text… {} of {total} pages", progress.done()),
                });
                if toast.button_label().is_none() {
                    toast.set_button_label(Some("_Cancel"));
                    let progress = progress.clone();
                    toast.connect_button_clicked(move |_| progress.cancel());
                }
            }
            glib::ControlFlow::Continue
        });
    }

    /// Say that recognizing text needs Tesseract, and how to install it.
    fn explain_tesseract(&self) {
        let dialog = adw::AlertDialog::builder()
            .heading("Tesseract Is Needed")
            .body(
                "Makula recognizes text with Tesseract, which is not installed. \
                 Install it with its German and English language data:\n\n\
                 Arch: tesseract tesseract-data-deu tesseract-data-eng\n\
                 Debian/Ubuntu: tesseract-ocr tesseract-ocr-deu tesseract-ocr-eng\n\
                 Fedora: tesseract tesseract-langpack-deu tesseract-langpack-eng\n\
                 macOS: brew install tesseract tesseract-lang",
            )
            .close_response("close")
            .build();
        dialog.add_response("close", "_Close");
        dialog.present(Some(&self.0.window));
    }
}

/// Whether `page` of `doc` has text in its file.
fn has_text(doc: &OpenDocument, page: PageRef) -> bool {
    doc.file(page.file)
        .and_then(|f| crate::page::poppler_page(f, page.index))
        .and_then(|p| p.text())
        .is_some_and(|text| !text.trim().is_empty())
}

/// The pages shown at `positions` to recognize, each with whether its file
/// gives it text: those without text, not recognized yet; with `replace`
/// all of them (whether their text can be replaced is for later).
fn pages_to_recognize(
    doc: &OpenDocument,
    positions: &[i32],
    replace: bool,
) -> Vec<(PageRef, bool)> {
    positions
        .iter()
        .filter_map(|&position| doc.pages.get(position))
        .map(|page| (page, has_text(doc, page)))
        .filter(|&(page, has_text)| replace || !(has_text || doc.is_recognized(page)))
        .collect()
}

/// The files the pages of `doc` come from, as `ocr::recognize` takes
/// them: its own, then its imports, each with its password. `None` if its
/// own is not a local file.
fn sources(doc: &OpenDocument) -> Option<Vec<(Source, Option<String>)>> {
    let mut sources = vec![(Source::Path(doc.file.path()?), doc.password.clone())];
    for import in &doc.imports {
        let source = &import.source;
        sources.push((Source::Bytes(source.bytes.clone()), source.password.clone()));
    }
    Some(sources)
}

fn boxed_list() -> gtk::ListBox {
    gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build()
}

/// The English name of Tesseract's language `code`, or the code itself if
/// it is not a common one.
fn language_name(code: &str) -> String {
    let name = match code {
        "afr" => "Afrikaans",
        "ara" => "Arabic",
        "bul" => "Bulgarian",
        "cat" => "Catalan",
        "ces" => "Czech",
        "chi_sim" => "Chinese (Simplified)",
        "chi_tra" => "Chinese (Traditional)",
        "dan" => "Danish",
        "deu" => "German",
        "deu_frak" | "frk" => "German (Fraktur)",
        "deu_latf" => "German (Latin Fraktur)",
        "ell" => "Greek",
        "eng" => "English",
        "est" => "Estonian",
        "fin" => "Finnish",
        "fra" => "French",
        "heb" => "Hebrew",
        "hin" => "Hindi",
        "hrv" => "Croatian",
        "hun" => "Hungarian",
        "ind" => "Indonesian",
        "ita" => "Italian",
        "jpn" => "Japanese",
        "kor" => "Korean",
        "lat" => "Latin",
        "lav" => "Latvian",
        "lit" => "Lithuanian",
        "nld" => "Dutch",
        "nor" => "Norwegian",
        "pol" => "Polish",
        "por" => "Portuguese",
        "ron" => "Romanian",
        "rus" => "Russian",
        "slk" => "Slovak",
        "slv" => "Slovenian",
        "spa" => "Spanish",
        "srp" => "Serbian",
        "swe" => "Swedish",
        "tha" => "Thai",
        "tur" => "Turkish",
        "ukr" => "Ukrainian",
        "vie" => "Vietnamese",
        _ => return code.to_owned(),
    };
    name.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pages_chosen_without_text_are_recognized() {
        let path =
            super::super::document::insert_tests::pdf("ocr-choice", &["text", "", "", "more"]);
        let mut doc = OpenDocument::load(&gio::File::for_path(&path), None)
            .ok()
            .unwrap();
        doc.settle();
        let own = PageRef::own;
        let all = [0, 1, 2, 3];
        assert_eq!(
            pages_to_recognize(&doc, &all, false),
            [(own(1), false), (own(2), false)]
        );
        assert_eq!(pages_to_recognize(&doc, &[0], false), []);
        assert_eq!(pages_to_recognize(&doc, &[2, 3], false), [(own(2), false)]);
        // Replacing: every page, those with text marked.
        let marked = [
            (own(0), true),
            (own(1), false),
            (own(2), false),
            (own(3), true),
        ];
        assert_eq!(pages_to_recognize(&doc, &all, true), marked);

        // Recognized pages are not again, unless replacing.
        let found = |text: &str| ocr::Recognized {
            lines: vec![ocr::Line {
                rect: [10.0, 10.0, 60.0, 20.0],
                words: vec![ocr::Word {
                    text: text.to_owned(),
                    rect: [10.0, 10.0, 60.0, 20.0],
                }],
            }],
            replace: false,
        };
        doc.recognized(vec![(own(1), found("eins"))]);
        assert_eq!(pages_to_recognize(&doc, &all, false), [(own(2), false)]);
        assert_eq!(
            pages_to_recognize(&doc, &all, true),
            marked,
            "its file has no text"
        );

        // Positions are of the pages shown: after a deletion, others.
        assert!(doc.delete(&[0]));
        assert_eq!(
            pages_to_recognize(&doc, &[0, 1], true),
            [(own(1), false), (own(2), false)]
        );
        assert_eq!(pages_to_recognize(&doc, &[5], true), [], "no such page");
    }

    #[test]
    fn languages_have_names() {
        assert_eq!(language_name("deu"), "German");
        assert_eq!(language_name("chi_sim"), "Chinese (Simplified)");
        assert_eq!(language_name("xyz"), "xyz");
    }
}
