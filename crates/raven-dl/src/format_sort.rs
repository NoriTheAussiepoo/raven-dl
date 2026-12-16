//! Format sorting, ported from yt-dlp's `FormatSorter` (`-S` / `--format-sort`).
//!
//! Formats are sorted worst first, best last, exactly like yt-dlp, so that
//! "best" is always the last element.

use std::cmp::Ordering;

use regex::Regex;

use crate::error::{Error, Result};
use crate::info::{Format, Protocol};
use crate::utils::parse_bytes;

/// yt-dlp's default sort order.
pub const DEFAULT_ORDER: &[&str] = &[
    "hidden",
    "aud_or_vid",
    "hasvid",
    "ie_pref",
    "lang",
    "quality",
    "res",
    "fps",
    "hdr:12",
    "vcodec",
    "channels",
    "acodec",
    "size",
    "br",
    "asr",
    "proto",
    "ext",
    "hasaud",
    "source",
    "id",
];

const VCODEC_ORDER: &[Option<&str>] = &[
    Some("av0?1"),
    Some(r"vp0?9\.0?2"),
    Some("vp0?9"),
    Some("[hx]265|he?vc?"),
    Some("[hx]264|avc"),
    Some("vp0?8"),
    Some("mp4v|h263"),
    Some("theora"),
    Some(""),
    None,
    Some("none"),
];
const ACODEC_ORDER: &[Option<&str>] = &[
    Some("[af]lac"),
    Some("wav|aiff"),
    Some("opus"),
    Some("vorbis|ogg"),
    Some("aac"),
    Some("mp?4a?"),
    Some("mp3"),
    Some("ac-?4"),
    Some("e-?a?c-?3"),
    Some("ac-?3"),
    Some("dts"),
    Some(""),
    None,
    Some("none"),
];
const HDR_ORDER: &[Option<&str>] =
    &[Some("dv"), Some("(hdr)?12"), Some(r"(hdr)?10\+"), Some("(hdr)?10"), Some("hlg"), Some(""), Some("sdr"), None];
const PROTO_ORDER: &[Option<&str>] = &[
    Some("(ht|f)tps"),
    Some("(ht|f)tp$"),
    Some("m3u8.*"),
    Some(".*dash"),
    Some("websocket_frag"),
    Some("rtmpe?"),
    Some(""),
    Some("ws|websocket"),
    Some("f4"),
];
const VEXT_ORDER: &[Option<&str>] = &[Some("mp4"), Some("mov"), Some("webm"), Some("flv"), Some(""), Some("none")];
const VEXT_FREE: &[Option<&str>] = &[Some("webm"), Some("mp4"), Some("mov"), Some("flv"), Some(""), Some("none")];
const AEXT_ORDER: &[Option<&str>] =
    &[Some("m4a"), Some("aac"), Some("mp3"), Some("ogg"), Some("opus"), Some("web[am]"), Some(""), Some("none")];
const AEXT_FREE: &[Option<&str>] =
    &[Some("ogg"), Some("opus"), Some("web[am]"), Some("mp3"), Some("m4a"), Some("aac"), Some(""), Some("none")];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// `hidden` / `ie_pref`: extractor preference, -1 when unknown.
    Extractor { max: Option<f64> },
    /// 0 when the codec is not "none", else -1.
    Boolean,
    /// Position in an ordered list of patterns.
    Ordered,
    /// A number; `default` is used when unknown.
    Number { default: Option<f64> },
    /// A size in bytes.
    Bytes,
    /// Compared as text (format_id).
    Text,
}

#[derive(Debug, Clone)]
struct Field {
    name: String,
    kind: Kind,
    reverse: bool,
    closest: bool,
    limit: Option<f64>,
    limit_text: Option<String>,
}

/// One sort key component, mirroring the tuples yt-dlp builds.
#[derive(Debug, Clone, PartialEq)]
enum KeyPart {
    Num(i8, f64, f64),
    Text(String),
    Missing,
}

