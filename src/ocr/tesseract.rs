//! Running the `tesseract` program: which languages it knows, and the
//! words it finds in page images.

use std::io::Write;
use std::process::{Command, Stdio};

use super::{Line, Word};

/// The program run.
const PROGRAM: &str = "tesseract";

/// The languages Tesseract has data for, by its names (`deu`, `eng`, …),
/// without `osd` (script detection, no language). Fails if Tesseract is not
/// installed.
pub fn languages() -> Result<Vec<String>, String> {
    let output = Command::new(PROGRAM)
        .arg("--list-langs")
        .output()
        .map_err(|_| "Tesseract is not installed".to_owned())?;
    if !output.status.success() {
        return Err("Tesseract cannot list its languages".into());
    }
    Ok(parse_languages(&String::from_utf8_lossy(&output.stdout)))
}

fn parse_languages(listing: &str) -> Vec<String> {
    listing
        .lines()
        // The first line says where the data is.
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "osd")
        .map(str::to_owned)
        .collect()
}

/// Recognize `images` (PNG at `dpi`), several at once, each by a Tesseract
/// of its own on one thread: the lines found in each, in pixels.
pub fn recognize_all(
    images: &[Vec<u8>],
    languages: &[String],
    dpi: f64,
) -> Result<Vec<Vec<Line>>, String> {
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(images.len().max(1));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut results: Vec<Option<Result<Vec<Line>, String>>> =
        (0..images.len()).map(|_| None).collect();
    let slots = std::sync::Mutex::new(&mut results);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(image) = images.get(i) else {
                        break;
                    };
                    let found = recognize(image, languages, dpi);
                    let failed = found.is_err();
                    if let Ok(mut slots) = slots.lock() {
                        slots[i] = Some(found);
                    }
                    if failed {
                        // No more pages for this one: the error ends it all.
                        next.store(images.len(), std::sync::atomic::Ordering::Relaxed);
                    }
                }
            });
        }
    });
    results
        .into_iter()
        .map(|r| r.unwrap_or_else(|| Err("Recognition stopped".into())))
        .collect()
}

/// Recognize `image` (a PNG at `dpi`) in `languages`: the lines found, in
/// pixels.
pub fn recognize(image: &[u8], languages: &[String], dpi: f64) -> Result<Vec<Line>, String> {
    let mut child = Command::new(PROGRAM)
        .args(["stdin", "stdout", "-l", &languages.join("+"), "--dpi"])
        .arg(format!("{}", dpi.round()))
        .arg("tsv")
        // One thread each: pages run side by side instead.
        .env("OMP_THREAD_LIMIT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "Tesseract is not installed".to_owned())?;
    // Written on a thread of its own, so a full output pipe cannot block it.
    let mut stdin = child.stdin.take().ok_or("Tesseract has no input")?;
    let output = std::thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(image));
        let output = child.wait_with_output();
        let _ = writer.join();
        output
    })
    .map_err(|e| e.to_string())?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        let message = message
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("it failed");
        return Err(format!("Tesseract: {message}"));
    }
    Ok(parse_tsv(&String::from_utf8_lossy(&output.stdout)))
}

/// The lines of words in Tesseract's TSV output: a row per page, block,
/// paragraph, line and word (level 1 to 5), with its box; words have their
/// confidence and text.
pub fn parse_tsv(tsv: &str) -> Vec<Line> {
    let mut lines: Vec<Line> = Vec::new();
    // The line words belong to: (block, paragraph, line).
    let mut current = None;
    for row in tsv.lines().skip(1) {
        let fields: Vec<&str> = row.split('\t').collect();
        if fields.len() < 12 {
            continue;
        }
        let number = |i: usize| fields[i].trim().parse::<f64>().ok();
        let (Some(level), Some(left), Some(top), Some(width), Some(height)) =
            (number(0), number(6), number(7), number(8), number(9))
        else {
            continue;
        };
        let rect = [left, top, left + width, top + height];
        let key = (fields[2], fields[3], fields[4]);
        match level as u8 {
            4 => {
                lines.push(Line {
                    rect,
                    words: Vec::new(),
                });
                current = Some(key);
            }
            5 => {
                let text = fields[11..].join("\t");
                let text = text.trim();
                let confidence = number(10).unwrap_or(-1.0);
                if text.is_empty() || confidence < 0.0 || current != Some(key) {
                    continue;
                }
                if let Some(line) = lines.last_mut() {
                    line.words.push(Word {
                        text: text.to_owned(),
                        rect,
                    });
                }
            }
            _ => {}
        }
    }
    lines.retain(|l| !l.words.is_empty());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Tesseract 5.5 wrote for two lines of German and English.
    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t900\t200\t-1\t
2\t1\t1\t0\t0\t0\t42\t42\t382\t39\t-1\t
3\t1\t1\t1\t0\t0\t42\t42\t382\t39\t-1\t
4\t1\t1\t1\t1\t0\t42\t42\t382\t39\t-1\t
5\t1\t1\t1\t1\t1\t42\t49\t117\t32\t92.736694\tGröße
5\t1\t1\t1\t1\t2\t174\t49\t55\t32\t92.892311\tfür
5\t1\t1\t1\t1\t3\t246\t42\t178\t39\t89.964684\tÜbermaß
2\t1\t2\t0\t0\t0\t43\t119\t340\t32\t-1\t
3\t1\t2\t1\t0\t0\t43\t119\t340\t32\t-1\t
4\t1\t2\t1\t1\t0\t43\t119\t340\t32\t-1\t
5\t1\t2\t1\t1\t1\t43\t119\t141\t32\t90.798805\tSecond
5\t1\t2\t1\t1\t2\t204\t119\t66\t32\t-1\t
5\t1\t2\t1\t1\t3\t288\t119\t95\t32\t90.251938\there.
4\t1\t3\t1\t1\t0\t43\t160\t340\t32\t-1\t
";

    #[test]
    fn words_by_line() {
        let lines = parse_tsv(TSV);
        assert_eq!(lines.len(), 2, "the line without words is dropped");
        let words: Vec<&str> = lines[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["Größe", "für", "Übermaß"]);
        assert_eq!(lines[0].rect, [42.0, 42.0, 424.0, 81.0]);
        assert_eq!(lines[0].words[0].rect, [42.0, 49.0, 159.0, 81.0]);
        // A blank, unrecognized word is left out.
        let words: Vec<&str> = lines[1].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(words, ["Second", "here."]);
    }

    #[test]
    fn languages_without_script_detection() {
        let listing = "List of available languages in \"/usr/share/tessdata/\" (4):\ndeu\ndeu_frak\neng\nosd\n";
        assert_eq!(parse_languages(listing), ["deu", "deu_frak", "eng"]);
    }
}
