//! What removing text needs to know of a font: how its strings split into
//! character codes, how far each code advances, and how tall glyphs are.
//!
//! Supported: simple fonts (Type 1, TrueType) with widths, or one of the
//! standard fonts without; composite fonts with the Identity-H encoding.
//! Type 3 fonts, other encodings of composite fonts and vertical writing
//! are not: a page that uses them under a redaction is flattened.

use std::collections::HashMap;

use lopdf::{Dictionary, Document, Object};

use super::core_fonts::{self, Metrics};

/// Ascent and descent when a font states neither (poppler's defaults).
const ASCENT: f64 = 950.0;
const DESCENT: f64 = -350.0;

/// A font loaded far enough to split its strings into character codes and
/// know each one's advance and vertical extent.
#[derive(Debug)]
pub struct Font {
    /// Two bytes per code (composite fonts), else one.
    two_bytes: bool,
    widths: Widths,
    /// Ascent and descent, in thousandths of the font size.
    pub ascent: f64,
    pub descent: f64,
    /// The box every glyph's ink fits in (the font's bounding box), in
    /// thousandths of the font size, if the font states it.
    pub ink: Option<[f64; 4]>,
}

#[derive(Debug)]
enum Widths {
    /// By code; `None` for a code whose width is unknown.
    Simple(Box<[Option<f64>; 256]>),
    /// By CID, with a default.
    Composite {
        widths: HashMap<u32, f64>,
        default: f64,
    },
}

/// One character code decoded from a shown string, located within it so the
/// bytes it came from can be spliced out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Code {
    pub code: u32,
    /// Where it is in the string, and how long.
    pub start: usize,
    pub len: usize,
}

impl Font {
    /// The font `font` (a font dictionary) of `doc`.
    pub fn load(doc: &Document, font: &Dictionary) -> Result<Self, String> {
        match font.get(b"Subtype").and_then(Object::as_name) {
            Ok(b"Type1" | b"MMType1" | b"TrueType") => simple(doc, font),
            Ok(b"Type0") => composite(doc, font),
            Ok(other) => Err(format!("{} fonts", String::from_utf8_lossy(other))),
            Err(_) => Err("a font of no type".into()),
        }
    }

    /// The character codes of `bytes`.
    pub fn codes(&self, bytes: &[u8]) -> Result<Vec<Code>, String> {
        if !self.two_bytes {
            return Ok(bytes
                .iter()
                .enumerate()
                .map(|(start, &b)| Code {
                    code: u32::from(b),
                    start,
                    len: 1,
                })
                .collect());
        }
        if !bytes.len().is_multiple_of(2) {
            return Err("a string cut in the middle of a character".into());
        }
        Ok(bytes
            .as_chunks::<2>()
            .0
            .iter()
            .enumerate()
            .map(|(i, pair)| Code {
                code: u32::from(pair[0]) << 8 | u32::from(pair[1]),
                start: 2 * i,
                len: 2,
            })
            .collect())
    }

    /// How far `code` advances, in thousandths of the font size.
    pub fn width(&self, code: u32) -> Result<f64, String> {
        match &self.widths {
            Widths::Simple(widths) => widths
                .get(code as usize)
                .copied()
                .flatten()
                .ok_or_else(|| format!("no width for character {code}")),
            Widths::Composite { widths, default } => {
                Ok(widths.get(&code).copied().unwrap_or(*default))
            }
        }
    }
}

