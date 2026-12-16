//! Output templates (`-o "%(title)s [%(id)s].%(ext)s"`), ported from yt-dlp.
//!
//! Supported inside `%(...)`: dotted keys (`formats.0.url`), alternatives
//! (`%(uploader,channel)s`), replacements (`%(chapters&has chapters)s`),
//! defaults (`%(artist|Unknown)s`) and date formatting (`%(upload_date>%Y-%m-%d)s`).
//! Conversions: `s d i f x X j l r` with flags, width and precision.

use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::utils::sanitize_filename;

pub const DEFAULT_TEMPLATE: &str = "%(title)s [%(id)s].%(ext)s";
pub const NA: &str = "NA";

#[derive(Debug, Clone, Copy, Default)]
pub struct Sanitize {
    /// Sanitize substituted values for use in filenames.
    pub enabled: bool,
    pub restricted: bool,
}

/// Render `template` with `fields`.
pub fn render(template: &str, fields: &Map<String, Value>, sanitize: Sanitize) -> Result<String> {
    let mut out = String::with_capacity(template.len() + 32);
    let chars: Vec<char> = template.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '%' {
            out.push(c);
            i += 1;
            continue;
        }
        if chars.get(i + 1) == Some(&'%') {
            out.push('%');
            i += 2;
            continue;
        }
        if chars.get(i + 1) != Some(&'(') {
            out.push('%');
            i += 1;
            continue;
        }
        // Find the matching ')', allowing nested parentheses in defaults.
        let start = i + 2;
        let mut depth = 1;
        let mut j = start;
        while j < chars.len() && depth > 0 {
            match chars[j] {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        if depth != 0 {
            return Err(Error::InvalidInput(format!("Invalid output template \"{template}\": unclosed %(")));
        }
        let key: String = chars[start..j - 1].iter().collect();
        // Conversion spec: flags, width, precision, type.
        let mut k = j;
        let mut flags = String::new();
        while k < chars.len() && "#0- +".contains(chars[k]) {
            flags.push(chars[k]);
            k += 1;
        }
        let mut width = String::new();
        while k < chars.len() && chars[k].is_ascii_digit() {
            width.push(chars[k]);
            k += 1;
        }
        let mut precision = None;
        if k < chars.len() && chars[k] == '.' {
            k += 1;
            let mut p = String::new();
            while k < chars.len() && chars[k].is_ascii_digit() {
                p.push(chars[k]);
                k += 1;
            }
            precision = p.parse::<usize>().ok().or(Some(0));
        }
        let Some(&conv) = chars.get(k) else {
            return Err(Error::InvalidInput(format!(
                "Invalid output template \"{template}\": missing type after %(...)"
            )));
        };
        if !"sdifxXjlrqBUSDhaceEgG".contains(conv) {
            return Err(Error::InvalidInput(format!("Invalid output template \"{template}\": unknown type {conv:?}")));
        }
        i = k + 1;

        let value = evaluate(&key, fields);
        let text = match value {
            Some(v) => convert(&v, conv, &flags, width.parse().ok(), precision),
            None => {
                let default = default_of(&key).unwrap_or(NA).to_owned();
                pad(&default, &flags, width.parse().ok())
            }
        };
        if sanitize.enabled {
            out.push_str(&sanitize_filename(&text, sanitize.restricted));
        } else {
            out.push_str(&text);
        }
    }
    Ok(out)
}

/// Split `key|default` and return the default.
fn default_of(key: &str) -> Option<&str> {
    key.split_once('|').map(|(_, d)| d)
}

fn evaluate(key: &str, fields: &Map<String, Value>) -> Option<Value> {
    let (expr, _default) = match key.split_once('|') {
        Some((e, d)) => (e, Some(d)),
        None => (key, None),
    };
    let (expr, replacement) = match expr.split_once('&') {
        Some((e, r)) => (e, Some(r)),
        None => (expr, None),
    };
    let (expr, date_fmt) = match expr.split_once('>') {
        Some((e, f)) => (e, Some(f)),
        None => (expr, None),
    };
    let mut found = None;
    for alt in expr.split(',') {
        if let Some(v) = lookup(alt.trim(), fields) {
            if !v.is_null() && v != Value::String(String::new()) {
                found = Some(v);
                break;
            }
        }
    }
    let mut value = found?;
    if let Some(fmt) = date_fmt {
        value = Value::String(format_date(&value, fmt)?);
    }
    if let Some(rep) = replacement {
        let text = match &value {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        value = Value::String(if rep.contains("{}") { rep.replace("{}", &text) } else { rep.to_owned() });
    }
    Some(value)
}

fn lookup(path: &str, fields: &Map<String, Value>) -> Option<Value> {
    let mut parts = path.split('.');
    let first = parts.next()?;
    let mut cur = fields.get(first)?.clone();
    for p in parts {
        cur = match &cur {
            Value::Object(m) => m.get(p)?.clone(),
            Value::Array(a) => {
                let idx: i64 = p.parse().ok()?;
                let idx = if idx < 0 { a.len() as i64 + idx } else { idx };
                a.get(usize::try_from(idx).ok()?)?.clone()
            }
            _ => return None,
        };
    }
    Some(cur)
}

/// strftime subset for `>` date formatting. Accepts `YYYYMMDD` strings and Unix timestamps.
fn format_date(v: &Value, fmt: &str) -> Option<String> {
    let (y, m, d, hh, mm, ss) = match v {
        Value::String(s) if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) => {
            (s[0..4].to_owned(), s[4..6].to_owned(), s[6..8].to_owned(), "00".into(), "00".into(), "00".into())
        }
        other => {
            let ts = crate::utils::value_to_i64(other)?;
            let date = crate::utils::date_from_timestamp(ts);
            let secs = ts.rem_euclid(86_400);
            (
                date[0..4].to_owned(),
                date[4..6].to_owned(),
                date[6..8].to_owned(),
                format!("{:02}", secs / 3600),
                format!("{:02}", (secs % 3600) / 60),
                format!("{:02}", secs % 60),
            )
        }
    };
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('Y') => out.push_str(&y),
            Some('y') => out.push_str(&y[2..]),
            Some('m') => out.push_str(&m),
            Some('d') => out.push_str(&d),
            Some('H') => out.push_str(&hh),
            Some('M') => out.push_str(&mm),
            Some('S') => out.push_str(&ss),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    Some(out)
}

fn plain(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                if f.fract() == 0.0 && f.abs() < 1e15 { format!("{}", f as i64) } else { f.to_string() }
            } else {
                n.to_string()
            }
        }
        Value::Bool(b) => if *b { "True" } else { "False" }.to_owned(),
        Value::Null => NA.to_owned(),
        Value::Array(a) => a.iter().map(plain).collect::<Vec<_>>().join(", "),
        Value::Object(_) => v.to_string(),
    }
}