impl KeyPart {
    fn rank(&self) -> i8 {
        match self {
            KeyPart::Missing => -10,
            KeyPart::Text(_) => 1,
            KeyPart::Num(p, ..) => *p,
        }
    }
}

impl PartialOrd for KeyPart {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        let r = self.rank().cmp(&other.rank());
        if r != Ordering::Equal {
            return Some(r);
        }
        match (self, other) {
            (KeyPart::Num(_, a1, a2), KeyPart::Num(_, b1, b2)) => Some(a1.total_cmp(b1).then_with(|| a2.total_cmp(b2))),
            (KeyPart::Text(a), KeyPart::Text(b)) => Some(a.cmp(b)),
            _ => Some(Ordering::Equal),
        }
    }
}

/// A configured sorter.
#[derive(Debug, Clone)]
pub struct FormatSorter {
    fields: Vec<Field>,
    prefer_free: bool,
}

/// Values of a format as text, as yt-dlp sees them.
fn proto_str(f: &Format) -> &'static str {
    match f.protocol {
        Protocol::Https => {
            if f.url.starts_with("http://") {
                "http"
            } else {
                "https"
            }
        }
        Protocol::M3u8 => "m3u8_native",
    }
}

fn kind_of(name: &str) -> Kind {
    match name {
        "hidden" => Kind::Extractor { max: Some(-1000.0) },
        "ie_pref" => Kind::Extractor { max: None },
        "hasvid" | "hasaud" => Kind::Boolean,
        "vcodec" | "acodec" | "hdr" | "proto" | "vext" | "aext" => Kind::Ordered,
        "lang" | "quality" | "source" => Kind::Number { default: Some(-1.0) },
        "filesize" | "fs_approx" | "size" => Kind::Bytes,
        "id" => Kind::Text,
        _ => Kind::Number { default: None },
    }
}

fn resolve_alias(name: &str) -> &str {
    match name {
        "format_id" => "id",
        "preference" | "extractor" | "extractor_preference" => "ie_pref",
        "language_preference" => "lang",
        "source_preference" => "source",
        "protocol" => "proto",
        "filesize_approx" => "fs_approx",
        "audio_channels" => "channels",
        "dimension" | "resolution" => "res",
        "extension" => "ext",
        "bitrate" => "br",
        "total_bitrate" => "tbr",
        "video_bitrate" => "vbr",
        "audio_bitrate" => "abr",
        "framerate" => "fps",
        "filesize_estimate" => "size",
        "samplerate" => "asr",
        "video_ext" => "vext",
        "audio_ext" => "aext",
        "video_codec" => "vcodec",
        "audio_codec" => "acodec",
        "video" | "has_video" => "hasvid",
        "audio" | "has_audio" => "hasaud",
        other => other,
    }
}

const KNOWN: &[&str] = &[
    "hidden",
    "aud_or_vid",
    "ie_pref",
    "hasvid",
    "hasaud",
    "lang",
    "quality",
    "filesize",
    "fs_approx",
    "id",
    "height",
    "width",
    "fps",
    "channels",
    "tbr",
    "vbr",
    "abr",
    "asr",
    "source",
    "codec",
    "br",
    "size",
    "ext",
    "res",
    "vcodec",
    "acodec",
    "hdr",
    "proto",
    "vext",
    "aext",
];

