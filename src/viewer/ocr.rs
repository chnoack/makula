//! Recognizing text (`o`): asking first, running Tesseract in the
//! background, and keeping what it found as an unsaved change. The work
//! itself is in `crate::ocr`.

use adw::prelude::*;
use gtk::gio;

use super::Viewer;
use crate::ocr::{self, Job, Source, tesseract};
use crate::page::PageRef;

/// The languages recognized, where Tesseract has them.
const LANGUAGES: [(&str, &str); 2] = [("deu", "German"), ("eng", "English")];

impl Viewer {
    /// Recognize the text of the pages without any, after asking.
    pub(super) fn recognize_text(&self) {
        if self.0.saving.get() {
            return;
        }
        let installed = match tesseract::languages() {
            Ok(installed) => installed,
            Err(_) => return self.explain_tesseract(),
        };
        let languages: Vec<(&str, &str)> = LANGUAGES
            .into_iter()
            .filter(|(code, _)| installed.iter().any(|l| l == code))
            .collect();
        if languages.is_empty() {
            return self.toast("Tesseract has no German or English language data");
        }
        let pages = self.pages_without_text();
        if pages.is_empty() {
            return self.toast("Every page already has text");
        }
        let names: Vec<&str> = languages.iter().map(|(_, name)| *name).collect();
        let count = match pages.len() {
            1 => "the page".to_owned(),
            n => format!("the {n} pages"),
        };
        let dialog = adw::AlertDialog::builder()
            .heading("Recognize Text?")
            .body(format!(
                "Recognizes {count} without text ({}) with Tesseract, so their text can be \
                 searched, selected and copied. It is added to the file when you save.",
                names.join(", ")
            ))
            .close_response("cancel")
            .default_response("recognize")
            .build();
        dialog.add_responses(&[("cancel", "_Cancel"), ("recognize", "_Recognize")]);
        dialog.set_response_appearance("recognize", adw::ResponseAppearance::Suggested);
        let codes: Vec<String> = languages
            .iter()
            .map(|(code, _)| (*code).to_owned())
            .collect();
        let weak = self.weak();
        dialog.choose(
            Some(&self.0.window),
            gio::Cancellable::NONE,
            move |response| {
                if response == "recognize"
                    && let Some(viewer) = Self::upgrade(&weak)
                {
                    viewer.recognize(pages, codes);
                }
            },
        );
    }

    /// The pages shown that have no text: none in the file, none recognized
    /// yet.
    fn pages_without_text(&self) -> Vec<PageRef> {
        let state = self.0.state.borrow();
        let Some(doc) = state.doc.as_ref() else {
            return Vec::new();
        };
        doc.pages
            .as_slice()
            .iter()
            .copied()
            .filter(|&page| !doc.is_recognized(page))
            .filter(|&page| {
                doc.poppler_page(page)
                    .and_then(|p| p.text())
                    .is_none_or(|text| text.trim().is_empty())
            })
            .collect()
    }

    /// Recognize `pages` in `languages` in the background, then keep what
    /// was found.
    fn recognize(&self, pages: Vec<PageRef>, languages: Vec<String>) {
        let (sources, jobs) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            let Some(path) = doc.file.path() else {
                return self.toast("Only local files can be recognized");
            };
            let mut sources = vec![(Source::Path(path), doc.password.clone())];
            for import in &doc.imports {
                let source = &import.source;
                sources.push((Source::Bytes(source.bytes.clone()), source.password.clone()));
            }
            let jobs: Vec<Job> = pages
                .iter()
                .map(|&page| Job {
                    page,
                    redactions: doc.redactions_on(page).copied().collect(),
                })
                .collect();
            (sources, jobs)
        };
        let count = jobs.len();
        let job = move || ocr::recognize(sources, jobs, &languages);
        self.write_in_background(
            "Recognizing text…".to_owned(),
            job,
            move |viewer, result| {
                let found = match result {
                    Ok(found) => found,
                    Err(message) => {
                        return viewer.toast(&format!("Could not recognize text: {message}"));
                    }
                };
                let with_text = found.iter().filter(|(_, lines)| !lines.is_empty()).count();
                if let Some(doc) = viewer.0.state.borrow_mut().doc.as_mut() {
                    doc.recognized(found);
                }
                viewer.update_view();
                viewer.toast(&match (with_text, count) {
                    (0, _) => "No text found".to_owned(),
                    (1, 1) => "Text recognized".to_owned(),
                    (n, total) if n == total => format!("Text recognized on {n} pages"),
                    (n, total) => format!("Text recognized on {n} of {total} pages"),
                });
            },
        );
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
