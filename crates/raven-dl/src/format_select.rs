//! The `-f` format selector language, ported from yt-dlp.
//!
//! Supported: `best`/`b`, `worst`/`w`, `bv`, `ba`, `bv*`, `ba*`, `wv`, `wa`, `.N` indexes,
//! `all`, `mergeall`, format ids, extensions (`mp4`, `m4a`...), `a+b` merges,
//! `a/b` fallbacks, `a,b` multiple downloads, `( )` groups and `[filters]`.

use crate::error::{Error, Result};
use crate::info::Format;
use crate::utils::parse_bytes;

const VIDEO_EXTS: &[&str] = &["mp4", "flv", "webm", "3gp"];
const AUDIO_EXTS: &[&str] = &["m4a", "aac", "mp3", "ogg", "opus", "wav", "flac"];

/// The result of selection: one download. Several formats mean "download and merge".
#[derive(Debug, Clone)]
pub struct Selection {
    pub formats: Vec<Format>,
}

impl Selection {
    pub fn format_id(&self) -> String {
        self.formats.iter().map(|f| f.format_id.as_str()).collect::<Vec<_>>().join("+")
    }

    pub fn is_merge(&self) -> bool {
        self.formats.len() > 1
    }

    /// Video stream of a merge, or the only format.
    pub fn primary(&self) -> &Format {
        self.formats.iter().find(|f| f.has_video()).unwrap_or(&self.formats[0])
    }

    /// A combined view of all formats, used for filters and templates.
    pub fn combined(&self, merge_ext: &str) -> Format {
        if self.formats.len() == 1 {
            return self.formats[0].clone();
        }
        let v = self.formats.iter().find(|f| f.has_video());
        let a = self.formats.iter().find(|f| f.has_audio());
        let mut out = v.or(a).cloned().unwrap_or_default();
        out.format_id = self.format_id();
        out.ext = merge_ext.to_owned();
        out.url = String::new();
        out.acodec = a.and_then(|a| a.acodec.clone());
        out.vcodec = v.and_then(|v| v.vcodec.clone());
        out.abr = a.and_then(|a| a.abr);
        out.asr = a.and_then(|a| a.asr);
        out.audio_channels = a.and_then(|a| a.audio_channels);
        out.vbr = v.and_then(|v| v.vbr);
        out.tbr = {
            let sum: f64 = self.formats.iter().filter_map(|f| f.tbr).sum();
            (sum > 0.0).then_some(sum)
        };
        let sizes: Option<u64> = self.formats.iter().map(|f| f.filesize).sum();
        out.filesize = sizes;
        out.filesize_approx = self.formats.iter().map(|f| f.size_hint()).sum();
        out.format_note = None;
        out.language = a.and_then(|a| a.language.clone()).or(out.language);
        out
    }
}

/// Pick the extension for merging `formats` (yt-dlp's `get_compatible_ext`, simplified).
pub fn merge_ext(formats: &[Format], preferred: Option<&str>) -> String {
    if let Some(p) = preferred {
        // "--merge-output-format mp4/mkv" means "mp4 if possible, else mkv".
        let choices: Vec<&str> = p.split('/').collect();
        for c in &choices {
            if compatible(formats, c) {
                return (*c).to_owned();
            }
        }
        return choices.last().copied().unwrap_or("mkv").to_owned();
    }
    for c in ["mp4", "webm"] {
        if compatible(formats, c) {
            return c.to_owned();
        }
    }
    "mkv".to_owned()
}

fn compatible(formats: &[Format], container: &str) -> bool {
    let mp4_like = ["mp4", "m4a", "m4v", "mov", "m4b", "mp3", "aac"];
    let webm_like = ["webm", "weba", "opus", "ogg"];
    match container {
        "mp4" | "mov" => formats.iter().all(|f| {
            mp4_like.contains(&f.ext.as_str())
                && f.vcodec.as_deref().is_none_or(|c| !c.starts_with("vp8") && !c.starts_with("theora"))
        }),
        "webm" => formats.iter().all(|f| {
            webm_like.contains(&f.ext.as_str())
                && f.vcodec.as_deref().is_none_or(|c| c == "none" || c.starts_with("vp") || c.starts_with("av01"))
                && f.acodec.as_deref().is_none_or(|c| c == "none" || c.starts_with("opus") || c.starts_with("vorbis"))
        }),
        "mkv" | "avi" | "flv" => true,
        _ => false,
    }
}

