//! Removing the text under redactions from a page's content, keeping the
//! rest of the page as it was.
//!
//! The page's drawing instructions are replayed to find where each glyph
//! lands. Glyphs that touch a redaction are taken out of the strings that
//! show them, and replaced by the space they took, so the text after them
//! stays where it was. Invisible text (a scan's recognized text) goes the
//! same way.
//!
//! Only text is removed here. If anything else is drawn under a
//! redaction (an image, a drawing more complex than a few lines, a
//! reusable graphic), or the page uses something this does not understand,
//! `redact_text` fails, and the page is flattened instead.

use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use lopdf::content::{Content, Operation};
use lopdf::{Dictionary, Document, Object, ObjectId, StringFormat};

use super::fonts::Font;
use super::overlap;
use crate::save::inherited;

/// Decompressed content larger than this is not edited (the page is
/// flattened).
const MAX_CONTENT: usize = 256 << 20;
/// Paths under a redaction with at most this many straight segments are
/// kept (covered): lines and frames, not drawings or outlined text…
const MAX_SEGMENTS: usize = 4;
/// …and at most this many of them: not a barcode drawn bar by bar.
const MAX_SHAPES: usize = 16;
/// Glyphs a redaction covers less than this, in either direction, stay:
/// lines set tightly touch the lines next to them, well away from their
/// ink. In points, and as a share of the glyph's height (its font's ascent
/// to descent); `check` allows more.
const TOUCH: f64 = 0.25;
const TOUCH_SHARE: f64 = 0.1;
/// An operator no content has, put after the content to tell whether all
/// of it was read.
const END: &str = "makulaEnd";

/// A page's content with the text under redactions removed.
#[derive(Debug)]
pub struct Redacted {
    /// The new content, filled redactions painted on top.
    pub content: Vec<u8>,
    /// The control: the content as it was, but written like the new one
    /// (strings split where glyphs were removed), for `check` to compare
    /// with. Renderers draw a string split in two a little differently.
    pub control: Vec<u8>,
    /// Boxes (user space) of the glyphs removed.
    pub removed: Vec<[f64; 4]>,
    /// Marked content (`MCID`s) that lost text.
    pub marked: BTreeSet<i64>,
}

/// Remove the text of page `id` under `areas` (user space rectangles, each
/// with its fill color). Leaves `doc` as it is.
pub fn redact_text(
    doc: &Document,
    id: ObjectId,
    areas: &[([f64; 4], [f64; 3])],
) -> Result<Redacted, String> {
    remove_text(doc, id, areas, false)
}

/// Remove the invisible text of page `id` (such as an earlier recognition
/// left), keeping everything else. Fails on visible text: that cannot go
/// without the page changing.
pub fn strip_invisible_text(doc: &Document, id: ObjectId) -> Result<Redacted, String> {
    remove_text(doc, id, &[], true)
}

