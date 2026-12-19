//! What a form expects in a text field: numbers, dates, zip codes, phone
//! numbers and ranges. Forms ask for them with scripts calling Acrobat's
//! built-in functions (`AFNumber_Keystroke(2, 0, …)`); those calls are
//! recognised in the script's text, which is never run.

/// The checks of a field's value.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Rule {
    pub format: Option<Format>,
    pub range: Option<Range>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Format {
    /// A number, with a decimal comma rather than a point if `comma`.
    Number {
        decimals: u32,
        comma: bool,
    },
    /// A date or time, in a pattern like `dd.mm.yyyy` or `h:MM tt`.
    Date(String),
    Special(Special),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Special {
    Zip,
    ZipPlus4,
    Phone,
    SocialSecurity,
}

/// A number at least `min` and at most `max`.
#[derive(Debug, Clone, PartialEq)]
pub struct Range {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// Acrobat's date formats, by the number `AFDate_Format(n)` gives.
const DATES: [&str; 14] = [
    "m/d",
    "m/d/yy",
    "mm/dd/yy",
    "mm/yy",
    "d-mmm",
    "d-mmm-yy",
    "dd-mmm-yy",
    "yy-mm-dd",
    "mmm-yy",
    "mmmm-yy",
    "mmm d, yyyy",
    "mmmm d, yyyy",
    "m/d/yy h:MM tt",
    "m/d/yy HH:MM",
];

/// Acrobat's time formats, by the number `AFTime_Format(n)` gives.
const TIMES: [&str; 4] = ["HH:MM", "h:MM tt", "HH:MM:ss", "h:MM:ss tt"];

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// An argument of a call in a script.
#[derive(Debug, Clone, PartialEq)]
enum Arg {
    Text(String),
    Other(String),
}

impl Arg {
    fn number(&self) -> Option<f64> {
        match self {
            Arg::Other(s) => s.parse().ok(),
            Arg::Text(s) => s.trim().parse().ok(),
        }
    }

    fn flag(&self) -> bool {
        match self {
            Arg::Other(s) => s == "true" || s.parse::<f64>().is_ok_and(|n| n != 0.0),
            Arg::Text(_) => false,
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Arg::Text(s) => Some(s),
            Arg::Other(_) => None,
        }
    }
}

/// The arguments of the first call of `name` in `script`.
fn call(script: &str, name: &str) -> Option<Vec<Arg>> {
    let mut rest = script;
    let args = loop {
        let at = rest.find(name)?;
        let before = rest[..at].chars().next_back();
        rest = &rest[at + name.len()..];
        // The whole name, not the end of a longer one.
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        if let Some(args) = rest.trim_start().strip_prefix('(') {
            break args;
        }
    };
    let mut found = Vec::new();
    let mut chars = args.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        match chars.peek()? {
            ')' => return Some(found),
            '"' | '\'' => {
                let quote = chars.next()?;
                let mut text = String::new();
                loop {
                    match chars.next()? {
                        '\\' => text.push(chars.next()?),
                        c if c == quote => break,
                        c => text.push(c),
                    }
                }
                found.push(Arg::Text(text));
            }
            _ => {
                let mut other = String::new();
                while let Some(c) = chars.next_if(|&c| c != ',' && c != ')') {
                    other.push(c);
                }
                found.push(Arg::Other(other.trim().to_owned()));
            }
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        match chars.next()? {
            ',' => {}
            ')' => return Some(found),
            _ => return None,
        }
    }
}

/// The format a keystroke or format script asks for.
fn format(script: &str) -> Option<Format> {
    for name in [
        "AFNumber_Keystroke",
        "AFNumber_Format",
        "AFPercent_Keystroke",
        "AFPercent_Format",
    ] {
        if let Some(args) = call(script, name) {
            let decimals = args.first().and_then(Arg::number).unwrap_or(0.0);
            let style = args.get(1).and_then(Arg::number).unwrap_or(0.0);
            return Some(Format::Number {
                decimals: decimals.clamp(0.0, 10.0) as u32,
                comma: style == 2.0 || style == 3.0,
            });
        }
    }
    for name in [
        "AFDate_KeystrokeEx",
        "AFDate_FormatEx",
        "AFTime_KeystrokeEx",
        "AFTime_FormatEx",
    ] {
        if let Some(pattern) = call(script, name).and_then(|a| a.first()?.text().map(String::from))
            && !pattern.trim().is_empty()
        {
            return Some(Format::Date(pattern));
        }
    }
    for (name, list) in [
        ("AFDate_Keystroke", &DATES[..]),
        ("AFDate_Format", &DATES[..]),
        ("AFTime_Keystroke", &TIMES[..]),
        ("AFTime_Format", &TIMES[..]),
    ] {
        if let Some(n) = call(script, name).and_then(|a| a.first()?.number()) {
            return list.get(n as usize).map(|p| Format::Date((*p).to_owned()));
        }
    }
    for name in ["AFSpecial_Keystroke", "AFSpecial_Format"] {
        if let Some(n) = call(script, name).and_then(|a| a.first()?.number()) {
            let special = match n as i32 {
                0 => Special::Zip,
                1 => Special::ZipPlus4,
                2 => Special::Phone,
                3 => Special::SocialSecurity,
                _ => return None,
            };
            return Some(Format::Special(special));
        }
    }
    None
}

/// The range a validation script asks for.
fn range(script: &str) -> Option<Range> {
    let args = call(script, "AFRange_Validate")?;
    let bound = |on: usize, value: usize| {
        args.get(on)
            .is_some_and(Arg::flag)
            .then(|| args.get(value)?.number())
            .flatten()
    };
    let range = Range {
        min: bound(0, 1),
        max: bound(2, 3),
    };
    (range.min.is_some() || range.max.is_some()).then_some(range)
}

impl Rule {
    /// The rule of a field with these scripts: run on each keystroke, to
    /// format its value, and to validate it.
    pub fn from_scripts(
        keystroke: Option<&str>,
        formatting: Option<&str>,
        validate: Option<&str>,
    ) -> Rule {
        Rule {
            format: keystroke
                .and_then(format)
                .or_else(|| formatting.and_then(format)),
            range: validate.and_then(range),
        }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.format.is_none() && self.range.is_none()
    }

    /// What is wrong with `text`, if anything, to show beside it. An
    /// empty field is always fine.
    pub fn problem(&self, text: &str) -> Option<String> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let comma = matches!(self.format, Some(Format::Number { comma: true, .. }));
        match &self.format {
            Some(Format::Number { decimals, comma }) if number(text, *comma).is_none() => {
                let separator = if *comma { "," } else { "." };
                let example = match decimals {
                    0 => "1234".to_owned(),
                    n => format!("1234{separator}{}", "5".repeat(*n as usize)),
                };
                return Some(format!("Expects a number, like {example}"));
            }
            Some(Format::Date(pattern)) if !date(text, pattern) => {
                let what = if has_date(pattern) { "date" } else { "time" };
                return Some(format!("Expects a {what} like {}", example(pattern)));
            }
            Some(Format::Special(special)) if !special.fits(text) => {
                return Some(special.expects().to_owned());
            }
            _ => {}
        }
        let range = self.range.as_ref()?;
        let value = number(text, comma).or_else(|| number(text, !comma));
        if value
            .is_some_and(|v| range.min.is_none_or(|m| v >= m) && range.max.is_none_or(|m| v <= m))
        {
            return None;
        }
        let show = |n: f64| {
            let s = n.to_string();
            if comma { s.replace('.', ",") } else { s }
        };
        Some(match (range.min, range.max) {
            (Some(min), Some(max)) => {
                format!("Expects a number from {} to {}", show(min), show(max))
            }
            (Some(min), None) => format!("Expects a number of at least {}", show(min)),
            (None, Some(max)) => format!("Expects a number of at most {}", show(max)),
            (None, None) => return None,
        })
    }
}

/// `text` as a number like Acrobat takes it: a sign, digits, and a
/// decimal point (or comma) — no thousands separators.
fn number(text: &str, comma: bool) -> Option<f64> {
    let separator = if comma { ',' } else { '.' };
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let mut parts = digits.splitn(2, separator);
    let whole = parts.next()?;
    let fraction = parts.next().unwrap_or("");
    let all_digits = |s: &str| s.chars().all(|c| c.is_ascii_digit());
    if !all_digits(whole) || !all_digits(fraction) || whole.len() + fraction.len() == 0 {
        return None;
    }
    text.replace(separator, ".").parse().ok()
}

impl Special {
    fn fits(self, text: &str) -> bool {
        let digits: String = text
            .chars()
            .filter(|c| !matches!(c, ' ' | '-' | '.' | '(' | ')'))
            .collect();
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
        match self {
            Special::Zip => digits.len() == 5,
            Special::ZipPlus4 => digits.len() == 9,
            Special::Phone => digits.len() == 7 || digits.len() == 10,
            Special::SocialSecurity => digits.len() == 9,
        }
    }

    fn expects(self) -> &'static str {
        match self {
            Special::Zip => "Expects a zip code like 12345",
            Special::ZipPlus4 => "Expects a zip code like 12345-6789",
            Special::Phone => "Expects a phone number like (555) 123-4567",
            Special::SocialSecurity => "Expects a social security number like 123-45-6789",
        }
    }
}