// ---------------------------------------------------------------- AST

#[derive(Debug, Clone)]
enum Node {
    Single(String, Vec<Filter>),
    Group(Box<Node>, Vec<Filter>),
    Merge(Box<Node>, Box<Node>),
    Fallback(Vec<Node>),
    Multiple(Vec<Node>),
}

#[derive(Debug, Clone)]
struct Filter {
    key: String,
    op: Op,
    negate: bool,
    allow_none: bool,
    value: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Op {
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    StartsWith,
    EndsWith,
    Contains,
    Regex,
}

const NUMERIC_KEYS: &[&str] = &[
    "width",
    "height",
    "tbr",
    "abr",
    "vbr",
    "asr",
    "filesize",
    "filesize_approx",
    "fps",
    "audio_channels",
    "aspect_ratio",
];
const STRING_KEYS: &[&str] = &[
    "ext",
    "acodec",
    "vcodec",
    "container",
    "protocol",
    "format_id",
    "language",
    "dynamic_range",
    "format_note",
    "url",
];

impl Filter {
    fn parse(text: &str) -> Result<Filter> {
        let text = text.trim();
        let ops = [
            ("<=", Op::Le),
            (">=", Op::Ge),
            ("!=", Op::Ne),
            ("^=", Op::StartsWith),
            ("$=", Op::EndsWith),
            ("*=", Op::Contains),
            ("~=", Op::Regex),
            ("<", Op::Lt),
            (">", Op::Gt),
            ("=", Op::Eq),
        ];
        let key_end = text
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .ok_or_else(|| Error::FormatSelection(format!("Invalid filter specification \"{text}\"")))?;
        let key = text[..key_end].to_owned();
        let mut rest = text[key_end..].trim_start();
        let mut negate = false;
        if rest.starts_with('!') && !rest.starts_with("!=") {
            negate = true;
            rest = &rest[1..];
        }
        let (op_str, op) = ops
            .iter()
            .find(|(s, _)| rest.starts_with(s))
            .ok_or_else(|| Error::FormatSelection(format!("Invalid filter specification \"{text}\"")))?;
        rest = &rest[op_str.len()..];
        let allow_none = rest.starts_with('?');
        if allow_none {
            rest = &rest[1..];
        }
        let value = rest.trim().trim_matches(|c| c == '"' || c == '\'').to_owned();
        if !NUMERIC_KEYS.contains(&key.as_str()) && !STRING_KEYS.contains(&key.as_str()) {
            return Err(Error::FormatSelection(format!("Unknown filter field \"{key}\"")));
        }
        Ok(Filter { key, op: *op, negate, allow_none, value })
    }

