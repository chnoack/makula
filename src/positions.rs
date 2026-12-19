//! Where each file was left: page, zoom and scroll position, so it opens
//! there again. Kept in `$XDG_STATE_HOME/makula/positions`, one file per
//! line, the most recent first:
//!
//! ```text
//! <page>\t<zoom>\t<x>\t<y>\t<path>
//! ```
//!
//! `page` counts the file's own pages from 0, `zoom` is `fit`, `width` or
//! a scale, and `x`, `y` are the scroll offsets in page points.

use std::path::{Path, PathBuf};

use gtk::glib;

use crate::layout::{Zoom, clamp_scale};

/// How many files are remembered, at most.
const MAX_FILES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub page: i32,
    pub zoom: Zoom,
    /// Scroll offsets in page points.
    pub pan: (f64, f64),
}

fn zoom_text(zoom: Zoom) -> String {
    match zoom {
        Zoom::Fit => "fit".into(),
        Zoom::FitWidth => "width".into(),
        Zoom::Scale(scale) => format!("{scale}"),
    }
}

fn parse_zoom(text: &str) -> Option<Zoom> {
    match text {
        "fit" => Some(Zoom::Fit),
        "width" => Some(Zoom::FitWidth),
        _ => text
            .parse::<f64>()
            .ok()
            .filter(|s| s.is_finite())
            .map(|s| Zoom::Scale(clamp_scale(s))),
    }
}

fn offset(text: &str) -> Option<f64> {
    text.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.max(0.0))
}

/// The entries of `text`; lines that do not parse are left out.
fn parse(text: &str) -> Vec<(String, Position)> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(5, '\t');
            let page = parts.next()?.parse::<i32>().ok().filter(|&p| p >= 0)?;
            let zoom = parse_zoom(parts.next()?)?;
            let pan = (offset(parts.next()?)?, offset(parts.next()?)?);
            let path = parts.next().filter(|p| !p.is_empty())?;
            Some((path.to_owned(), Position { page, zoom, pan }))
        })
        .collect()
}

fn format(entries: &[(String, Position)]) -> String {
    entries
        .iter()
        .map(|(path, p)| {
            format!(
                "{}\t{}\t{}\t{}\t{path}\n",
                p.page,
                zoom_text(p.zoom),
                p.pan.0,
                p.pan.1
            )
        })
        .collect()
}

/// `entries` with `position` for `path` first, and at most `MAX_FILES`.
fn remember(
    mut entries: Vec<(String, Position)>,
    path: &str,
    position: Position,
) -> Vec<(String, Position)> {
    entries.retain(|(p, _)| p != path);
    entries.insert(0, (path.to_owned(), position));
    entries.truncate(MAX_FILES);
    entries
}

/// The name a file is remembered by: its full path, links resolved. None
/// for paths with a line break, which the list cannot hold.
fn key(file: &Path) -> Option<String> {
    let path = file.canonicalize().ok()?;
    let path = path.to_str()?;
    (!path.contains(['\n', '\r'])).then(|| path.to_owned())
}

/// `$XDG_STATE_HOME/makula/positions`, by default under `~/.local/state`.
fn store_path() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| glib::home_dir().join(".local").join("state"))
        .join("makula")
        .join("positions")
}

fn read(store: &Path) -> Vec<(String, Position)> {
    std::fs::read_to_string(store)
        .map(|text| parse(&text))
        .unwrap_or_default()
}

/// Where `file` was left, if it was.
pub fn recall(file: &Path) -> Option<Position> {
    recall_in(&store_path(), file)
}

/// Remember where `file` was left. Failing to is not worth a word to the
/// reader, so errors are only logged.
pub fn store(file: &Path, position: Position) {
    if let Err(message) = store_in(&store_path(), file, position) {
        glib::g_warning!("makula", "Could not remember the position: {message}");
    }
}

fn recall_in(store: &Path, file: &Path) -> Option<Position> {
    let key = key(file)?;
    read(store)
        .into_iter()
        .find(|(p, _)| *p == key)
        .map(|(_, p)| p)
}

fn store_in(store: &Path, file: &Path, position: Position) -> Result<(), String> {
    let Some(key) = key(file) else {
        return Ok(());
    };
    let entries = read(store);
    if entries
        .first()
        .is_some_and(|(p, pos)| *p == key && *pos == position)
    {
        return Ok(());
    }
    let entries = remember(entries, &key, position);
    if let Some(folder) = store.parent() {
        std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    }
    crate::save::write_atomically(store, format(&entries).as_bytes(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(page: i32, zoom: Zoom, pan: (f64, f64)) -> Position {
        Position { page, zoom, pan }
    }

    #[test]
    fn entries_survive_writing_and_reading() {
        let entries = vec![
            ("/a/one.pdf".to_owned(), at(3, Zoom::Fit, (0.0, 0.0))),
            (
                "/b/two words\tand tab.pdf".to_owned(),
                at(0, Zoom::FitWidth, (0.0, 120.5)),
            ),
            (
                "/c/three.pdf".to_owned(),
                at(7, Zoom::Scale(1.5), (40.0, 300.25)),
            ),
        ];
        assert_eq!(parse(&format(&entries)), entries);
    }

    #[test]
    fn broken_lines_are_left_out() {
        let text = "x\tfit\t0\t0\t/a.pdf\n\
                    -1\tfit\t0\t0\t/b.pdf\n\
                    1\tbig\t0\t0\t/c.pdf\n\
                    1\tfit\tNaN\t0\t/d.pdf\n\
                    1\tfit\t0\t0\t\n\
                    1\tfit\t0\n\
                    2\t100\t-5\t10\t/ok.pdf\n";
        // The scale is kept within limits, offsets are not negative.
        assert_eq!(
            parse(text),
            vec![(
                "/ok.pdf".to_owned(),
                at(2, Zoom::Scale(crate::layout::MAX_SCALE), (0.0, 10.0))
            )]
        );
    }

    #[test]
    fn the_latest_comes_first_and_the_list_is_capped() {
        let mut entries = Vec::new();
        for i in 0..MAX_FILES + 5 {
            entries = remember(
                entries,
                &format!("/f{i}.pdf"),
                at(i as i32, Zoom::Fit, (0.0, 0.0)),
            );
        }
        assert_eq!(entries.len(), MAX_FILES);
        assert_eq!(entries[0].0, format!("/f{}.pdf", MAX_FILES + 4));
        let entries = remember(entries, "/f100.pdf", at(1, Zoom::Fit, (0.0, 0.0)));
        assert_eq!(entries.len(), MAX_FILES);
        assert_eq!(
            entries[0],
            ("/f100.pdf".to_owned(), at(1, Zoom::Fit, (0.0, 0.0)))
        );
        assert_eq!(entries.iter().filter(|(p, _)| p == "/f100.pdf").count(), 1);
    }

    #[test]
    fn files_are_recalled_by_their_real_path() {
        let dir = std::env::temp_dir().join(format!("makula-positions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.pdf");
        std::fs::write(&file, b"").unwrap();
        let store = dir.join("state").join("positions");
        let position = at(4, Zoom::Scale(2.0), (10.0, 20.0));

        assert_eq!(recall_in(&store, &file), None);
        store_in(&store, &file, position).unwrap();
        assert_eq!(recall_in(&store, &file), Some(position));
        // The same file by another name.
        assert_eq!(
            recall_in(&store, &dir.join(".").join("doc.pdf")),
            Some(position)
        );
        // A file that is gone is not recalled.
        assert_eq!(recall_in(&store, &dir.join("other.pdf")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