/// Build the `Font` for a simple (Type1/TrueType) font: widths by code, from
/// the font's own `Widths` array, the matching standard font's metrics, or
/// both where the font states widths only for some codes.
fn simple(doc: &Document, font: &Dictionary) -> Result<Font, String> {
    let descriptor = dict(doc, font.get(b"FontDescriptor").ok());
    let core = core_metrics(font);
    let mut widths: Box<[Option<f64>; 256]> = Box::new([None; 256]);
    // The standard fonts' own widths, for codes the font does not state.
    if let Some(core) = core {
        let names = encoding(doc, font);
        for (width, name) in widths.iter_mut().zip(names.iter()) {
            *width = name.and_then(|name| {
                let found = core.widths.binary_search_by(|(n, _)| (*n).cmp(name)).ok()?;
                Some(f64::from(core.widths[found].1))
            });
        }
    }
    if let Some(stated) = array(doc, font.get(b"Widths").ok()) {
        let first = number(doc, font.get(b"FirstChar").ok()).unwrap_or(0.0) as usize;
        let missing = descriptor
            .and_then(|d| number(doc, d.get(b"MissingWidth").ok()))
            .unwrap_or(0.0);
        if core.is_none() {
            widths.fill(Some(missing));
        }
        for (i, width) in stated.iter().enumerate() {
            if let Some(slot) = widths.get_mut(first + i) {
                *slot = Some(number(doc, Some(width)).ok_or("a width that is no number")?);
            }
        }
    } else if core.is_none() {
        return Err("a font without widths".into());
    }
    let (ascent, descent) = heights(doc, descriptor, core);
    Ok(Font {
        two_bytes: false,
        widths: Widths::Simple(widths),
        ascent,
        descent,
        ink: ink(doc, descriptor),
    })
}

/// Build the `Font` for an Identity-H composite font: widths by CID, read
/// from the descendant font's `W` array (and its default `DW`).
fn composite(doc: &Document, font: &Dictionary) -> Result<Font, String> {
    match font.get(b"Encoding").and_then(Object::as_name) {
        Ok(b"Identity-H") => {}
        Ok(b"Identity-V") => return Err("vertical writing".into()),
        _ => return Err("a composite font with its own encoding".into()),
    }
    let descendant = array(doc, font.get(b"DescendantFonts").ok())
        .and_then(|fonts| dict(doc, fonts.first()))
        .ok_or("a composite font without its font")?;
    let default = number(doc, descendant.get(b"DW").ok()).unwrap_or(1000.0);
    let mut widths = HashMap::new();
    let w = array(doc, descendant.get(b"W").ok()).map_or(&[][..], Vec::as_slice);
    let mut i = 0;
    // [c [w1 w2 …]] or [c_first c_last w], repeated.
    while i < w.len() {
        let first = number(doc, w.get(i)).ok_or("bad widths")? as u32;
        if let Some(list) = array(doc, w.get(i + 1)) {
            for (j, width) in list.iter().enumerate() {
                let width = number(doc, Some(width)).ok_or("bad widths")?;
                widths.insert(first + j as u32, width);
            }
            i += 2;
        } else {
            let last = number(doc, w.get(i + 1)).ok_or("bad widths")? as u32;
            let width = number(doc, w.get(i + 2)).ok_or("bad widths")?;
            if last < first || last - first > 0x10000 {
                return Err("bad widths".into());
            }
            for cid in first..=last {
                widths.insert(cid, width);
            }
            i += 3;
        }
    }
    let descriptor = dict(doc, descendant.get(b"FontDescriptor").ok());
    let (ascent, descent) = heights(doc, descriptor, None);
    Ok(Font {
        two_bytes: true,
        widths: Widths::Composite { widths, default },
        ascent,
        descent,
        ink: ink(doc, descriptor),
    })
}

/// Ascent and descent from the font descriptor, else of the standard font,
/// else the defaults.
fn heights(doc: &Document, descriptor: Option<&Dictionary>, core: Option<&Metrics>) -> (f64, f64) {
    let stated = |key: &[u8]| descriptor.and_then(|d| number(doc, d.get(key).ok()));
    let ascent = stated(b"Ascent")
        .filter(|a| *a > 0.0 && *a < 3000.0)
        .or(core.map(|c| f64::from(c.ascender)))
        .unwrap_or(ASCENT);
    let descent = stated(b"Descent")
        .filter(|d| *d < 0.0 && *d > -3000.0)
        .or(core.map(|c| f64::from(c.descender)))
        .unwrap_or(DESCENT);
    (ascent, descent)
}

