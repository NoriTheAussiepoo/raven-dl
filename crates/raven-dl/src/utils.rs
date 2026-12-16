//! Small helpers ported from yt-dlp's `utils` (only what Raven needs).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::error::{Error, Result};

// ---------------------------------------------------------------- JSON access

/// Follow a JSON pointer (`/a/b/0`) and return a string, if present.
pub fn jstr<'a>(v: &'a Value, ptr: &str) -> Option<&'a str> {
    v.pointer(ptr).and_then(Value::as_str)
}

pub fn jstring(v: &Value, ptr: &str) -> Option<String> {
    jstr(v, ptr).map(str::to_owned)
}

/// Integer from a number or a numeric string (yt-dlp's `int_or_none`).
pub fn jint(v: &Value, ptr: &str) -> Option<i64> {
    v.pointer(ptr).and_then(value_to_i64)
}

pub fn ju64(v: &Value, ptr: &str) -> Option<u64> {
    jint(v, ptr).and_then(|n| u64::try_from(n).ok())
}

pub fn jf64(v: &Value, ptr: &str) -> Option<f64> {
    v.pointer(ptr).and_then(value_to_f64)
}

pub fn jbool(v: &Value, ptr: &str) -> Option<bool> {
    v.pointer(ptr).and_then(Value::as_bool)
}

pub fn jarr<'a>(v: &'a Value, ptr: &str) -> &'a [Value] {
    v.pointer(ptr).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

pub fn value_to_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn value_to_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// Find a JSON value that starts right after `start_pattern` in `text`
/// (yt-dlp's `_search_json`). The JSON may be followed by anything.
pub fn search_json(text: &str, start_pattern: &str) -> Option<Value> {
    let re = Regex::new(start_pattern).ok()?;
    for m in re.find_iter(text) {
        let rest = text[m.end()..].trim_start();
        if !(rest.starts_with('{') || rest.starts_with('[')) {
            continue;
        }
        let mut stream = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        if let Some(Ok(v)) = stream.next() {
            return Some(v);
        }
    }
    None
}

/// Text of a YouTube "formatted string" (`simpleText` or `runs`).
pub fn yt_text(v: &Value) -> Option<String> {
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    if let Some(s) = v.get("content").and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    let runs = v.get("runs")?.as_array()?;
    let s: String = runs.iter().filter_map(|r| r.get("text").and_then(Value::as_str)).collect();
    (!s.is_empty()).then_some(s)
}

// ---------------------------------------------------------------- URLs

/// Query parameters of a URL, keeping repeated keys (yt-dlp's `parse_qs`).
pub fn parse_qs(url: &str) -> HashMap<String, Vec<String>> {
    let query = match Url::parse(url) {
        Ok(u) => u.query().unwrap_or("").to_owned(),
        Err(_) => url.split_once('?').map(|x| x.1).unwrap_or(url).to_owned(),
    };
    parse_qs_str(&query)
}

pub fn parse_qs_str(query: &str) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        map.entry(k.into_owned()).or_default().push(v.into_owned());
    }
    map
}

pub fn qs_first(qs: &HashMap<String, Vec<String>>, key: &str) -> Option<String> {
    qs.get(key).and_then(|v| v.first()).cloned()
}

/// Set (or replace) query parameters of a URL.
pub fn update_url_query(url: &str, params: &[(&str, &str)]) -> String {
    let Ok(mut u) = Url::parse(url) else { return url.to_owned() };
    let keys: Vec<&str> = params.iter().map(|(k, _)| *k).collect();
    let kept: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| !keys.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut q = u.query_pairs_mut();
        q.clear();
        for (k, v) in &kept {
            q.append_pair(k, v);
        }
        for (k, v) in params {
            q.append_pair(k, v);
        }
    }
    u.to_string()
}

/// Lower-case file extension of the URL path, if it looks like one.
pub fn ext_from_url(url: &str) -> Option<String> {
    let path = Url::parse(url).ok().map(|u| u.path().to_owned()).unwrap_or_else(|| url.to_owned());
    let name = path.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())).then_some(ext)
}

pub fn proto_relative(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("//") { format!("https://{rest}") } else { url.to_owned() }
}

// ---------------------------------------------------------------- media types