/// The parts of a date pattern: runs of a letter that stands for a part
/// of the date, and anything else as it is.
fn tokens(pattern: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for c in pattern.chars() {
        let part = matches!(c, 'd' | 'm' | 'y' | 'H' | 'h' | 'M' | 's' | 't');
        match found.last_mut() {
            Some(last) if part && last.starts_with(c) => last.push(c),
            _ => found.push(c.to_string()),
        }
    }
    found
}

fn has_date(pattern: &str) -> bool {
    tokens(pattern)
        .iter()
        .any(|t| t.starts_with(['d', 'm', 'y']))
}

/// How 31 December 2026, 14:30 looks in `pattern`.
fn example(pattern: &str) -> String {
    tokens(pattern)
        .iter()
        .map(|t| match t.as_str() {
            "d" | "dd" => "31".to_owned(),
            "m" | "mm" => "12".to_owned(),
            "mmm" => "Dec".to_owned(),
            "mmmm" => "December".to_owned(),
            "yy" => "26".to_owned(),
            "yyyy" => "2026".to_owned(),
            "H" | "HH" => "14".to_owned(),
            "h" => "2".to_owned(),
            "hh" => "02".to_owned(),
            "M" | "MM" => "30".to_owned(),
            "s" => "0".to_owned(),
            "ss" => "00".to_owned(),
            "t" => "p".to_owned(),
            "tt" => "pm".to_owned(),
            other => other.to_owned(),
        })
        .collect()
}