/// The font bounding box of `descriptor`, if sensible.
fn ink(doc: &Document, descriptor: Option<&Dictionary>) -> Option<[f64; 4]> {
    let bbox = array(doc, descriptor?.get(b"FontBBox").ok())?;
    let mut b = [0.0; 4];
    for (value, item) in b.iter_mut().zip(bbox) {
        *value = number(doc, Some(item))?;
    }
    let b = [
        b[0].min(b[2]),
        b[1].min(b[3]),
        b[0].max(b[2]),
        b[1].max(b[3]),
    ];
    (b[2] - b[0] < 10_000.0 && b[3] - b[1] < 10_000.0).then_some(b)
}

/// The metrics of the standard font `font` is, or stands in for; `None`
/// for other fonts and for the symbol fonts.
fn core_metrics(font: &Dictionary) -> Option<&'static Metrics> {
    let name = font.get(b"BaseFont").and_then(Object::as_name).ok()?;
    // A subset's name starts with six capitals and a plus.
    let name = match name.iter().position(|&b| b == b'+') {
        Some(6) => &name[7..],
        _ => name,
    };
    let name = String::from_utf8_lossy(name).to_lowercase();
    let bold = name.contains("bold");
    let italic = name.contains("italic") || name.contains("oblique");
    if name.starts_with("courier") {
        Some(&core_fonts::COURIER)
    } else if name.starts_with("helvetica") || name.starts_with("arial") {
        Some(if bold {
            &core_fonts::HELVETICA_BOLD
        } else {
            &core_fonts::HELVETICA
        })
    } else if name.starts_with("times") {
        Some(match (bold, italic) {
            (false, false) => &core_fonts::TIMES_ROMAN,
            (true, false) => &core_fonts::TIMES_BOLD,
            (false, true) => &core_fonts::TIMES_ITALIC,
            (true, true) => &core_fonts::TIMES_BOLDITALIC,
        })
    } else {
        None
    }
}

/// The glyph names of `font`'s codes: its encoding, with its differences.
fn encoding<'a>(doc: &'a Document, font: &'a Dictionary) -> [Option<&'a str>; 256] {
    let base = |name: &[u8]| match name {
        b"WinAnsiEncoding" => Some(core_fonts::WIN_ANSI),
        b"MacRomanEncoding" => Some(core_fonts::MAC_ROMAN),
        b"StandardEncoding" => Some(core_fonts::STANDARD),
        _ => None,
    };
    let encoding = font.get(b"Encoding").ok().map(|e| doc.dereference(e));
    match encoding {
        Some(Ok((_, Object::Name(name)))) => base(name).unwrap_or(core_fonts::STANDARD),
        Some(Ok((_, Object::Dictionary(encoding)))) => {
            let mut names = encoding
                .get(b"BaseEncoding")
                .and_then(Object::as_name)
                .ok()
                .and_then(base)
                .unwrap_or(core_fonts::STANDARD);
            let differences =
                array(doc, encoding.get(b"Differences").ok()).map_or(&[][..], Vec::as_slice);
            let mut code = 0usize;
            for item in differences {
                match item {
                    Object::Integer(i) => code = (*i).clamp(0, 256) as usize,
                    Object::Name(name) => {
                        if let Some(slot) = names.get_mut(code) {
                            *slot = std::str::from_utf8(name).ok();
                        }
                        code += 1;
                    }
                    _ => {}
                }
            }
            names
        }
        _ => core_fonts::STANDARD,
    }
}

fn dict<'a>(doc: &'a Document, object: Option<&'a Object>) -> Option<&'a Dictionary> {
    doc.dereference(object?).ok()?.1.as_dict().ok()
}