/// Map a MIME type to a file extension (subset of yt-dlp's `mimetype2ext`).
pub fn mimetype2ext(mime: &str) -> Option<String> {
    let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
    let ext = match mime.as_str() {
        "video/mp4" => "mp4",
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "m4a",
        "video/webm" => "webm",
        "audio/webm" => "webm",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/aac" => "aac",
        "video/3gpp" => "3gp",
        "video/x-flv" => "flv",
        "application/x-mpegurl" | "application/vnd.apple.mpegurl" => "m3u8",
        "application/dash+xml" => "mpd",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "text/vtt" => "vtt",
        other => return other.split('/').nth(1).map(str::to_owned),
    };
    Some(ext.into())
}

/// Codecs from a `codecs="..."` string (subset of yt-dlp's `parse_codecs`).
pub fn parse_codecs(codecs: &str) -> (Option<String>, Option<String>, Option<String>) {
    let mut vcodec = None;
    let mut acodec = None;
    let mut dynamic_range = None;
    for codec in codecs.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let base = codec.split('.').next().unwrap_or(codec).to_ascii_lowercase();
        let is_video = matches!(
            base.as_str(),
            "avc1"
                | "avc2"
                | "avc3"
                | "avc4"
                | "vp9"
                | "vp8"
                | "hev1"
                | "hvc1"
                | "av01"
                | "h264"
                | "h265"
                | "theora"
                | "dvh1"
                | "dvhe"
                | "vp09"
                | "vp08"
                | "mp4v"
        );
        let is_audio = matches!(
            base.as_str(),
            "mp4a"
                | "opus"
                | "vorbis"
                | "mp3"
                | "aac"
                | "ac-3"
                | "ec-3"
                | "eac3"
                | "dtsc"
                | "dtse"
                | "dtsh"
                | "dtsl"
                | "flac"
                | "alac"
                | "ac-4"
        );
        if is_video && vcodec.is_none() {
            if base == "vp09" {
                // vp09.02.xx = VP9 profile 2 (HDR)
                if codec.split('.').nth(1) == Some("02") {
                    dynamic_range = Some("HDR10".to_owned());
                }
            } else if base == "av01" {
                if codec.split('.').nth(3).is_some_and(|d| d.starts_with("10") || d == "12") {
                    dynamic_range = Some("HDR10".to_owned());
                }
            } else if base.starts_with("dvh") {
                dynamic_range = Some("DV".to_owned());
            }
            vcodec = Some(codec.to_owned());
        } else if is_audio && acodec.is_none() {
            acodec = Some(codec.to_owned());
        }
    }
    match (&vcodec, &acodec) {
        (Some(_), None) => acodec = Some("none".into()),
        (None, Some(_)) => vcodec = Some("none".into()),
        _ => {}
    }
    (vcodec, acodec, dynamic_range)
}

// ---------------------------------------------------------------- text

/// Decode the common HTML entities.
pub fn unescape_html(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let re = Regex::new(r"&(#x[0-9a-fA-F]+|#[0-9]+|[a-zA-Z]+);").expect("valid regex");
    re.replace_all(s, |c: &regex::Captures| {
        let ent = &c[1];
        let decoded = if let Some(hex) = ent.strip_prefix("#x") {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
        } else if let Some(dec) = ent.strip_prefix('#') {
            dec.parse().ok().and_then(char::from_u32)
        } else {
            match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => None,
            }
        };
        decoded.map(String::from).unwrap_or_else(|| c[0].to_owned())
    })
    .into_owned()
}

/// Shorten to `max` characters, adding `...` (yt-dlp's `truncate_string`).
pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

/// Characters that are not allowed in filenames, and their full-width look-alikes
/// (the same replacements yt-dlp uses).
const FORBIDDEN: &[(char, char)] = &[
    ('/', '⧸'),
    ('\\', '⧹'),
    (':', '：'),
    ('*', '＊'),
    ('?', '？'),
    ('"', '＂'),
    ('<', '＜'),
    ('>', '＞'),
    ('|', '｜'),
];