fn convert(v: &Value, conv: char, flags: &str, width: Option<usize>, precision: Option<usize>) -> String {
    let text = match conv {
        'd' | 'i' => match crate::utils::value_to_f64(v) {
            Some(n) => {
                let n = n.trunc() as i64;
                let s = n.abs().to_string();
                let s = match width {
                    Some(w) if flags.contains('0') && !flags.contains('-') => {
                        let w = if n < 0 { w.saturating_sub(1) } else { w };
                        format!("{s:0>w$}")
                    }
                    _ => s,
                };
                if n < 0 {
                    format!("-{s}")
                } else if flags.contains('+') {
                    format!("+{s}")
                } else {
                    s
                }
            }
            None => return pad(NA, flags, width),
        },
        'f' | 'F' | 'e' | 'E' | 'g' | 'G' => match crate::utils::value_to_f64(v) {
            Some(n) => format!("{:.*}", precision.unwrap_or(6), n),
            None => return pad(NA, flags, width),
        },
        'x' | 'X' => match crate::utils::value_to_i64(v) {
            Some(n) => {
                let s = format!("{n:x}");
                if conv == 'X' { s.to_uppercase() } else { s }
            }
            None => return pad(NA, flags, width),
        },
        'j' => {
            if flags.contains('#') {
                serde_json::to_string_pretty(v).unwrap_or_default()
            } else {
                v.to_string()
            }
        }
        'l' => match v {
            Value::Array(a) => {
                a.iter().map(plain).collect::<Vec<_>>().join(if flags.contains('#') { "\n" } else { ", " })
            }
            other => plain(other),
        },
        _ => {
            let s = plain(v);
            match precision {
                Some(p) => s.chars().take(p).collect(),
                None => s,
            }
        }
    };
    pad(&text, flags, width)
}

fn pad(s: &str, flags: &str, width: Option<usize>) -> String {
    match width {
        Some(w) if s.chars().count() < w => {
            if flags.contains('-') {
                format!("{s:<w$}")
            } else {
                format!("{s:>w$}")
            }
        }
        _ => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fields() -> Map<String, Value> {
        json!({
            "title": "Hello / World",
            "id": "abc",
            "ext": "mp4",
            "height": 1080,
            "duration": 212.0,
            "upload_date": "20240102",
            "tags": ["a", "b"],
            "uploader": null,
            "channel": "Chan",
        })
        .as_object()
        .unwrap()
        .clone()
    }

    #[test]
    fn basic() {
        let s = Sanitize { enabled: true, restricted: false };
        assert_eq!(render(DEFAULT_TEMPLATE, &fields(), s).unwrap(), "Hello ⧸ World [abc].mp4");
    }

    #[test]
    fn features() {
        let f = fields();
        let s = Sanitize::default();
        assert_eq!(render("%(height)05d", &f, s).unwrap(), "01080");
        assert_eq!(render("%(duration)s", &f, s).unwrap(), "212");
        assert_eq!(render("%(uploader,channel)s", &f, s).unwrap(), "Chan");
        assert_eq!(render("%(artist|Unknown)s", &f, s).unwrap(), "Unknown");
        assert_eq!(render("%(missing)s", &f, s).unwrap(), "NA");
        assert_eq!(render("%(upload_date>%Y-%m-%d)s", &f, s).unwrap(), "2024-01-02");
        assert_eq!(render("%(tags)l", &f, s).unwrap(), "a, b");
        assert_eq!(render("%(tags.1)s 100%%", &f, s).unwrap(), "b 100%");
        assert_eq!(render("%(title&has title)s", &f, s).unwrap(), "has title");
        assert_eq!(render("%(title).5s", &f, s).unwrap(), "Hello");
    }
}