fn array<'a>(doc: &'a Document, object: Option<&'a Object>) -> Option<&'a Vec<Object>> {
    doc.dereference(object?).ok()?.1.as_array().ok()
}

fn number(doc: &Document, object: Option<&Object>) -> Option<f64> {
    match doc.dereference(object?).ok()?.1 {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use lopdf::dictionary;

    use super::*;

    #[test]
    fn standard_fonts_without_widths() {
        let doc = Document::new();
        let helvetica = dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
            "Encoding" => "WinAnsiEncoding",
        };
        let font = Font::load(&doc, &helvetica).unwrap();
        assert_eq!(font.width(u32::from(b'A')).unwrap(), 667.0);
        assert_eq!(font.width(u32::from(b' ')).unwrap(), 278.0);
        // WinAnsi's € (0x80) and ä (0xE4).
        assert_eq!(font.width(0x80).unwrap(), 556.0);
        assert_eq!(font.width(0xE4).unwrap(), 556.0);
        assert_eq!((font.ascent, font.descent), (718.0, -207.0));

        let differences = dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "ABCDEF+Times-Bold",
            "Encoding" => dictionary! {
                "Differences" => vec![65.into(), Object::Name(b"W".to_vec())],
            },
        };
        let font = Font::load(&doc, &differences).unwrap();
        assert_eq!(font.width(65).unwrap(), 1000.0, "A is W now");
        assert_eq!(font.width(66).unwrap(), 667.0);

        let courier = dictionary! { "Subtype" => "Type1", "BaseFont" => "Courier-Oblique" };
        assert_eq!(
            Font::load(&doc, &courier).unwrap().width(120).unwrap(),
            600.0
        );
        let symbol = dictionary! { "Subtype" => "Type1", "BaseFont" => "Symbol" };
        assert!(Font::load(&doc, &symbol).is_err());
    }

    #[test]
    fn stated_widths() {
        let doc = Document::new();
        let font = dictionary! {
            "Subtype" => "TrueType", "BaseFont" => "DejaVuSans",
            "FirstChar" => 32, "Widths" => vec![300.into(), 400.into()],
            "FontDescriptor" => dictionary! {
                "MissingWidth" => 250, "Ascent" => 900, "Descent" => -200,
            },
        };
        let font = Font::load(&doc, &font).unwrap();
        assert_eq!(font.width(33).unwrap(), 400.0);
        assert_eq!(font.width(90).unwrap(), 250.0);
        assert_eq!((font.ascent, font.descent), (900.0, -200.0));
        assert_eq!(font.codes(b"ab").unwrap().len(), 2);
    }

    #[test]
    fn composite_fonts() {
        let doc = Document::new();
        let font = dictionary! {
            "Subtype" => "Type0", "Encoding" => "Identity-H",
            "DescendantFonts" => vec![dictionary! {
                "Subtype" => "CIDFontType2", "DW" => 500,
                "W" => vec![
                    3.into(), vec![250.into(), 260.into()].into(),
                    10.into(), 20.into(), 700.into(),
                ],
            }.into()],
        };
        let font = Font::load(&doc, &font).unwrap();
        assert_eq!(font.width(4).unwrap(), 260.0);
        assert_eq!(font.width(15).unwrap(), 700.0);
        assert_eq!(font.width(99).unwrap(), 500.0);
        let codes = font.codes(&[0, 3, 1, 2]).unwrap();
        assert_eq!(codes.iter().map(|c| c.code).collect::<Vec<_>>(), [3, 258]);
        assert!(font.codes(&[0, 3, 1]).is_err());

        let vertical = dictionary! { "Subtype" => "Type0", "Encoding" => "Identity-V" };
        assert!(Font::load(&doc, &vertical).is_err());
        let type3 = dictionary! { "Subtype" => "Type3" };
        assert!(Font::load(&doc, &type3).is_err());
    }
}