/// Remove the text of page `id` under `areas`, or with `invisible` its
/// invisible text.
fn remove_text(
    doc: &Document,
    id: ObjectId,
    areas: &[([f64; 4], [f64; 3])],
    invisible: bool,
) -> Result<Redacted, String> {
    let content = page_content(doc, id)?;
    let mut input = content;
    input.extend_from_slice(format!("\n{END}\n").as_bytes());
    let mut operations = Content::decode(&input)
        .map_err(|_| "content that cannot be read")?
        .operations;
    // Content that cannot be read is skipped, and an unreadable inline image
    // read as nothing: either would go missing.
    match operations.pop() {
        Some(last) if last.operator == END && last.operands.is_empty() => {}
        _ => return Err("content that cannot be read".into()),
    }
    let resources = inherited(doc, id, "Resources")
        .and_then(|r| doc.dereference(r).ok())
        .and_then(|(_, r)| r.as_dict().ok());
    let mut page = Interpreter {
        doc,
        resources,
        areas: areas.iter().map(|(rect, _)| *rect).collect(),
        invisible,
        fonts: HashMap::new(),
        stack: Vec::new(),
        graphics: Graphics::default(),
        text: IDENTITY,
        line: IDENTITY,
        in_text: false,
        path: Path::default(),
        clipping: false,
        shapes: 0,
        marked: Vec::new(),
        out: Vec::with_capacity(operations.len()),
        control: Vec::with_capacity(operations.len()),
        result: Redacted {
            content: Vec::new(),
            control: Vec::new(),
            removed: Vec::new(),
            marked: BTreeSet::new(),
        },
    };
    for operation in operations {
        page.run(operation)?;
    }

    // Close what the content left open, so the fill is drawn as is.
    let mut closing = String::new();
    for _ in &page.marked {
        closing.push_str("EMC\n");
    }
    if page.in_text {
        closing.push_str("ET\n");
    }
    for _ in &page.stack {
        closing.push_str("Q\n");
    }
    let fill: String = areas
        .iter()
        .map(|([x1, y1, x2, y2], [r, g, b])| {
            format!(
                "{r:.4} {g:.4} {b:.4} rg {x1:.4} {y1:.4} {:.4} {:.4} re f\n",
                x2 - x1,
                y2 - y1
            )
        })
        .collect();
    let finish = |operations: Vec<Operation>| -> Result<Vec<u8>, String> {
        let mut out = b"q\n".to_vec();
        out.extend(Content { operations }.encode().map_err(|e| e.to_string())?);
        out.extend(format!("\n{closing}Q\nq\n{fill}Q\n").as_bytes());
        Ok(out)
    };
    page.result.content = finish(std::mem::take(&mut page.out))?;
    page.result.control = finish(std::mem::take(&mut page.control))?;
    Ok(page.result)
}

/// The decompressed content of page `id`: its streams, joined.
fn page_content(doc: &Document, id: ObjectId) -> Result<Vec<u8>, String> {
    let page = doc.get_dictionary(id).map_err(|e| e.to_string())?;
    let streams = match page.get(b"Contents").map(|c| doc.dereference(c)) {
        Ok(Ok((_, Object::Array(parts)))) => parts.iter().collect(),
        Ok(Ok((_, stream @ Object::Stream(_)))) => vec![stream],
        Ok(Ok((_, Object::Null))) | Err(_) => Vec::new(),
        _ => return Err("bad page content".into()),
    };
    let mut content = Vec::new();
    for stream in streams {
        let stream = doc
            .dereference(stream)
            .ok()
            .and_then(|(_, s)| s.as_stream().ok())
            .ok_or("bad page content")?;
        let data = if stream.filters().is_ok_and(|f| f.is_empty()) {
            stream.content.clone()
        } else {
            stream
                .decompressed_content()
                .map_err(|_| "content that cannot be decompressed")?
        };
        content.extend(data);
        content.push(b'\n');
        if content.len() > MAX_CONTENT {
            return Err("too much content".into());
        }
    }
    Ok(content)
}

/// `[a b c d e f]`: x' = a x + c y + e, y' = b x + d y + f.
type Matrix = [f64; 6];