/// Whether `text` is a date (or time) in `pattern`. Numbers may have one
/// digit or two, whatever the pattern; month names are English.
fn date(text: &str, pattern: &str) -> bool {
    let mut rest = text;
    let (mut day, mut month, mut year) = (None, None, None);
    for token in tokens(pattern) {
        let digits = |rest: &mut &str, min: usize, max: usize| -> Option<u32> {
            let n = rest
                .chars()
                .take(max)
                .take_while(|c| c.is_ascii_digit())
                .count();
            if n < min {
                return None;
            }
            let value = rest[..n].parse().ok();
            *rest = &rest[n..];
            value
        };
        let ok = match token.as_str() {
            "d" | "dd" => digits(&mut rest, 1, 2).map(|d| day = Some(d)),
            "m" | "mm" => digits(&mut rest, 1, 2).map(|m| month = Some(m)),
            "mmm" | "mmmm" => {
                let lower = rest.to_lowercase();
                let found = MONTHS.iter().enumerate().find_map(|(i, name)| {
                    let name = name.to_lowercase();
                    let short = &name[..3];
                    [name.as_str(), short]
                        .into_iter()
                        .find(|n| lower.starts_with(n))
                        .map(|n| (i, n.len()))
                });
                found.map(|(i, len)| {
                    month = Some(i as u32 + 1);
                    rest = &rest[len..];
                })
            }
            "yy" | "yyyy" => {
                let before = rest;
                match digits(&mut rest, 2, 4) {
                    Some(y) if before.len() - rest.len() == 4 => {
                        year = Some(y);
                        Some(())
                    }
                    Some(y) if before.len() - rest.len() == 2 && token == "yy" => {
                        year = Some(2000 + y);
                        Some(())
                    }
                    _ => None,
                }
            }
            "H" | "HH" => digits(&mut rest, 1, 2).filter(|&h| h <= 23).map(|_| ()),
            "h" | "hh" => digits(&mut rest, 1, 2)
                .filter(|h| (1..=12).contains(h))
                .map(|_| ()),
            "M" | "MM" | "s" | "ss" => digits(&mut rest, 1, 2).filter(|&m| m <= 59).map(|_| ()),
            "t" | "tt" => {
                let lower = rest.to_lowercase();
                ["am", "pm", "a", "p"]
                    .into_iter()
                    .find(|t| lower.starts_with(t))
                    .map(|t| rest = &rest[t.len()..])
            }
            " " => {
                let trimmed = rest.trim_start();
                (trimmed.len() < rest.len()).then(|| rest = trimmed)
            }
            literal => rest.strip_prefix(literal).map(|r| rest = r),
        };
        if ok.is_none() {
            return false;
        }
    }
    if !rest.is_empty() {
        return false;
    }
    if month.is_some_and(|m| !(1..=12).contains(&m)) {
        return false;
    }
    match day {
        None => true,
        Some(d) => {
            let leap = year.is_none_or(|y| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0));
            let last = match month {
                Some(2) => 28 + leap as u32,
                Some(4 | 6 | 9 | 11) => 30,
                _ => 31,
            };
            (1..=last).contains(&d)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calls_are_read_from_scripts() {
        assert_eq!(
            call(
                r#"AFNumber_Keystroke(2, 0, 0, 0, "€", true);"#,
                "AFNumber_Keystroke"
            ),
            Some(vec![
                Arg::Other("2".into()),
                Arg::Other("0".into()),
                Arg::Other("0".into()),
                Arg::Other("0".into()),
                Arg::Text("€".into()),
                Arg::Other("true".into()),
            ])
        );
        assert_eq!(
            call(r#"x = 1; AFDate_FormatEx("dd.mm.yyyy")"#, "AFDate_FormatEx"),
            Some(vec![Arg::Text("dd.mm.yyyy".into())])
        );
        assert_eq!(call("MyAFDate_Format(1)", "AFDate_Format"), None);
        assert_eq!(call("AFDate_Format(1", "AFDate_Format"), None);
    }

    #[test]
    fn numbers_are_checked() {
        let rule = Rule::from_scripts(
            Some("AFNumber_Keystroke(2, 0, 0, 0, \"\", true)"),
            None,
            None,
        );
        assert_eq!(rule.problem("1234.5"), None);
        assert_eq!(rule.problem("-12"), None);
        assert_eq!(rule.problem(".5"), None);
        assert_eq!(rule.problem(""), None);
        assert_eq!(
            rule.problem("12a").as_deref(),
            Some("Expects a number, like 1234.55")
        );
        assert!(rule.problem("1,234.5").is_some());
        let comma = Rule::from_scripts(None, Some("AFNumber_Format(0, 2, 0, 0, \"\", true)"), None);
        assert_eq!(comma.problem("12,5"), None);
        assert_eq!(
            comma.problem("12.5").as_deref(),
            Some("Expects a number, like 1234")
        );
    }

    #[test]
    fn dates_and_times_are_checked() {
        let rule = Rule::from_scripts(Some("AFDate_KeystrokeEx(\"dd.mm.yyyy\")"), None, None);
        assert_eq!(rule.problem("31.12.2026"), None);
        assert_eq!(rule.problem("1.2.2026"), None);
        assert_eq!(rule.problem("29.2.2024"), None);
        assert!(rule.problem("29.2.2026").is_some());
        assert!(rule.problem("31.4.2026").is_some());
        assert!(rule.problem("12/31/2026").is_some());
        assert_eq!(
            rule.problem("tomorrow").as_deref(),
            Some("Expects a date like 31.12.2026")
        );
        let named = Rule::from_scripts(Some("AFDate_Keystroke(11)"), None, None);
        assert_eq!(named.problem("march 3, 2027"), None);
        assert_eq!(named.problem("Dec 31, 2026"), None);
        assert!(named.problem("Smarch 3, 2027").is_some());
        let time = Rule::from_scripts(Some("AFTime_Keystroke(1)"), None, None);
        assert_eq!(time.problem("2:30 pm"), None);
        assert!(time.problem("14:30 pm").is_some());
        assert_eq!(
            time.problem("noon").as_deref(),
            Some("Expects a time like 2:30 pm")
        );
    }

    #[test]
    fn zip_codes_and_phone_numbers_are_checked() {
        let zip = Rule::from_scripts(Some("AFSpecial_Keystroke(0)"), None, None);
        assert_eq!(zip.problem("12345"), None);
        assert!(zip.problem("1234").is_some());
        let plus4 = Rule::from_scripts(Some("AFSpecial_Keystroke(1)"), None, None);
        assert_eq!(plus4.problem("12345-6789"), None);
        let phone = Rule::from_scripts(None, Some("AFSpecial_Format(2)"), None);
        assert_eq!(phone.problem("(555) 123-4567"), None);
        assert_eq!(phone.problem("123-4567"), None);
        assert!(phone.problem("call me").is_some());
        let ssn = Rule::from_scripts(Some("AFSpecial_Keystroke(3)"), None, None);
        assert_eq!(ssn.problem("123-45-6789"), None);
        assert!(ssn.problem("123-45-678").is_some());
    }

    #[test]
    fn ranges_are_checked() {
        let both = Rule::from_scripts(
            Some("AFNumber_Keystroke(0, 1, 0, 0, \"\", true)"),
            None,
            Some("AFRange_Validate(true, 1, true, 100)"),
        );
        assert_eq!(both.problem("1"), None);
        assert_eq!(both.problem("100"), None);
        assert_eq!(
            both.problem("101").as_deref(),
            Some("Expects a number from 1 to 100")
        );
        // The format is checked first.
        assert_eq!(
            both.problem("x").as_deref(),
            Some("Expects a number, like 1234")
        );
        let min = Rule::from_scripts(None, None, Some("AFRange_Validate(true, 0.5, false, 0)"));
        assert_eq!(min.problem("0,75"), None);
        assert_eq!(
            min.problem("0.25").as_deref(),
            Some("Expects a number of at least 0.5")
        );
        assert!(
            Rule::from_scripts(None, None, Some("AFRange_Validate(false, 0, false, 0)")).is_empty()
        );
    }

    #[test]
    fn other_scripts_ask_for_nothing() {
        let rule = Rule::from_scripts(
            Some("event.rc = event.value.length < 3;"),
            Some("AFSpecial_Format(7)"),
            Some("app.alert('hi')"),
        );
        assert!(rule.is_empty());
        assert_eq!(rule.problem("anything"), None);
    }
}