    fn matches(&self, f: &Format) -> bool {
        let result = if NUMERIC_KEYS.contains(&self.key.as_str()) {
            let actual: Option<f64> = match self.key.as_str() {
                "width" => f.width.map(f64::from),
                "height" => f.height.map(f64::from),
                "tbr" => f.tbr,
                "abr" => f.abr,
                "vbr" => f.vbr,
                "asr" => f.asr.map(f64::from),
                "filesize" => f.filesize.map(|x| x as f64),
                "filesize_approx" => f.filesize_approx.or(f.filesize).map(|x| x as f64),
                "fps" => f.fps,
                "audio_channels" => f.audio_channels.map(f64::from),
                "aspect_ratio" => f.width.zip(f.height).map(|(w, h)| f64::from(w) / f64::from(h.max(1))),
                _ => None,
            };
            let wanted = self.value.parse::<f64>().ok().or_else(|| parse_bytes(&self.value).map(|b| b as f64));
            match (actual, wanted) {
                (None, _) => return self.allow_none,
                (_, None) => false,
                (Some(a), Some(w)) => match self.op {
                    Op::Lt => a < w,
                    Op::Le => a <= w,
                    Op::Gt => a > w,
                    Op::Ge => a >= w,
                    Op::Eq => a == w,
                    Op::Ne => a != w,
                    _ => false,
                },
            }
        } else {
            let actual: Option<String> = match self.key.as_str() {
                "ext" => Some(f.ext.clone()),
                "acodec" => f.acodec.clone(),
                "vcodec" => f.vcodec.clone(),
                "container" => f.container.clone(),
                "protocol" => Some(match f.protocol {
                    crate::info::Protocol::Https => "https".to_owned(),
                    crate::info::Protocol::M3u8 => "m3u8_native".to_owned(),
                }),
                "format_id" => Some(f.format_id.clone()),
                "language" => f.language.clone(),
                "dynamic_range" => f.dynamic_range.clone(),
                "format_note" => f.format_note.clone(),
                "url" => Some(f.url.clone()),
                _ => None,
            };
            let Some(a) = actual else { return self.allow_none };
            let w = &self.value;
            match self.op {
                Op::Eq => &a == w,
                Op::Ne => &a != w,
                Op::StartsWith => a.starts_with(w.as_str()),
                Op::EndsWith => a.ends_with(w.as_str()),
                Op::Contains => a.contains(w.as_str()),
                Op::Regex => regex::Regex::new(w).is_ok_and(|re| re.is_match(&a)),
                _ => false,
            }
        };
        result != self.negate
    }
}

// ---------------------------------------------------------------- parser

struct Parser<'a> {
    s: &'a [u8],
    pos: usize,
    src: &'a str,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|c| c == b' ') {
            self.pos += 1;
        }
    }

    fn err(&self, msg: &str) -> Error {
        Error::FormatSelection(format!("Invalid format specification \"{}\": {msg} at position {}", self.src, self.pos))
    }

    // multiple := fallback (',' fallback)*
    fn multiple(&mut self) -> Result<Node> {
        let mut items = vec![self.fallback()?];
        loop {
            self.skip_ws();
            if self.peek() == Some(b',') {
                self.pos += 1;
                items.push(self.fallback()?);
            } else {
                break;
            }
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { Node::Multiple(items) })
    }

    // fallback := merge ('/' merge)*
    fn fallback(&mut self) -> Result<Node> {
        let mut items = vec![self.merge()?];
        loop {
            self.skip_ws();
            if self.peek() == Some(b'/') {
                self.pos += 1;
                items.push(self.merge()?);
            } else {
                break;
            }
        }
        Ok(if items.len() == 1 { items.pop().unwrap() } else { Node::Fallback(items) })
    }

    // merge := atom ('+' atom)*
    fn merge(&mut self) -> Result<Node> {
        let mut node = self.atom()?;
        loop {
            self.skip_ws();
            if self.peek() == Some(b'+') {
                self.pos += 1;
                let rhs = self.atom()?;
                node = Node::Merge(Box::new(node), Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(node)
    }

    fn filters(&mut self) -> Result<Vec<Filter>> {
        let mut out = Vec::new();
        while self.peek() == Some(b'[') {
            let start = self.pos + 1;
            let end = self.src[start..].find(']').ok_or_else(|| self.err("unclosed '['"))? + start;
            out.push(Filter::parse(&self.src[start..end])?);
            self.pos = end + 1;
        }
        Ok(out)
    }

    fn atom(&mut self) -> Result<Node> {
        self.skip_ws();
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let inner = self.multiple()?;
            self.skip_ws();
            if self.peek() != Some(b')') {
                return Err(self.err("expected ')'"));
            }
            self.pos += 1;
            let filters = self.filters()?;
            return Ok(Node::Group(Box::new(inner), filters));
        }
        let start = self.pos;
        while let Some(c) = self.peek() {
            if matches!(c, b'/' | b'+' | b',' | b'(' | b')' | b'[' | b' ') {
                break;
            }
            self.pos += 1;
        }
        let name = self.src[start..self.pos].to_owned();
        let filters = self.filters()?;
        if name.is_empty() && filters.is_empty() {
            return Err(self.err("expected a format name"));
        }
        // A bare filter means "best format matching it" (yt-dlp behaviour).
        let name = if name.is_empty() { "best".to_owned() } else { name };
        Ok(Node::Single(name, filters))
    }
}

/// A parsed `-f` expression.
#[derive(Debug, Clone)]
pub struct FormatSelector {
    root: Node,
}

impl FormatSelector {
    pub fn parse(spec: &str) -> Result<Self> {
        let mut p = Parser { s: spec.as_bytes(), pos: 0, src: spec };
        let root = p.multiple()?;
        p.skip_ws();
        if p.pos != spec.len() {
            return Err(p.err("unexpected character"));
        }
        Ok(Self { root })
    }

    /// Run the selector. `formats` must be sorted worst → best.
    pub fn select(&self, formats: &[Format]) -> Vec<Selection> {
        let ctx = Ctx { incomplete: formats.iter().all(|f| !f.has_video()) || formats.iter().all(|f| !f.has_audio()) };
        eval(&self.root, formats, &ctx).into_iter().map(|formats| Selection { formats }).collect()
    }
}

struct Ctx {
    incomplete: bool,
}

fn eval(node: &Node, formats: &[Format], ctx: &Ctx) -> Vec<Vec<Format>> {
    match node {
        Node::Single(name, filters) => {
            let filtered: Vec<Format> =
                formats.iter().filter(|f| filters.iter().all(|flt| flt.matches(f))).cloned().collect();
            select_single(name, &filtered, ctx)
        }
        Node::Group(inner, filters) => eval(inner, formats, ctx)
            .into_iter()
            .filter(|sel| {
                let combined = Selection { formats: sel.clone() }.combined("mkv");
                filters.iter().all(|f| f.matches(&combined))
            })
            .collect(),
        Node::Fallback(items) => {
            for item in items {
                let r = eval(item, formats, ctx);
                if !r.is_empty() {
                    return r;
                }
            }
            vec![]
        }
        Node::Multiple(items) => items.iter().flat_map(|i| eval(i, formats, ctx)).collect(),
        Node::Merge(a, b) => {
            let left = eval(a, formats, ctx);
            let right = eval(b, formats, ctx);
            let mut out = Vec::new();
            for l in &left {
                for r in &right {
                    out.push(merge_streams(l.iter().chain(r.iter()).cloned().collect()));
                }
            }
            out
        }
    }
}

/// Drop extra video/audio streams like yt-dlp does without `--video-multistreams`.
fn merge_streams(list: Vec<Format>) -> Vec<Format> {
    let mut have_video = false;
    let mut have_audio = false;
    let mut out = Vec::new();
    for f in list {
        if !f.has_video() && !f.has_audio() {
            continue;
        }
        if (f.has_video() && have_video) || (f.has_audio() && have_audio) {
            continue;
        }
        have_video |= f.has_video();
        have_audio |= f.has_audio();
        out.push(f);
    }
    out
}

fn select_single(name: &str, formats: &[Format], ctx: &Ctx) -> Vec<Vec<Format>> {
    let single = |f: &Format| vec![vec![f.clone()]];
    match name {
        "all" => return formats.iter().rev().map(|f| vec![f.clone()]).collect(),
        "mergeall" => {
            let merged: Vec<Format> = formats.iter().rev().cloned().collect();
            return if merged.is_empty() { vec![] } else { vec![merged] };
        }
        _ => {}
    }
    let re = regex::Regex::new(r"^(?P<bw>best|worst|b|w)(?P<type>video|audio|v|a)?(?P<mod>\*)?(?:\.(?P<n>[1-9]\d*))?$")
        .expect("valid regex");
    if let Some(c) = re.captures(name) {
        let best = c["bw"].starts_with('b');
        let kind = c.name("type").map(|m| &m.as_str()[..1]);
        let star = c.name("mod").is_some();
        let n: usize = c.name("n").and_then(|m| m.as_str().parse().ok()).unwrap_or(1);
        let pred: Box<dyn Fn(&Format) -> bool> = match (kind, star) {
            (None, true) => Box::new(|f: &Format| f.has_video() || f.has_audio()),
            (None, false) => Box::new(|f: &Format| f.has_video() && f.has_audio()),
            (Some("v"), true) => Box::new(|f: &Format| f.has_video()),
            (Some("v"), false) => Box::new(|f: &Format| f.has_video() && !f.has_audio()),
            (Some(_), true) => Box::new(|f: &Format| f.has_audio()),
            (Some(_), false) => Box::new(|f: &Format| f.has_audio() && !f.has_video()),
        };
        let mut matches: Vec<&Format> = formats.iter().filter(|f| pred(f)).collect();
        if matches.is_empty() && kind.is_none() && !star && ctx.incomplete {
            matches = formats.iter().collect();
        }
        if best {
            matches.reverse();
        }
        return matches.get(n - 1).map(|f| single(f)).unwrap_or_default();
    }
    let pick = |pred: &dyn Fn(&Format) -> bool| -> Vec<Vec<Format>> {
        formats.iter().rev().find(|f| pred(f)).map(&single).unwrap_or_default()
    };
    if AUDIO_EXTS.contains(&name) {
        return pick(&|f| f.ext == name && f.has_audio());
    }
    if VIDEO_EXTS.contains(&name) {
        return pick(&|f| f.ext == name && f.has_audio() && f.has_video());
    }
    pick(&|f| f.format_id == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(id: &str, h: Option<u32>, v: &str, a: &str, ext: &str) -> Format {
        Format {
            format_id: id.into(),
            ext: ext.into(),
            height: h,
            vcodec: Some(v.into()),
            acodec: Some(a.into()),
            ..Default::default()
        }
    }

    fn formats() -> Vec<Format> {
        // Already sorted worst -> best.
        vec![
            f("140", None, "none", "mp4a", "m4a"),
            f("251", None, "none", "opus", "webm"),
            f("18", Some(360), "avc1", "mp4a", "mp4"),
            f("136", Some(720), "avc1", "none", "mp4"),
            f("137", Some(1080), "avc1", "none", "mp4"),
        ]
    }

    fn ids(sel: &[Selection]) -> Vec<String> {
        sel.iter().map(|s| s.format_id()).collect()
    }

    #[test]
    fn default_selector() {
        let s = FormatSelector::parse("bv*+ba/b").unwrap();
        assert_eq!(ids(&s.select(&formats())), ["137+251"]);
    }

    #[test]
    fn best_combined() {
        assert_eq!(ids(&FormatSelector::parse("b").unwrap().select(&formats())), ["18"]);
    }

    #[test]
    fn filters_and_fallback() {
        let s = FormatSelector::parse("bv[height<=720]+ba[ext=m4a]/b").unwrap();
        assert_eq!(ids(&s.select(&formats())), ["136+140"]);
        let s = FormatSelector::parse("bv[height>2000]+ba/18").unwrap();
        assert_eq!(ids(&s.select(&formats())), ["18"]);
    }

    #[test]
    fn multiple_and_ids() {
        let s = FormatSelector::parse("137,ba.2, m4a").unwrap();
        assert_eq!(ids(&s.select(&formats())), ["137", "140", "140"]);
    }

    #[test]
    fn combined_plus_audio_drops_extra_audio() {
        let s = FormatSelector::parse("18+ba").unwrap();
        assert_eq!(ids(&s.select(&formats())), ["18"]);
    }

    #[test]
    fn merge_extension() {
        let fm = formats();
        assert_eq!(merge_ext(&[fm[4].clone(), fm[0].clone()], None), "mp4");
        assert_eq!(merge_ext(&[fm[4].clone(), fm[1].clone()], None), "mkv");
        assert_eq!(merge_ext(&[fm[4].clone(), fm[1].clone()], Some("mp4/mkv")), "mkv");
    }
}
