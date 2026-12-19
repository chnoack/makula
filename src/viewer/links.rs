//! Following the links on a page, and going back.

use gtk::gio;

use super::Viewer;
use crate::links::{Link, Step, Target};
use crate::page::PageRef;

/// Points of the page left visible above a link's destination.
const ABOVE_DESTINATION: f64 = 12.0;

/// URI schemes a link may open in another program: web pages and mail.
const OPENED: [&str; 3] = ["http", "https", "mailto"];

/// The scheme of `uri`, in lower case.
fn scheme(uri: &str) -> Option<String> {
    let (scheme, _) = uri.split_once(':')?;
    let valid = scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c));
    valid.then(|| scheme.to_ascii_lowercase())
}

/// Whether a link to `uri` is opened, in the browser or mail program.
fn opens(uri: &str) -> bool {
    scheme(uri).is_some_and(|s| OPENED.contains(&s.as_str()))
}

impl Viewer {
    /// The link under the canvas point `(x, y)`, if any.
    pub(super) fn link_under(&self, x: f64, y: f64) -> Option<Link> {
        let layout = self.layout()?;
        if !layout.contains(x, y) {
            return None;
        }
        let point = self.page_point(layout, x, y)?;
        self.0.state.borrow().doc.as_ref()?.link_at(point)
    }

    /// What a link leads to, for its tooltip.
    pub(super) fn describe_link(&self, link: &Link) -> String {
        match &link.target {
            Target::Page { index, .. } => {
                let state = self.0.state.borrow();
                let Some(doc) = state.doc.as_ref() else {
                    return String::new();
                };
                let page = PageRef {
                    file: doc.current.file,
                    index: *index,
                };
                match doc.pages.position_of(page) {
                    Some(position) => format!("Page {}", position + 1),
                    None => "A page no longer in the document".into(),
                }
            }
            Target::Step(Step::Next) => "Next page".into(),
            Target::Step(Step::Previous) => "Previous page".into(),
            Target::Step(Step::First) => "First page".into(),
            Target::Step(Step::Last) => "Last page".into(),
            Target::Uri(uri) if opens(uri) => uri.clone(),
            Target::Uri(uri) => format!("{uri} (not opened)"),
            Target::Unsupported(what) => format!("Not followed: {what}"),
        }
    }

    /// Follow the link under the canvas point `(x, y)`. Returns whether
    /// there was one.
    pub(super) fn follow_link_at(&self, x: f64, y: f64) -> bool {
        let Some(link) = self.link_under(x, y) else {
            return false;
        };
        let file = self
            .0
            .state
            .borrow()
            .doc
            .as_ref()
            .map_or(0, |d| d.current.file);
        self.follow(link.target, file);
        true
    }

    /// Go where `target` leads; its pages are those of `file`.
    pub(super) fn follow(&self, target: Target, file: usize) {
        match target {
            Target::Page { index, top } => self.follow_to_page(PageRef { file, index }, top),
            Target::Step(step) => self.go_to(
                |current, n| match step {
                    Step::Next => current + 1,
                    Step::Previous => current - 1,
                    Step::First => 0,
                    Step::Last => n - 1,
                },
                0.0,
            ),
            Target::Uri(uri) if opens(&uri) => {
                gtk::UriLauncher::new(&uri).launch(
                    Some(&self.0.window),
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            }
            Target::Uri(uri) => {
                let scheme = scheme(&uri).unwrap_or_default();
                self.toast(&format!("Links to “{scheme}:” addresses are not opened"));
            }
            Target::Unsupported(what) => self.toast(&format!("Makula does not follow {what}")),
        }
    }

    /// Turn to `page`, `top` points below its top if given, remembering
    /// where to go back to.
    fn follow_to_page(&self, page: PageRef, top: Option<f64>) {
        let (position, from) = {
            let state = self.0.state.borrow();
            let Some(doc) = state.doc.as_ref() else {
                return;
            };
            (doc.pages.position_of(page), (doc.current, state.pan.1))
        };
        let Some(position) = position else {
            self.toast("The linked page is no longer in the document");
            return;
        };
        if let Some(doc) = self.0.state.borrow_mut().doc.as_mut() {
            doc.back.push(from);
        }
        self.show_at(position, |viewer| {
            let top = top?;
            let layout = viewer.layout()?;
            let state = viewer.0.state.borrow();
            let doc = state.doc.as_ref()?;
            let (w, h) = doc.page.size();
            let (_, y) = doc.rotation().apply(0.0, top, w, h);
            Some(
                layout
                    .pan_to((0.0, y - ABOVE_DESTINATION), (0.0, 0.0))
                    .1
                    .max(0.0),
            )
        });
        // Back is possible now, even on the same page.
        self.refresh();
    }

    /// Return to where the last link was followed from.
    pub(super) fn go_back(&self) {
        let back = {
            let mut state = self.0.state.borrow_mut();
            let Some(doc) = state.doc.as_mut() else {
                return;
            };
            doc.back
                .pop()
                .map(|(page, pan)| (doc.pages.position_of(page), pan))
        };
        match back {
            Some((Some(position), pan)) => self.show_at(position, |_| Some(pan)),
            Some((None, _)) => self.toast("That page is no longer in the document"),
            None => {}
        }
        self.refresh();
    }

    /// Show the page at `position`, then scroll it down to what `pan`
    /// returns, worked out once the page is laid out.
    fn show_at(&self, position: i32, pan: impl FnOnce(&Viewer) -> Option<f64>) {
        if self.current_page() != Some(position) {
            self.go_to(|_, _| position, 0.0);
        }
        if let Some(pan) = pan(self) {
            self.0.state.borrow_mut().pan.1 = pan;
            self.update_view();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_web_and_mail_links() {
        assert!(opens("https://example.org/a?b=c"));
        assert!(opens("HTTP://example.org"));
        assert!(opens("mailto:someone@example.org"));
        assert!(!opens("file:///etc/passwd"));
        assert!(!opens("javascript:alert(1)"));
        assert!(!opens("smb://server/share"));
        assert!(!opens("example.org"));
        assert_eq!(scheme("Ftp://x").as_deref(), Some("ftp"));
        assert_eq!(scheme("no scheme here").as_deref(), None);
    }
}
