//! Text search: finding matches with poppler and walking through them.
//!
//! Pages are searched one by one (the viewer drives this from idle time),
//! starting at the current page and wrapping around, so the first match
//! after the current position shows up immediately even in long documents.
//! `find_on_page` does the actual poppler lookup and is called from
//! `worker.rs`, off the UI thread; `Search` is plain state that accumulates
//! the results back on the UI thread and tracks which match is current.

use poppler::{FindFlags, Page};

/// Searching stops after this many matches, so a query like "e" in a huge
/// document cannot use up memory; the count then reads "10000+".
pub const MAX_MATCHES: usize = 10_000;

/// A rectangle in unrotated page coordinates (PDF points, top-left origin):
/// `(x1, y1, x2, y2)`.
pub type Rect = (f64, f64, f64, f64);

/// One match: a rectangle per line it covers.
#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    pub rects: Vec<Rect>,
}

/// vim-style smart case: case-sensitive only if the query has a capital.
pub fn is_case_sensitive(query: &str) -> bool {
    query.chars().any(char::is_uppercase)
}

/// All matches of `query` on `page`, in reading order. A match may run
/// across line breaks: a space in the query matches one, and a word
/// hyphenated at the end of a line matches without its hyphen.
pub fn find_on_page(page: &Page, query: &str) -> Vec<Match> {
    let mut flags = FindFlags::DEFAULT | FindFlags::IGNORE_DIACRITICS | FindFlags::MULTILINE;
    if is_case_sensitive(query) {
        flags |= FindFlags::CASE_SENSITIVE;
    }
    // poppler reports find results with a bottom-left origin.
    let (_, height) = page.size();
    found(page, query, flags)
        .into_iter()
        .map(|rects| Match {
            rects: rects
                .into_iter()
                .map(|(x1, y1, x2, y2)| (x1, height - y2, x2, height - y1))
                .collect(),
        })
        .collect()
}

/// poppler's matches as groups of rectangles, bottom-left origin.
///
/// Read through the C API: whether a match goes on in the next rectangle
/// is kept in poppler's own rectangle data, which poppler-rs drops when
/// it copies the rectangles.
fn found(page: &Page, query: &str, flags: FindFlags) -> Vec<Vec<Rect>> {
    use gtk::glib::translate::{IntoGlib, ToGlibPtr};
    use poppler::ffi;

    let mut matches = Vec::new();
    let mut current: Vec<Rect> = Vec::new();
    let query = std::ffi::CString::new(query.replace('\0', "")).unwrap_or_default();
    // SAFETY: the list and its rectangles are ours, each freed once after
    // it is read; poppler allocates them as its extended rectangles, as
    // the `find_get_*` functions expect.
    unsafe {
        let list = ffi::poppler_page_find_text_with_options(
            page.to_glib_none().0,
            query.as_ptr(),
            flags.into_glib(),
        );
        let mut node = list;
        while !node.is_null() {
            let rect = (*node).data as *mut ffi::PopplerRectangle;
            if !rect.is_null() {
                let r = &*rect;
                current.push((r.x1, r.y1, r.x2, r.y2));
                if ffi::poppler_rectangle_find_get_match_continued(rect) == 0 {
                    matches.push(std::mem::take(&mut current));
                }
                ffi::poppler_rectangle_free(rect);
            }
            node = (*node).next;
        }
        gtk::glib::ffi::g_list_free(list);
    }
    if !current.is_empty() {
        matches.push(current);
    }
    matches
}

/// A running or finished search over a document.
///
/// Owned by the UI thread; it only accumulates results handed to it by
/// `record` (typically computed on a worker thread) and does no searching
/// itself.
#[derive(Debug)]
pub struct Search {
    pub query: String,
    /// Matches per page; `None` until the page has been searched.
    pages: Vec<Option<Vec<Match>>>,
    /// Pages still to search, in order.
    pending: std::collections::VecDeque<usize>,
    /// The current match as `(page, index on that page)`.
    pub current: Option<(usize, usize)>,
    /// Matches found so far.
    found: usize,
    /// Stopped early at `MAX_MATCHES`.
    truncated: bool,
}

impl Search {
    /// Start searching `n_pages` pages, beginning at `start_page`.
    pub fn new(query: &str, n_pages: usize, start_page: usize) -> Self {
        let start = start_page.min(n_pages.saturating_sub(1));
        Self {
            query: query.to_owned(),
            pages: vec![None; n_pages],
            pending: (start..n_pages).chain(0..start).collect(),
            current: None,
            found: 0,
            truncated: false,
        }
    }

    /// The next page that still needs to be searched.
    pub fn next_page(&mut self) -> Option<usize> {
        self.pending.pop_front()
    }

    pub fn is_done(&self) -> bool {
        self.pending.is_empty()
    }