/// Make a string safe to use as one path component.
///
/// `restricted` limits the result to ASCII without spaces or `&`
/// (yt-dlp's `--restrict-filenames`).
pub fn sanitize_filename(s: &str, restricted: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_control() {
            continue;
        }
        if restricted {
            let mapped = match ch {
                c if c.is_ascii_alphanumeric() || "-_.,+=()[]{}#@".contains(c) => c,
                ' ' | '\t' => '_',
                '&' => '_',
                ':' | '|' | '/' | '\\' => '_',
                c if !c.is_ascii() => deaccent(c).unwrap_or('_'),
                _ => '_',
            };
            out.push(mapped);
        } else if let Some((_, rep)) = FORBIDDEN.iter().find(|(c, _)| *c == ch) {
            out.push(*rep);
        } else {
            out.push(ch);
        }
    }
    if restricted {
        while out.contains("__") {
            out = out.replace("__", "_");
        }
        out = out.trim_matches('_').to_owned();
    }
    // Windows does not allow names ending in dots or spaces.
    let trimmed = out.trim_end_matches(['.', ' ']).trim_start();
    let out = if trimmed.is_empty() { "_".to_owned() } else { trimmed.to_owned() };
    // Avoid names that start with '-' being read as options by other tools.
    match out.strip_prefix('-') {
        Some(rest) => format!("_{rest}"),
        None => out,
    }
}

fn deaccent(c: char) -> Option<char> {
    const MAP: &[(&str, char)] = &[
        ("ÀÁÂÃÄÅàáâãäå", 'a'),
        ("ÈÉÊËèéêë", 'e'),
        ("ÌÍÎÏìíîï", 'i'),
        ("ÒÓÔÕÖØòóôõöø", 'o'),
        ("ÙÚÛÜùúûü", 'u'),
        ("Ññ", 'n'),
        ("Çç", 'c'),
        ("Ýýÿ", 'y'),
    ];
    MAP.iter().find(|(set, _)| set.contains(c)).map(|(_, r)| *r)
}

// ---------------------------------------------------------------- numbers & time

pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `YYYYMMDD` (UTC) for a Unix timestamp.
pub fn date_from_timestamp(ts: i64) -> String {
    let (y, m, d) = civil_from_days(ts.div_euclid(86_400));
    format!("{y:04}{m:02}{d:02}")
}

/// Days since 1970-01-01 to a (year, month, day) date. Howard Hinnant's algorithm.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Parse an ISO-8601 timestamp like `2024-01-02T03:04:05+00:00` to Unix time.
pub fn parse_iso8601(s: &str) -> Option<i64> {
    let re =
        Regex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.\d+)?)?)?(Z|[+-]\d{2}:?\d{2})?$")
            .ok()?;
    let c = re.captures(s.trim())?;
    let num = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
    let (y, mo, d) = (num(1), num(2), num(3));
    let days = days_from_civil(y, mo as u32, d as u32);
    let mut ts = days * 86_400 + num(4) * 3600 + num(5) * 60 + num(6);
    if let Some(tz) = c.get(7).map(|m| m.as_str()).filter(|t| *t != "Z") {
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let digits: String = tz[1..].chars().filter(char::is_ascii_digit).collect();
        let h: i64 = digits.get(0..2)?.parse().ok()?;
        let m: i64 = digits.get(2..4)?.parse().ok()?;
        ts -= sign * (h * 3600 + m * 60);
    }
    Some(ts)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `1.23MiB` style sizes.
pub fn format_bytes(n: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.2}{}", UNITS[i])
}

/// `1:02:03` / `02:03` style durations.
pub fn format_duration(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m:02}:{s:02}") }
}

/// Parse sizes such as `50K`, `4.2M`, `1G` (yt-dlp's `parse_bytes`).
pub fn parse_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let num: f64 = num.parse().ok()?;
    let mult: f64 = match unit.trim().to_ascii_uppercase().trim_end_matches(['B', 'I']) {
        "" => 1.0,
        "K" => 1024.0,
        "M" => 1024f64.powi(2),
        "G" => 1024f64.powi(3),
        "T" => 1024f64.powi(4),
        "P" => 1024f64.powi(5),
        _ => return None,
    };
    Some((num * mult) as u64)
}

/// Encode an integer with a custom alphabet (yt-dlp's `encode_base_n`).
pub fn encode_base_n(mut n: u128, table: &str) -> String {
    let table: Vec<char> = table.chars().collect();
    let base = table.len() as u128;
    if n == 0 {
        return table[0].to_string();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(table[(n % base) as usize]);
        n /= base;
    }
    out.iter().rev().collect()
}