const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m` first, then `n`.
fn mul(m: Matrix, n: Matrix) -> Matrix {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        m[4] * n[0] + m[5] * n[2] + n[4],
        m[4] * n[1] + m[5] * n[3] + n[5],
    ]
}

fn apply(m: Matrix, (x, y): (f64, f64)) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

fn translate(x: f64, y: f64) -> Matrix {
    [1.0, 0.0, 0.0, 1.0, x, y]
}

/// The bounding box of the rectangle `[x1, y1, x2, y2]` transformed by `m`.
fn transformed(m: Matrix, [x1, y1, x2, y2]: [f64; 4]) -> [f64; 4] {
    let mut bounds = Bounds::default();
    for corner in [(x1, y1), (x2, y1), (x1, y2), (x2, y2)] {
        bounds.add(apply(m, corner));
    }
    bounds.0.unwrap_or_default()
}

/// A growing bounding box.
#[derive(Debug, Default, Clone, Copy)]
struct Bounds(Option<[f64; 4]>);

impl Bounds {
    fn add(&mut self, (x, y): (f64, f64)) {
        self.0 = Some(match self.0 {
            None => [x, y, x, y],
            Some([x1, y1, x2, y2]) => [x1.min(x), y1.min(y), x2.max(x), y2.max(y)],
        });
    }
}

/// The graphics state, as far as text and placement go.
#[derive(Debug, Clone)]
struct Graphics {
    /// Current transformation matrix: user space → device space.
    ctm: Matrix,
    /// The clip, as a bounding box (`None`: the whole page).
    clip: Option<[f64; 4]>,
    char_spacing: f64,
    word_spacing: f64,
    /// Horizontal scaling, 1 = 100 %.
    scaling: f64,
    leading: f64,
    /// The font last set with `Tf`, loaded once and cached here, or why
    /// loading it failed; `None` before the first `Tf`.
    font: Option<Result<Rc<Font>, String>>,
    size: f64,
    rise: f64,
    /// Text rendering mode (`Tr`); 4 and up add the text to the clip.
    mode: i64,
}

impl Default for Graphics {
    fn default() -> Self {
        Self {
            ctm: IDENTITY,
            clip: None,
            char_spacing: 0.0,
            word_spacing: 0.0,
            scaling: 1.0,
            leading: 0.0,
            font: None,
            size: 0.0,
            rise: 0.0,
            mode: 0,
        }
    }
}

/// The path being built.
#[derive(Debug, Default)]
struct Path {
    bounds: Bounds,
    /// Straight segments other than rectangles.
    segments: usize,
    curves: bool,
}

/// A marked-content sequence being read.
#[derive(Debug)]
struct Marked {
    /// Where its `BDC` is in the output.
    at: usize,
    mcid: Option<i64>,
    /// Whether text of it was removed.
    redacted: bool,
}

struct Interpreter<'a> {
    doc: &'a Document,
    resources: Option<&'a Dictionary>,
    /// The redaction rectangles, user space.
    areas: Vec<[f64; 4]>,
    /// Instead of the text under them, remove all invisible text.
    invisible: bool,
    fonts: HashMap<Vec<u8>, Result<Rc<Font>, String>>,
    /// Graphics states saved by `q`, restored by `Q`.
    stack: Vec<Graphics>,
    graphics: Graphics,
    /// The text matrix and the text line matrix.
    text: Matrix,
    line: Matrix,
    in_text: bool,
    path: Path,
    /// A `W` / `W*` waits for the path to end.
    clipping: bool,
    /// Shapes kept under redactions.
    shapes: usize,
    marked: Vec<Marked>,
    /// The content written, and the control: the same with the removed
    /// glyphs kept.
    out: Vec<Operation>,
    control: Vec<Operation>,
    result: Redacted,
}

impl Interpreter<'_> {
    /// Replay one content-stream operation: track graphics/text state, and
    /// rewrite text, path and marked-content operators that touch a
    /// redaction. Unhandled operators are passed through unchanged.
    fn run(&mut self, op: Operation) -> Result<(), String> {
        let n = |i: usize| number(&op.operands, i);
        match op.operator.as_str() {
            "q" => self.stack.push(self.graphics.clone()),
            "Q" => match self.stack.pop() {
                Some(saved) => self.graphics = saved,
                // Unmatched: it would end the state the fill is drawn in.
                None => return Ok(()),
            },
            "cm" => self.graphics.ctm = mul(matrix(&op.operands)?, self.graphics.ctm),
            "gs" => {
                let state = name(&op.operands, 0).and_then(|n| self.resource(b"ExtGState", n));
                if state.is_some_and(|s| s.has(b"Font")) {
                    return Err("a font set by a graphics state".into());
                }
            }

            // Text state.
            "Tc" => self.graphics.char_spacing = n(0)?,
            "Tw" => self.graphics.word_spacing = n(0)?,
            "Tz" => self.graphics.scaling = n(0)? / 100.0,
            "TL" => self.graphics.leading = n(0)?,
            "Ts" => self.graphics.rise = n(0)?,
            "Tr" => self.graphics.mode = n(0)? as i64,
            "Tf" => {
                let font = name(&op.operands, 0).ok_or("a font without a name")?;
                self.graphics.font = Some(self.font(font));
                self.graphics.size = n(1)?;
            }

            // Text positioning.
            "BT" => {
                self.in_text = true;
                self.text = IDENTITY;
                self.line = IDENTITY;
            }
            "ET" => self.in_text = false,
            "Td" => self.next_line(n(0)?, n(1)?),
            "TD" => {
                self.graphics.leading = -n(1)?;
                self.next_line(n(0)?, n(1)?);
            }
            "Tm" => {
                self.line = matrix(&op.operands)?;
                self.text = self.line;
            }
            "T*" => self.next_line(0.0, -self.graphics.leading),

            // Text showing.
            "Tj" | "TJ" => {
                let shown = match op.operands.first() {
                    Some(Object::Array(items)) => items.clone(),
                    Some(string @ Object::String(..)) => vec![string.clone()],
                    _ => return Err("bad text".into()),
                };
                if let Some((kept, control)) = self.show(&shown)? {
                    self.emit(vec![tj(kept)], vec![tj(control)]);
                    return Ok(());
                }
            }
            "'" => {
                self.next_line(0.0, -self.graphics.leading);
                let string = op.operands.first().cloned().ok_or("bad text")?;
                if let Some((kept, control)) = self.show(&[string])? {
                    let next = || Operation::new("T*", vec![]);
                    self.emit(vec![next(), tj(kept)], vec![next(), tj(control)]);
                    return Ok(());
                }
            }
            "\"" => {
                self.graphics.word_spacing = n(0)?;
                self.graphics.char_spacing = n(1)?;
                self.next_line(0.0, -self.graphics.leading);
                let string = op.operands.get(2).cloned().ok_or("bad text")?;
                if let Some((kept, control)) = self.show(&[string])? {
                    let (aw, ac) = (&op.operands[0], &op.operands[1]);
                    let before = || {
                        vec![
                            Operation::new("Tw", vec![aw.clone()]),
                            Operation::new("Tc", vec![ac.clone()]),
                            Operation::new("T*", vec![]),
                        ]
                    };
                    let (mut edited, mut checked) = (before(), before());
                    edited.push(tj(kept));
                    checked.push(tj(control));
                    self.emit(edited, checked);
                    return Ok(());
                }
            }

            // Paths.
            "m" | "l" => {
                let (x, y) = (n(0)?, n(1)?);
                self.path.bounds.add(apply(self.graphics.ctm, (x, y)));
                if op.operator == "l" {
                    self.path.segments += 1;
                }
            }
            "c" | "v" | "y" => {
                self.path.curves = true;
                for i in (0..op.operands.len()).step_by(2) {
                    let point = (n(i)?, n(i + 1)?);
                    self.path.bounds.add(apply(self.graphics.ctm, point));
                }
            }
            "re" => {
                let (x, y, w, h) = (n(0)?, n(1)?, n(2)?, n(3)?);
                let [x1, y1, x2, y2] = transformed(self.graphics.ctm, [x, y, x + w, y + h]);
                self.path.bounds.add((x1, y1));
                self.path.bounds.add((x2, y2));
            }
            "h" => {}
            "W" | "W*" => self.clipping = true,
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                let path = std::mem::take(&mut self.path);
                if path.bounds.0.is_some_and(|b| self.under(b)) {
                    self.shapes += 1;
                    let simple = !path.curves && path.segments <= MAX_SEGMENTS;
                    if !simple || self.shapes > MAX_SHAPES {
                        return Err("a drawing under a redaction".into());
                    }
                }
                self.end_path(path.bounds);
            }
            "n" => {
                let path = std::mem::take(&mut self.path);
                self.end_path(path.bounds);
            }

            // Images and other graphics.
            "Do" => {
                let name = name(&op.operands, 0).ok_or("bad graphic")?;
                if let Some(object) = self.xobject(name) {
                    let bounds = match object.get(b"Subtype").and_then(Object::as_name) {
                        Ok(b"Image") => transformed(self.graphics.ctm, [0.0, 0.0, 1.0, 1.0]),
                        Ok(b"Form") => {
                            let bbox = rect(self.doc, object.get(b"BBox").ok())
                                .ok_or("a graphic without bounds")?;
                            let own = object
                                .get(b"Matrix")
                                .ok()
                                .and_then(|m| m.as_array().ok())
                                .map(|m| matrix(m))
                                .transpose()?
                                .unwrap_or(IDENTITY);
                            transformed(mul(own, self.graphics.ctm), bbox)
                        }
                        _ => [0.0; 4],
                    };
                    if self.under(bounds) {
                        return Err("an image or graphic under a redaction".into());
                    }
                }
            }
            "BI" => {
                if op.operands.is_empty() {
                    return Err("an image that cannot be read".into());
                }
                if self.under(transformed(self.graphics.ctm, [0.0, 0.0, 1.0, 1.0])) {
                    return Err("an image under a redaction".into());
                }
            }
            "sh" => match self.graphics.clip {
                Some(clip) if !self.under(clip) => {}
                _ => return Err("a gradient under a redaction".into()),
            },

            // Marked content.
            "BMC" | "BDC" => {
                let properties = match op.operands.get(1) {
                    Some(Object::Dictionary(d)) => Some(d),
                    Some(Object::Name(n)) => self.resource(b"Properties", n),
                    _ => None,
                };
                let mcid = properties.and_then(|p| p.get(b"MCID").and_then(Object::as_i64).ok());
                self.marked.push(Marked {
                    at: self.out.len(),
                    mcid,
                    redacted: false,
                });
            }
            "EMC" => {
                if let Some(marked) = self.marked.pop()
                    && marked.redacted
                {
                    self.strip_marked_text(marked.at);
                }
            }
            _ => {}
        }
        self.control.push(op.clone());
        self.out.push(op);
        Ok(())
    }

    fn next_line(&mut self, x: f64, y: f64) {
        self.line = mul(translate(x, y), self.line);
        self.text = self.line;
    }

    /// Apply a pending clip (`W`/`W*`) now that the path painting it ended.
    fn end_path(&mut self, bounds: Bounds) {
        if std::mem::take(&mut self.clipping) {
            let clip = bounds.0.unwrap_or_default();
            self.graphics.clip = Some(match self.graphics.clip {
                None => clip,
                Some(c) => [
                    c[0].max(clip[0]),
                    c[1].max(clip[1]),
                    c[2].min(clip[2]),
                    c[3].min(clip[3]),
                ],
            });
        }
    }

    /// Whether `bounds` (user space) touches a redaction.
    fn under(&self, bounds: [f64; 4]) -> bool {
        self.areas.iter().any(|&area| overlap(area, bounds))
    }

    /// Whether a redaction covers enough of the glyph with box `bounds`
    /// (user space) to take it.
    fn covers(&self, bounds: [f64; 4]) -> bool {
        let height = (bounds[3] - bounds[1]).max(bounds[2] - bounds[0]);
        let enough = TOUCH.max(TOUCH_SHARE * height);
        self.areas.iter().any(|a| {
            let across = a[2].min(bounds[2]) - a[0].max(bounds[0]);
            let up = a[3].min(bounds[3]) - a[1].max(bounds[1]);
            across > enough && up > enough
        })
    }

    /// Show `items` (strings and adjustments, as in `TJ`). If glyphs were
    /// removed, returns what to show instead, and for the control the same
    /// with the removed glyphs kept, as strings of their own.
    fn show(&mut self, items: &[Object]) -> Result<Option<Rewritten>, String> {
        let font = match &self.graphics.font {
            Some(Ok(font)) => font.clone(),
            Some(Err(e)) => return Err(e.clone()),
            None => return Err("text without a font".into()),
        };
        let g = &self.graphics;
        let (size, scaling) = (g.size, g.scaling);
        // Glyph space (thousandths of the size) → user space.
        let glyph = [
            size * scaling / 1000.0,
            0.0,
            0.0,
            size / 1000.0,
            0.0,
            g.rise,
        ];
        let mut kept = Shown::default();
        let mut control = Shown::default();
        let mut removed = false;
        for item in items {
            match item {
                Object::String(bytes, format) => {
                    for code in font.codes(bytes)? {
                        let code_bytes = &bytes[code.start..code.start + code.len];
                        let width = font.width(code.code)?;
                        let space = code.len == 1 && code.code == 32;
                        let g = &self.graphics;
                        let advance = (width * size / 1000.0
                            + g.char_spacing
                            + if space { g.word_spacing } else { 0.0 })
                            * scaling;
                        // Zero-width glyphs (accents) still cover something.
                        let (x1, x2) = if width.abs() < 1.0 {
                            (-250.0, 250.0)
                        } else {
                            (0.0, width)
                        };
                        let place = mul(glyph, mul(self.text, g.ctm));
                        let bounds = transformed(place, [x1, font.descent, x2, font.ascent]);
                        let covered = if self.invisible {
                            // Mode 3 only: 7 clips as well.
                            if g.mode != 3 {
                                return Err("visible text".into());
                            }
                            true
                        } else {
                            self.covers(bounds)
                        };
                        if covered {
                            if g.mode >= 4 {
                                return Err("text that clips under a redaction".into());
                            }
                            if size * scaling == 0.0 {
                                return Err("text of no size under a redaction".into());
                            }
                            removed = true;
                            // Where its ink may be: glyphs reach beyond
                            // their ascent and descent.
                            let ink = match font.ink {
                                Some([ix1, iy1, ix2, iy2]) => [
                                    x1.min(ix1.max(-1000.0)),
                                    font.descent.min(iy1),
                                    x2.max(ix2.min(x2 + 1000.0)),
                                    font.ascent.max(iy2),
                                ],
                                None => [x1, font.descent, x2, font.ascent],
                            };
                            self.result.removed.push(transformed(place, ink));
                            kept.shift(-advance * 1000.0 / (size * scaling));
                        } else {
                            kept.glyph(code_bytes, *format, false);
                        }
                        control.glyph(code_bytes, *format, covered);
                        self.text = mul(translate(advance, 0.0), self.text);
                    }
                }
                Object::Integer(_) | Object::Real(_) => {
                    let adjustment = number(std::slice::from_ref(item), 0)?;
                    kept.shift(adjustment);
                    control.shift(adjustment);
                    let advance = -adjustment / 1000.0 * size * scaling;
                    self.text = mul(translate(advance, 0.0), self.text);
                }
                _ => return Err("bad text".into()),
            }
        }
        if !removed {
            return Ok(None);
        }
        for marked in &mut self.marked {
            marked.redacted = true;
            self.result.marked.extend(marked.mcid);
        }
        Ok(Some((kept.finish(), control.finish())))
    }

    /// Write `edited` in place of the operation read, and `control` in the
    /// control.
    fn emit(&mut self, edited: Vec<Operation>, control: Vec<Operation>) {
        debug_assert_eq!(edited.len(), control.len());
        self.out.extend(edited);
        self.control.extend(control);
    }

    /// Drop the alternative, actual and expanded text of the marked
    /// content that starts at `out[at]`: it could repeat what was removed.
    fn strip_marked_text(&mut self, at: usize) {
        let properties = match self.out[at].operands.get(1) {
            Some(Object::Dictionary(d)) => Some(d.clone()),
            Some(Object::Name(n)) => self.resource(b"Properties", n).cloned(),
            _ => None,
        };
        let Some(mut properties) = properties else {
            return;
        };
        let keys: [&[u8]; 3] = [b"ActualText", b"Alt", b"E"];
        if keys.iter().any(|k| properties.has(k)) {
            for key in keys {
                properties.remove(key);
            }
            // Written out in place: named properties may be shared.
            self.out[at].operands[1] = Object::Dictionary(properties.clone());
            self.control[at].operands[1] = Object::Dictionary(properties);
        }
    }

    fn font(&mut self, name: &[u8]) -> Result<Rc<Font>, String> {
        if let Some(font) = self.fonts.get(name) {
            return font.clone();
        }
        let font = self
            .resource(b"Font", name)
            .ok_or_else(|| "a font that is missing".to_owned())
            .and_then(|font| Font::load(self.doc, font))
            .map(Rc::new);
        self.fonts.insert(name.to_vec(), font.clone());
        font
    }

    fn resource(&self, kind: &[u8], name: &[u8]) -> Option<&Dictionary> {
        let doc = self.doc;
        let group = doc.dereference(self.resources?.get(kind).ok()?).ok()?.1;
        let object = doc
            .dereference(group.as_dict().ok()?.get(name).ok()?)
            .ok()?
            .1;
        match object {
            Object::Dictionary(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    fn xobject(&self, name: &[u8]) -> Option<&Dictionary> {
        self.resource(b"XObject", name)
    }
}

/// What text shows instead, and in the control.
type Rewritten = (Vec<Object>, Vec<Object>);

/// Text shown, built a glyph at a time: strings, and the shifts between
/// them, as in `TJ`.
#[derive(Default)]
struct Shown {
    items: Vec<Object>,
    string: Vec<u8>,
    format: Option<StringFormat>,
    /// Whether `string` holds removed glyphs (in the control).
    removed: bool,
    /// A shift not yet written, in thousandths of the size.
    shift: f64,
}

impl Shown {
    /// Add a glyph; one `removed` (in the control) starts a string of its
    /// own, as does one after it.
    fn glyph(&mut self, bytes: &[u8], format: StringFormat, removed: bool) {
        if self.shift != 0.0 || (removed != self.removed && !self.string.is_empty()) {
            self.flush();
        }
        self.removed = removed;
        self.format = Some(format);
        self.string.extend_from_slice(bytes);
    }

    fn shift(&mut self, by: f64) {
        if !self.string.is_empty() {
            self.flush();
        }
        self.shift += by;
    }

    fn flush(&mut self) {
        if !self.string.is_empty() {
            let format = self.format.unwrap_or(StringFormat::Literal);
            self.items
                .push(Object::String(std::mem::take(&mut self.string), format));
        }
        if self.shift != 0.0 {
            self.items
                .push(Object::Real(std::mem::take(&mut self.shift)));
        }
    }

    fn finish(mut self) -> Vec<Object> {
        self.flush();
        self.items
    }
}

fn tj(items: Vec<Object>) -> Operation {
    Operation::new("TJ", vec![Object::Array(items)])
}

fn number(operands: &[Object], i: usize) -> Result<f64, String> {
    match operands.get(i) {
        Some(Object::Integer(n)) => Ok(*n as f64),
        Some(Object::Real(n)) => Ok(*n),
        _ => Err("a bad number".into()),
    }
}

fn name(operands: &[Object], i: usize) -> Option<&[u8]> {
    operands.get(i).and_then(|o| o.as_name().ok())
}

fn matrix(operands: &[Object]) -> Result<Matrix, String> {
    let mut m = [0.0; 6];
    if operands.len() != 6 {
        return Err("a bad matrix".into());
    }
    for (i, value) in m.iter_mut().enumerate() {
        *value = number(operands, i)?;
    }
    Ok(m)
}

fn rect(doc: &Document, object: Option<&Object>) -> Option<[f64; 4]> {
    let array = doc.dereference(object?).ok()?.1.as_array().ok()?;
    let mut r = [0.0; 4];
    if array.len() != 4 {
        return None;
    }
    for (i, value) in r.iter_mut().enumerate() {
        *value = number(array, i).ok()?;
    }
    Some([
        r[0].min(r[2]),
        r[1].min(r[3]),
        r[0].max(r[2]),
        r[1].max(r[3]),
    ])
}