impl FormatSorter {
    /// Build a sorter from user fields (`-S`), extractor fields and the defaults.
    pub fn new(user: &[String], extractor: &[String], force: bool, prefer_free: bool) -> Result<Self> {
        let mut sorter = Self { fields: Vec::new(), prefer_free };
        let mut items: Vec<String> = vec!["hidden".into(), "aud_or_vid".into()];
        if !force {
            items.push("hasvid".into());
            items.push("ie_pref".into());
        }
        items.extend(user.iter().flat_map(|s| s.split(',').map(str::to_owned)));
        items.extend(extractor.iter().cloned());
        items.extend(DEFAULT_ORDER.iter().map(|s| s.to_string()));

        let re = Regex::new(r"^ *((?P<reverse>\+)?(?P<field>[a-zA-Z0-9_]+)((?P<sep>[~:])(?P<limit>.*?))?)? *$")
            .expect("valid regex");
        for item in items {
            let c = re
                .captures(&item)
                .ok_or_else(|| Error::InvalidInput(format!("Invalid format sort string \"{item}\"")))?;
            let Some(field) = c.name("field") else { continue };
            let field = field.as_str().to_ascii_lowercase();
            let field = resolve_alias(&field).to_owned();
            if !KNOWN.contains(&field.as_str()) {
                return Err(Error::InvalidInput(format!("Unknown format sort field \"{field}\"")));
            }
            let reverse = c.name("reverse").is_some();
            let closest = c.name("sep").map(|m| m.as_str()) == Some("~");
            let limit_text = c.name("limit").map(|m| m.as_str().to_owned());
            let combined: Option<[&str; 2]> = match field.as_str() {
                "ext" => Some(["vext", "aext"]),
                "codec" => Some(["vcodec", "acodec"]),
                _ => None,
            };
            match combined {
                Some(parts) => {
                    let limits: Vec<Option<String>> = match &limit_text {
                        Some(t) => {
                            let v: Vec<&str> = t.split(':').collect();
                            (0..2).map(|i| v.get(i).map(|s| s.to_string())).collect()
                        }
                        None => vec![None, None],
                    };
                    for (i, p) in parts.iter().enumerate() {
                        sorter.add(p, reverse, closest, limits[i].clone());
                    }
                }
                None => sorter.add(&field, reverse, closest, limit_text),
            }
        }
        Ok(sorter)
    }

    fn add(&mut self, name: &str, reverse: bool, closest: bool, limit_text: Option<String>) {
        if self.fields.iter().any(|f| f.name == name) {
            return;
        }
        let kind = kind_of(name);
        let limit = limit_text.as_deref().and_then(|t| self.resolve_limit(name, kind, t));
        self.fields.push(Field {
            name: name.to_owned(),
            kind,
            reverse,
            closest: closest && limit.is_some(),
            limit,
            limit_text,
        });
    }

    fn resolve_limit(&self, name: &str, kind: Kind, text: &str) -> Option<f64> {
        let text = text.to_ascii_lowercase();
        match kind {
            Kind::Bytes => parse_bytes(&text).map(|b| b as f64),
            Kind::Ordered => Some(self.order_position(name, Some(&text))),
            Kind::Text => None,
            _ => text.parse().ok(),
        }
    }