    /// Whether the search stopped at `MAX_MATCHES` before the end.
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    /// Store a page's matches. Returns `true` if this produced the first
    /// current match (the viewer then jumps to it).
    pub fn record(&mut self, page: usize, mut matches: Vec<Match>) -> bool {
        let room = MAX_MATCHES - self.found;
        if matches.len() >= room {
            // `>=`: at exactly the limit there may be more on later pages.
            self.truncated = matches.len() > room || !self.pending.is_empty();
            matches.truncate(room);
            self.pending.clear();
        }
        self.found += matches.len();
        let first = self.current.is_none() && !matches.is_empty();
        if first {
            self.current = Some((page, 0));
        }
        if let Some(slot) = self.pages.get_mut(page) {
            *slot = Some(matches);
        }
        first
    }

    pub fn matches_on(&self, page: usize) -> &[Match] {
        self.pages
            .get(page)
            .and_then(|m| m.as_deref())
            .unwrap_or(&[])
    }

    /// Number of matches found so far.
    pub fn total(&self) -> usize {
        self.found
    }

    /// 1-based position of the current match among those found so far.
    pub fn position(&self) -> Option<usize> {
        let (page, index) = self.current?;
        let before: usize = self.pages[..page].iter().flatten().map(Vec::len).sum();
        Some(before + index + 1)
    }

