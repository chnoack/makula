//! Redacting words found by search in real-world PDFs, to spot-check what
//! the synthetic cases in `in_place_tests.rs` can't: unusual fonts,
//! encodings and layouts in the wild, and whether they are removed in
//! place or force a fallback to flattening. Not run by default:
//!
//! MAKULA_REDACT_FILES=a.pdf:b.pdf cargo test corpus -- --ignored --nocapture
//!
//! With MAKULA_REDACT_DUMP=prefix, the pages edited are written to
//! prefix-pN.pdf.

use gtk::glib;
use lopdf::Document;

use super::{Redaction, redact_in_place, verify};
use crate::search::find_on_page;

/// Pages tried per file.
const PAGES: usize = 4;

#[test]
#[ignore]
fn corpus() {
    let Ok(files) = std::env::var("MAKULA_REDACT_FILES") else {
        return;
    };
    for path in files.split(':') {
        let name = std::path::Path::new(path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy();
        // Files that cannot be read, or not by both, are reported, not
        // tried: redaction needs poppler and lopdf to read them.
        let Ok(bytes) = std::fs::read(path) else {
            println!("{name}: cannot be read");
            continue;
        };
        let Ok(original) = poppler::Document::from_bytes(&glib::Bytes::from(&bytes[..]), None)
        else {
            println!("{name}: poppler cannot open it");
            continue;
        };
        if Document::load_mem(&bytes).is_err() {
            println!("{name}: lopdf cannot open it");
            continue;
        }
        for index in 0..original.n_pages().min(PAGES as i32) {
            let page = original.page(index).unwrap();
            let report = redact_words(&bytes, &page, index);
            println!("{name} p{}: {report}", index + 1);
        }
    }
}

/// Pick a few words found on `page`, redact them, and report whether the
/// result was edited in place or flattened, and whether it passed `verify`.
fn redact_words(bytes: &[u8], page: &poppler::Page, index: i32) -> String {
    let text = page.text().map(|t| t.to_string()).unwrap_or_default();
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|w| w.len() >= 5 && w.chars().all(char::is_alphabetic))
        .collect();
    if words.is_empty() {
        return "no words".into();
    }
    let chosen: Vec<&str> = [0, words.len() / 2, words.len() - 1]
        .iter()
        .map(|&i| words[i])
        .collect();
    let mut redactions = Vec::new();
    for word in &chosen {
        if let Some(found) = find_on_page(page, word).first() {
            let (x1, y1, x2, y2) = found.rects[0];
            redactions.push(Redaction {
                rect: [x1 - 0.5, y1 - 0.5, x2 + 0.5, y2 + 0.5],
                fill: [1.0; 3],
            });
        }
    }
    let mut doc = Document::load_mem(bytes).unwrap();
    let id = doc.get_pages()[&(index as u32 + 1)];
    let in_place = match redact_in_place(&mut doc, id, page.size(), &redactions) {
        Ok(in_place) => in_place,
        Err(e) => return format!("flattened: {e}"),
    };
    let mut out = Vec::new();
    doc.save_to(&mut out).unwrap();
    if let Ok(dump) = std::env::var("MAKULA_REDACT_DUMP") {
        std::fs::write(format!("{dump}-p{}.pdf", index + 1), &out).unwrap();
    }
    let edited = poppler::Document::from_bytes(&glib::Bytes::from_owned(out), None).unwrap();
    let edited = edited.page(index).unwrap();
    let mut control = Vec::new();
    super::in_place_tests::with_content(&doc, id, &in_place.control)
        .save_to(&mut control)
        .unwrap();
    let control = poppler::Document::from_bytes(&glib::Bytes::from_owned(control), None).unwrap();
    let control = control.page(index).unwrap();
    if let Err(e) = verify(&edited, &control, page, &redactions, &in_place.removed) {
        return format!("check failed: {e} ({chosen:?})");
    }
    let letters = |t: &str| t.chars().filter(|c| !c.is_whitespace()).count();
    let after = edited.text().map(|t| t.to_string()).unwrap_or_default();
    let lost = letters(&text) - letters(&after);
    let expected: usize = chosen.iter().map(|w| w.chars().count()).sum();
    let mut gone: Vec<&str> = text.split_whitespace().collect();
    for word in after.split_whitespace() {
        if let Some(i) = gone.iter().position(|w| *w == word) {
            gone.remove(i);
        }
    }
    format!("in place, {lost} letters gone for {expected}: {chosen:?} → {gone:?}")
}