    fn order_list(&self, name: &str) -> (&'static [Option<&'static str>], bool) {
        match name {
            "vcodec" => (VCODEC_ORDER, true),
            "acodec" => (ACODEC_ORDER, true),
            "hdr" => (HDR_ORDER, true),
            "proto" => (PROTO_ORDER, true),
            "vext" => (if self.prefer_free { VEXT_FREE } else { VEXT_ORDER }, false),
            "aext" => (if self.prefer_free { AEXT_FREE } else { AEXT_ORDER }, true),
            _ => (&[], false),
        }
    }

    fn order_position(&self, name: &str, value: Option<&str>) -> f64 {
        let (list, use_regex) = self.order_list(name);
        let len = list.len() as f64;
        let empty_pos = list.iter().position(|x| *x == Some("")).map(|p| p as f64).unwrap_or(len + 1.0);
        match value {
            Some(v) if use_regex => {
                for (i, pat) in list.iter().enumerate() {
                    if let Some(pat) = pat.filter(|p| !p.is_empty()) {
                        if Regex::new(&format!("^(?:{pat})")).is_ok_and(|re| re.is_match(v)) {
                            return len - i as f64;
                        }
                    }
                }
                len - empty_pos
            }
            _ => match list.iter().position(|x| x.map(str::to_owned) == value.map(str::to_owned)) {
                Some(i) => len - i as f64,
                None => len - empty_pos,
            },
        }
    }

    /// Raw value of a field for one format.
    fn raw(&self, f: &Format, name: &str) -> Raw {
        let num = |v: Option<f64>| v.map(Raw::Num).unwrap_or(Raw::None);
        let has_v = f.has_video();
        let has_a = f.has_audio();
        let vbr = if !has_v { Some(0.0) } else { f.vbr.or_else(|| f.tbr.zip(f.abr).map(|(t, a)| t - a)) };
        let abr = if !has_a { Some(0.0) } else { f.abr.or_else(|| f.tbr.zip(f.vbr).map(|(t, v)| t - v)) };
        let tbr = f.tbr.or_else(|| vbr.zip(abr).map(|(v, a)| v + a)).filter(|t| *t != 0.0);
        match name {
            "hidden" | "ie_pref" => num(f.preference.map(f64::from)),
            "aud_or_vid" => Raw::Num(if has_v || has_a { 1.0 } else { 0.0 }),
            "hasvid" => Raw::Num(if has_v { 0.0 } else { -1.0 }),
            "hasaud" => Raw::Num(if has_a { 0.0 } else { -1.0 }),
            "lang" => num(f.language_preference.map(f64::from)),
            "quality" => num(f.quality),
            "source" => num(f.source_preference.map(f64::from)),
            "height" => num(f.height.map(f64::from)),
            "width" => num(f.width.map(f64::from)),
            "res" => {
                let v = [f.height, f.width].into_iter().flatten().filter(|x| *x > 0).min();
                Raw::Num(v.map(f64::from).unwrap_or(0.0))
            }
            "fps" => num(f.fps),
            "channels" => num(f.audio_channels.map(f64::from)),
            "tbr" => num(tbr),
            "vbr" => num(vbr.filter(|v| *v != 0.0 || !has_v)),
            "abr" => num(abr.filter(|a| *a != 0.0 || !has_a)),
            "asr" => num(f.asr.map(f64::from)),
            "br" => num([tbr, vbr, abr].into_iter().flatten().find(|x| *x != 0.0)),
            "filesize" => num(f.filesize.map(|x| x as f64)),
            "fs_approx" => num(f.filesize_approx.map(|x| x as f64)),
            "size" => num(f.filesize.or(f.filesize_approx).map(|x| x as f64)),
            "id" => Raw::Text(f.format_id.to_ascii_lowercase()),
            "vcodec" => Raw::Ord(f.vcodec.as_ref().map(|s| s.to_ascii_lowercase())),
            "acodec" => Raw::Ord(f.acodec.as_ref().map(|s| s.to_ascii_lowercase())),
            "hdr" => Raw::Ord(f.dynamic_range.as_ref().map(|s| s.to_ascii_lowercase())),
            "proto" => Raw::Ord(Some(proto_str(f).to_owned())),
            "vext" => Raw::Ord(Some(if has_v { f.ext.to_ascii_lowercase() } else { "none".into() })),
            "aext" => Raw::Ord(Some(if !has_v && has_a { f.ext.to_ascii_lowercase() } else { "none".into() })),
            _ => Raw::None,
        }
    }

    fn key_part(&self, f: &Format, field: &Field) -> KeyPart {
        let raw = self.raw(f, &field.name);
        let value: Option<f64> = match (field.kind, raw) {
            (Kind::Extractor { max }, Raw::Num(v)) => Some(if max.is_some_and(|m| v >= m) { -1.0 } else { v }),
            (Kind::Extractor { .. }, _) => Some(-1.0),
            (Kind::Ordered, Raw::Ord(v)) => Some(self.order_position(&field.name, v.as_deref())),
            (Kind::Text, Raw::Text(s)) => return KeyPart::Text(s),
            (Kind::Text, _) => return KeyPart::Missing,
            (Kind::Number { default }, Raw::Num(v)) => Some(v).or(default),
            (Kind::Number { default }, _) => default,
            (_, Raw::Num(v)) => Some(v),
            _ => None,
        };
        let Some(value) = value else { return KeyPart::Missing };
        match field.limit {
            Some(limit) if field.closest => {
                KeyPart::Num(0, -(value - limit).abs(), if field.reverse { value - limit } else { limit - value })
            }
            limit => {
                if !field.reverse && limit.is_none_or(|l| value <= l) {
                    KeyPart::Num(0, value, 0.0)
                } else if limit.is_none_or(|l| (field.reverse && value == l) || value > l) {
                    KeyPart::Num(0, -value, 0.0)
                } else {
                    KeyPart::Num(-1, value, 0.0)
                }
            }
        }
    }

    fn compare(&self, a: &Format, b: &Format) -> Ordering {
        for field in &self.fields {
            let ka = self.key_part(a, field);
            let kb = self.key_part(b, field);
            match ka.partial_cmp(&kb) {
                Some(Ordering::Equal) | None => continue,
                Some(o) => return o,
            }
        }
        Ordering::Equal
    }

    /// Sort worst → best (stable).
    pub fn sort(&self, formats: &mut [Format]) {
        formats.sort_by(|a, b| self.compare(a, b));
    }

    /// Human readable order, for `--verbose`.
    pub fn describe(&self) -> String {
        self.fields
            .iter()
            .filter(|f| f.name != "hidden" && f.name != "aud_or_vid")
            .map(|f| {
                let mut s = String::new();
                if f.reverse {
                    s.push('+');
                }
                s.push_str(&f.name);
                if let Some(t) = &f.limit_text {
                    s.push(if f.closest { '~' } else { ':' });
                    s.push_str(t);
                }
                s
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

enum Raw {
    Num(f64),
    Text(String),
    Ord(Option<String>),
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(id: &str, h: Option<u32>, v: &str, a: &str, tbr: f64) -> Format {
        Format {
            format_id: id.into(),
            url: "https://x/y".into(),
            ext: if v == "none" { "m4a".into() } else { "mp4".into() },
            height: h,
            width: h.map(|h| h * 16 / 9),
            vcodec: Some(v.into()),
            acodec: Some(a.into()),
            tbr: Some(tbr),
            ..Default::default()
        }
    }

    #[test]
    fn best_is_last() {
        let s = FormatSorter::new(&[], &[], false, false).unwrap();
        let mut f = vec![
            fmt("1080", Some(1080), "avc1", "none", 3000.0),
            fmt("audio", None, "none", "mp4a.40.2", 128.0),
            fmt("360", Some(360), "avc1", "mp4a", 500.0),
            fmt("720", Some(720), "vp9", "none", 1500.0),
        ];
        s.sort(&mut f);
        let ids: Vec<_> = f.iter().map(|f| f.format_id.as_str()).collect();
        // Formats with video beat audio-only; then resolution decides.
        assert_eq!(ids, ["audio", "360", "720", "1080"]);
    }

    #[test]
    fn limit_res() {
        let s = FormatSorter::new(&["res:720".into()], &[], false, false).unwrap();
        let mut f = vec![
            fmt("1080", Some(1080), "avc1", "none", 3000.0),
            fmt("720", Some(720), "avc1", "none", 1500.0),
            fmt("480", Some(480), "avc1", "none", 800.0),
        ];
        s.sort(&mut f);
        assert_eq!(f.last().unwrap().format_id, "720");
    }

    #[test]
    fn codec_order() {
        let s = FormatSorter::new(&[], &[], false, false).unwrap();
        let mut f = vec![
            fmt("avc", Some(1080), "avc1.640028", "none", 1.0),
            fmt("av1", Some(1080), "av01.0.08M.08", "none", 1.0),
        ];
        s.sort(&mut f);
        assert_eq!(f.last().unwrap().format_id, "av1");
    }
}