    /// Move to the next (or previous) match, wrapping around the document.
    /// Without a current match, starts from `from_page`.
    pub fn step(&mut self, forward: bool, from_page: usize) -> Option<(usize, usize)> {
        let n = self.pages.len();
        if n == 0 || self.total() == 0 {
            return None;
        }
        let count = |page: usize| self.matches_on(page).len();

        let next = match self.current {
            Some((page, index)) if forward && index + 1 < count(page) => (page, index + 1),
            Some((page, index)) if !forward && index > 0 => (page, index - 1),
            current => {
                // Walk to the next page (in the chosen direction) with matches.
                let (start, include_start) = match current {
                    Some((page, _)) => (page, false),
                    None => (from_page.min(n - 1), true),
                };
                let mut page = start;
                let mut first = include_start;
                loop {
                    if !first {
                        page = if forward {
                            (page + 1) % n
                        } else {
                            (page + n - 1) % n
                        };
                    }
                    first = false;
                    let c = count(page);
                    if c > 0 {
                        break (page, if forward { 0 } else { c - 1 });
                    }
                }
            }
        };
        self.current = Some(next);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m() -> Match {
        Match {
            rects: vec![(0.0, 0.0, 1.0, 1.0)],
        }
    }

    /// Matches per page: page 0 → 2, page 1 → 0, page 2 → 1.
    fn sample(start: usize) -> Search {
        let mut s = Search::new("x", 3, start);
        while let Some(page) = s.next_page() {
            let n = [2, 0, 1][page];
            s.record(page, vec![m(); n]);
        }
        s
    }

    #[test]
    fn stops_at_the_match_limit() {
        let one = || Match {
            rects: vec![(0.0, 0.0, 1.0, 1.0)],
        };
        let mut s = Search::new("e", 4, 0);
        let page = |n| (0..n).map(|_| one()).collect::<Vec<_>>();
        s.next_page();
        s.record(0, page(MAX_MATCHES - 10));
        assert!(!s.is_done() && !s.is_truncated());
        s.next_page();
        s.record(1, page(25));
        assert_eq!(s.total(), MAX_MATCHES);
        assert!(s.is_done() && s.is_truncated());
        assert_eq!(s.matches_on(1).len(), 10);
        assert_eq!(s.next_page(), None, "pages 2 and 3 are skipped");
        // Navigation still works within what was found, wrapping around.
        s.current = Some((1, 9));
        assert_eq!(s.step(true, 0), Some((0, 0)));
    }

    #[test]
    fn exactly_the_limit_on_the_last_page_is_not_truncated() {
        let mut s = Search::new("e", 1, 0);
        s.next_page();
        let matches = (0..MAX_MATCHES)
            .map(|_| Match {
                rects: vec![(0.0, 0.0, 1.0, 1.0)],
            })
            .collect();
        s.record(0, matches);
        assert!(s.is_done() && !s.is_truncated());
    }

    #[test]
    fn smart_case() {
        assert!(!is_case_sensitive("poppler"));
        assert!(is_case_sensitive("Poppler"));
    }

    #[test]
    fn scans_from_the_current_page_and_wraps() {
        let mut s = Search::new("x", 4, 2);
        let order: Vec<_> = std::iter::from_fn(|| s.next_page()).collect();
        assert_eq!(order, vec![2, 3, 0, 1]);
        assert!(s.is_done());
    }

    #[test]
    fn first_hit_becomes_current() {
        let mut s = Search::new("x", 3, 1);
        assert!(!s.record(1, vec![]));
        assert!(s.record(2, vec![m()]));
        assert!(!s.record(0, vec![m(), m()]));
        assert_eq!(s.current, Some((2, 0)));
        assert_eq!(s.total(), 3);
        assert_eq!(s.position(), Some(3));
    }

    #[test]
    fn steps_forward_and_back_with_wrapping() {
        let mut s = sample(0);
        assert_eq!(s.current, Some((0, 0)));
        assert_eq!(s.step(true, 0), Some((0, 1)));
        assert_eq!(s.step(true, 0), Some((2, 0)));
        assert_eq!(s.step(true, 0), Some((0, 0)));
        assert_eq!(s.step(false, 0), Some((2, 0)));
        assert_eq!(s.step(false, 0), Some((0, 1)));
        assert_eq!(s.position(), Some(2));
    }

    #[test]
    fn steps_from_a_page_without_current_match() {
        let mut s = sample(0);
        s.current = None;
        assert_eq!(s.step(true, 1), Some((2, 0)));
        s.current = None;
        assert_eq!(s.step(false, 1), Some((0, 1)));
    }

    #[test]
    fn no_matches_means_no_step() {
        let mut s = Search::new("x", 2, 0);
        s.record(0, vec![]);
        s.record(1, vec![]);
        assert_eq!(s.step(true, 0), None);
        assert_eq!(s.position(), None);
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;
    use poppler::{Document, SelectionStyle};

    fn sample_pdf(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("makula-search-{}-{name}.pdf", std::process::id()));
        let surface = cairo::PdfSurface::new(300.0, 400.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        cr.set_font_size(14.0);
        cr.move_to(30.0, 50.0);
        cr.show_text("Makula finds makula and MAKULA").unwrap();
        cr.move_to(30.0, 300.0);
        cr.show_text("needle near the bottom").unwrap();
        cr.show_page().unwrap();
        surface.finish();
        path
    }

    fn open(path: &std::path::Path) -> Document {
        let uri = gtk::glib::filename_to_uri(path, None).unwrap();
        Document::from_file(&uri, None).unwrap()
    }

    /// The text under a match rectangle, read back with poppler.
    fn text_under(page: &Page, (x1, y1, x2, y2): Rect) -> String {
        let mut r = poppler::Rectangle::new();
        r.set_x1(x1);
        r.set_y1(y1);
        r.set_x2(x2);
        r.set_y2(y2);
        page.selected_text(SelectionStyle::Glyph, &mut r)
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }

    #[test]
    fn matches_run_across_line_breaks() {
        let path =
            std::env::temp_dir().join(format!("makula-search-{}-lines.pdf", std::process::id()));
        let surface = cairo::PdfSurface::new(300.0, 400.0, &path).unwrap();
        let cr = cairo::Context::new(&surface).unwrap();
        cr.set_font_size(14.0);
        for (i, line) in ["the quick brown", "fox jumps over an exam-", "ple of text"]
            .iter()
            .enumerate()
        {
            cr.move_to(30.0, 50.0 + 20.0 * i as f64);
            cr.show_text(line).unwrap();
        }
        cr.show_page().unwrap();
        surface.finish();
        let doc = open(&path);
        let page = doc.page(0).unwrap();

        let found = find_on_page(&page, "brown fox");
        assert_eq!(found.len(), 1);
        let texts: Vec<String> = found[0]
            .rects
            .iter()
            .map(|&r| text_under(&page, r))
            .collect();
        assert_eq!(texts, ["brown", "fox"]);
        // A rectangle per line, the second below the first.
        assert!(found[0].rects[1].1 > found[0].rects[0].1);

        let found = find_on_page(&page, "example");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rects.len(), 2);

        // Matches on one line stay one rectangle.
        let found = find_on_page(&page, "jumps");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].rects.len(), 1);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn finds_with_smart_case() {
        let path = sample_pdf("case");
        let page = open(&path).page(0).unwrap();
        assert_eq!(find_on_page(&page, "makula").len(), 3);
        assert_eq!(find_on_page(&page, "Makula").len(), 1);
        assert_eq!(find_on_page(&page, "nothing here").len(), 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rectangles_cover_the_matched_text() {
        let path = sample_pdf("rects");
        let page = open(&path).page(0).unwrap();
        let found = find_on_page(&page, "needle");
        assert_eq!(found.len(), 1);
        let rect = found[0].rects[0];
        // Top-left origin: the bottom line is in the lower half of the page.
        assert!(rect.1 > 200.0, "{rect:?}");
        assert_eq!(text_under(&page, rect), "needle");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rectangles_are_right_on_pages_rotated_in_the_file() {
        let path = sample_pdf("rotated");
        let edits = crate::save::Edits {
            rotations: vec![(crate::page::PageRef::own(0), 90)],
            ..Default::default()
        };
        crate::save::save(&path, &edits, None, crate::save::Signatures::Keep).unwrap();
        let page = open(&path).page(0).unwrap();
        let found = find_on_page(&page, "needle");
        assert_eq!(found.len(), 1);
        assert_eq!(text_under(&page, found[0].rects[0]), "needle");
        std::fs::remove_file(path).unwrap();
    }
}