pub fn decode_base_n(s: &str, table: &str) -> Option<u128> {
    let base = table.chars().count() as u128;
    let mut n: u128 = 0;
    for ch in s.chars() {
        let digit = table.chars().position(|c| c == ch)? as u128;
        n = n.checked_mul(base)?.checked_add(digit)?;
    }
    Some(n)
}

// ---------------------------------------------------------------- misc

/// Not cryptographic; only used for request fingerprint noise and cache-busting ids.
pub fn random_u64() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
        ^ COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    // splitmix64
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

pub fn random_string(alphabet: &str, len: usize) -> String {
    let chars: Vec<char> = alphabet.chars().collect();
    (0..len).map(|_| chars[(random_u64() % chars.len() as u64) as usize]).collect()
}

pub fn random_range(min: usize, max: usize) -> usize {
    min + (random_u64() as usize) % (max - min + 1)
}

/// Find an executable on `PATH` (adds `.exe`/`.cmd` on Windows).
pub fn which(name: &str) -> Option<PathBuf> {
    let candidate = PathBuf::from(name);
    if candidate.components().count() > 1 {
        return candidate.is_file().then_some(candidate);
    }
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| e.to_ascii_lowercase())
            .collect()
    } else {
        vec![String::new()]
    };
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Join non-empty parts with a delimiter (yt-dlp's `join_nonempty`).
pub fn join_nonempty<I, S>(parts: I, delim: &str) -> Option<String>
where
    I: IntoIterator<Item = Option<S>>,
    S: AsRef<str>,
{
    let v: Vec<String> = parts.into_iter().flatten().map(|s| s.as_ref().to_owned()).filter(|s| !s.is_empty()).collect();
    (!v.is_empty()).then(|| v.join(delim))
}

/// Return the first regex capture group 1 found in `text`.
pub fn search_regex(text: &str, pattern: &str) -> Option<String> {
    let re = Regex::new(pattern).ok()?;
    re.captures(text).and_then(|c| c.get(1)).map(|m| m.as_str().to_owned())
}

pub fn require<T>(v: Option<T>, what: &str) -> Result<T> {
    v.ok_or_else(|| Error::Extractor(format!("Unable to extract {what}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date_from_timestamp(0), "19700101");
        assert_eq!(date_from_timestamp(1_669_516_858), "20221127");
        assert_eq!(parse_iso8601("2022-11-27T02:40:58+00:00"), Some(1_669_516_858));
        assert_eq!(parse_iso8601("2022-11-26T18:40:58-08:00"), Some(1_669_516_858));
    }

    #[test]
    fn sanitize() {
        assert_eq!(sanitize_filename("a/b:c?", false), "a⧸b：c？");
        assert_eq!(sanitize_filename("Héllo wörld & co", true), "Hello_world_co");
        assert_eq!(sanitize_filename("name. ", false), "name");
    }

    #[test]
    fn codecs() {
        let (v, a, _) = parse_codecs("avc1.64001F, mp4a.40.2");
        assert_eq!(v.as_deref(), Some("avc1.64001F"));
        assert_eq!(a.as_deref(), Some("mp4a.40.2"));
        let (v, a, _) = parse_codecs("opus");
        assert_eq!((v.as_deref(), a.as_deref()), (Some("none"), Some("opus")));
    }

    #[test]
    fn base_n() {
        let table = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let n = decode_base_n("CtqGm4ILqHk", table).unwrap();
        assert_eq!(encode_base_n(n, table), "CtqGm4ILqHk");
    }

    #[test]
    fn json_search() {
        let html = r#"<script>var ytInitialPlayerResponse = {"a": [1, {"b": "}"}]};var x = 1;</script>"#;
        let v = search_json(html, r"ytInitialPlayerResponse\s*=").unwrap();
        assert_eq!(v["a"][1]["b"], "}");
    }

    #[test]
    fn bytes() {
        assert_eq!(parse_bytes("10M"), Some(10 * 1024 * 1024));
        assert_eq!(parse_bytes("512k"), Some(512 * 1024));
        assert_eq!(parse_bytes("1.5KiB"), Some(1536));
    }
}
