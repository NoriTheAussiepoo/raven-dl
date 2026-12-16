//! `--yt-dlp` mode: read the command line exactly like yt-dlp does.
//!
//! The option table (`data/ytdlp-options.json`) is generated from yt-dlp's own
//! optparse definitions by `scripts/dump_ytdlp_options.py`, so every yt-dlp
//! option is recognised, abbreviations and short-flag clusters included.
//! Options Raven implements are mapped onto [`Options`]; the rest produce a
//! warning and are ignored.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use raven_dl::ffmpeg::AudioFormat;
use raven_dl::jsc::{RuntimeChoice, RuntimeKind};
use raven_dl::options::parse_extractor_args;
use raven_dl::{Options, PrintWhen};

use crate::native::{apply_paths, parse_size, print_when};
use crate::settings::{GlobalFlags, Settings};

const TABLE: &str = include_str!("../data/ytdlp-options.json");

#[derive(Debug, Deserialize)]
pub struct Spec {
    pub group: String,
    pub names: Vec<String>,
    pub dest: Option<String>,
    pub action: String,
    pub takes_value: bool,
    pub nargs: Option<u32>,
    pub metavar: Option<String>,
    #[serde(rename = "const")]
    pub konst: Value,
    pub callback: Option<String>,
    #[serde(default)]
    pub callback_kwargs: Map<String, Value>,
    pub help: Option<String>,
}

impl Spec {
    fn nargs(&self) -> usize {
        self.nargs.unwrap_or(1).max(1) as usize
    }
}

pub fn table() -> &'static [Spec] {
    static T: OnceLock<Vec<Spec>> = OnceLock::new();
    T.get_or_init(|| serde_json::from_str(TABLE).expect("valid yt-dlp option table"))
}

/// The result of parsing: option values by `dest`, positional args, and which options were used.
#[derive(Debug, Default)]
pub struct Parsed {
    pub values: HashMap<String, Value>,
    pub positional: Vec<String>,
    /// (option string as typed, spec index), in order.
    pub used: Vec<(String, usize)>,
    pub notes: Vec<String>,
}

impl Parsed {
    fn get(&self, dest: &str) -> Option<&Value> {
        self.values.get(dest)
    }
    fn flag(&self, dest: &str) -> Option<bool> {
        match self.get(dest)? {
            Value::Bool(b) => Some(*b),
            Value::Null => Some(false),
            _ => Some(true),
        }
    }
    fn string(&self, dest: &str) -> Option<String> {
        match self.get(dest)? {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
    fn list(&self, dest: &str) -> Vec<String> {
        match self.get(dest) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        }
    }
    fn dict(&self, dest: &str) -> BTreeMap<String, Value> {
        match self.get(dest) {
            Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            _ => BTreeMap::new(),
        }
    }
}

/// Resolve `--name` like optparse: an exact match, or a unique prefix.
fn match_long(name: &str) -> anyhow::Result<usize> {
    let t = table();
    let mut candidates: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, s) in t.iter().enumerate() {
        for n in s.names.iter().filter(|n| n.starts_with("--")) {
            if n == name {
                return Ok(i);
            }
            if n.starts_with(name) {
                candidates.insert(n.as_str(), i);
            }
        }
    }
    let distinct: BTreeSet<usize> = candidates.values().copied().collect();
    match distinct.len() {
        0 => bail!("no such option: {name}"),
        1 => Ok(*distinct.iter().next().unwrap()),
        _ => {
            let names: Vec<&str> = candidates.keys().copied().collect();
            bail!("ambiguous option: {name} (could be {})", names.join(", "))
        }
    }
}

fn match_short(c: char) -> anyhow::Result<usize> {
    let want = format!("-{c}");
    table().iter().position(|s| s.names.contains(&want)).ok_or_else(|| anyhow!("no such option: {want}"))
}

fn preset(name: &str) -> Option<Vec<&'static str>> {
    Some(match name {
        "mp3" => vec!["-f", "ba[acodec^=mp3]/ba/b", "-x", "--audio-format", "mp3"],
        "aac" => vec!["-f", "ba[acodec^=aac]/ba[acodec^=mp4a.40.]/ba/b", "-x", "--audio-format", "aac"],
        "mp4" => vec![
            "--merge-output-format",
            "mp4",
            "--remux-video",
            "mp4",
            "-S",
            "vcodec:h264,lang,quality,res,fps,hdr:12,acodec:aac",
        ],
        "mkv" => vec!["--merge-output-format", "mkv", "--remux-video", "mkv"],
        "sleep" => vec![
            "--sleep-subtitles",
            "5",
            "--sleep-requests",
            "0.75",
            "--sleep-interval",
            "10",
            "--max-sleep-interval",
            "20",
        ],
        _ => return None,
    })
}

/// Parse yt-dlp style arguments.
pub fn parse(args: Vec<String>) -> anyhow::Result<Parsed> {
    let t = table();
    let mut p = Parsed::default();
    let mut args: Vec<String> = args;
    let mut i = 0;
    let mut alias_depth = 0;
    while i < args.len() {
        let a = args[i].clone();
        i += 1;
        if a == "--" {
            p.positional.extend(args[i..].iter().cloned());
            break;
        }
        if let Some(body) = a.strip_prefix("--") {
            let (name, inline) = match body.split_once('=') {
                Some((n, v)) => (format!("--{n}"), Some(v.to_owned())),
                None => (a.clone(), None),
            };
            let idx = match_long(&name)?;
            let spec = &t[idx];
            let values = if spec.takes_value {
                let n = spec.nargs();
                let mut vals = Vec::with_capacity(n);
                if let Some(v) = inline {
                    vals.push(v);
                }
                while vals.len() < n {
                    let v = args.get(i).ok_or_else(|| {
                        anyhow!(
                            "{name} option requires {}",
                            if n == 1 { "an argument".into() } else { format!("{n} arguments") }
                        )
                    })?;
                    vals.push(v.clone());
                    i += 1;
                }
                vals
            } else {
                if inline.is_some() {
                    bail!("{name} option does not take a value");
                }
                Vec::new()
            };
            apply(&mut p, idx, &name, values, &mut args, i, &mut alias_depth)?;
        } else if a.len() > 1 && a.starts_with('-') {
            let chars: Vec<char> = a.chars().skip(1).collect();
            let mut j = 0;
            while j < chars.len() {
                let c = chars[j];
                j += 1;
                let idx = match_short(c)?;
                let spec = &t[idx];
                let opt = format!("-{c}");
                if spec.takes_value {
                    let n = spec.nargs();
                    let mut vals = Vec::with_capacity(n);
                    if j < chars.len() {
                        vals.push(chars[j..].iter().collect());
                    }
                    while vals.len() < n {
                        let v = args.get(i).ok_or_else(|| anyhow!("{opt} option requires an argument"))?;
                        vals.push(v.clone());
                        i += 1;
                    }
                    apply(&mut p, idx, &opt, vals, &mut args, i, &mut alias_depth)?;
                    break;
                }
                apply(&mut p, idx, &opt, Vec::new(), &mut args, i, &mut alias_depth)?;
            }
        } else {
            p.positional.push(a);
        }
    }
    Ok(p)
}

fn kw<'a>(spec: &'a Spec, key: &str) -> Option<&'a Value> {
    spec.callback_kwargs.get(key)
}

fn apply(
    p: &mut Parsed,
    idx: usize,
    opt: &str,
    values: Vec<String>,
    args: &mut Vec<String>,
    next: usize,
    alias_depth: &mut usize,
) -> anyhow::Result<()> {
    let spec = &table()[idx];
    p.used.push((opt.to_owned(), idx));
    let dest = spec.dest.clone().unwrap_or_default();
    let one = || values.first().cloned().unwrap_or_default();
    match spec.action.as_str() {
        "store_true" => {
            p.values.insert(dest, Value::Bool(true));
        }
        "store_false" => {
            p.values.insert(dest, Value::Bool(false));
        }
        "store_const" => {
            p.values.insert(dest, spec.konst.clone());
        }
        "store" => {
            let v = if values.len() > 1 { json!(values) } else { Value::String(one()) };
            p.values.insert(dest, v);
        }
        "append" => {
            let v = if values.len() > 1 { json!(values) } else { Value::String(one()) };
            match p.values.entry(dest).or_insert_with(|| json!([])) {
                Value::Array(a) => a.push(v),
                other => *other = json!([v]),
            }
        }
        "version" => {
            p.values.insert("_version".into(), Value::Bool(true));
        }
        "callback" => match spec.callback.as_deref().unwrap_or("") {
            "_deprecated_option_callback" => {
                p.notes.push(format!("{opt} is deprecated in yt-dlp and is ignored"));
            }
            "_list_from_options_callback" => {
                let delim = match kw(spec, "delim") {
                    Some(Value::Null) => None,
                    Some(Value::String(d)) => Some(d.clone()),
                    _ => Some(",".into()),
                };
                let new: Vec<Value> = match &delim {
                    None => vec![one().trim().to_owned()],
                    Some(d) => one().split(d.as_str()).map(|s| s.trim().to_owned()).collect(),
                }
                .into_iter()
                .filter(|s| !s.is_empty())
                .map(Value::String)
                .collect();
                let append = kw(spec, "append").cloned().unwrap_or(Value::Bool(true));
                let current: Vec<Value> = match p.values.get(&dest) {
                    Some(Value::Array(a)) if append != Value::Bool(false) => a.clone(),
                    _ => Vec::new(),
                };
                let merged = if append == json!(-1) { [new, current].concat() } else { [current, new].concat() };
                p.values.insert(dest, Value::Array(merged));
            }
            "_set_from_options_callback" => {
                let mut current: Vec<Value> = match p.values.get(&dest) {
                    Some(Value::Array(a)) => a.clone(),
                    _ => Vec::new(),
                };
                for v in one().split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
                    if let Some(neg) = v.strip_prefix('-') {
                        current.retain(|c| c.as_str() != Some(neg));
                    } else if !current.iter().any(|c| c.as_str() == Some(v.as_str())) {
                        current.push(Value::String(v));
                    }
                }
                p.values.insert(dest, Value::Array(current));
            }
            "_dict_from_options_callback" => dict_callback(p, spec, opt, &dest, values)?,
            "<lambda>" => {
                // --write-thumbnail
                p.values.insert(dest, Value::Bool(true));
            }
            "_preset_alias_callback" => {
                let name = one();
                let expansion = preset(&name)
                    .ok_or_else(|| anyhow!("Unknown preset alias: {name} (choose from mp3, aac, mp4, mkv, sleep)"))?;
                *alias_depth += 1;
                if *alias_depth > 100 {
                    bail!("too many preset aliases");
                }
                for (k, e) in expansion.into_iter().enumerate() {
                    args.insert(next + k, e.to_owned());
                }
            }
            "_create_alias" => {
                p.notes.push(format!("{opt} (custom aliases) is not supported by Raven and was ignored"));
            }
            other => bail!("internal: unknown callback {other} for {opt}"),
        },
        other => bail!("internal: unknown action {other} for {opt}"),
    }
    Ok(())
}

fn dict_callback(p: &mut Parsed, spec: &Spec, opt: &str, dest: &str, values: Vec<String>) -> anyhow::Result<()> {
    let allowed = kw(spec, "allowed_keys").and_then(Value::as_str).unwrap_or(r"[\w-]+");
    let multiple = kw(spec, "multiple_keys").and_then(Value::as_bool).unwrap_or(true);
    let append = kw(spec, "append").and_then(Value::as_bool).unwrap_or(false);
    let default_key: Vec<String> = match kw(spec, "default_key") {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    let keys_re = if multiple { format!("({allowed})(,({allowed}))*") } else { allowed.to_owned() };
    let re = Regex::new(&format!(r"(?is)^(?P<keys>{keys_re}):(?P<val>.*)$"))?;
    let first = values.first().cloned().unwrap_or_default();
    let (keys, val): (Vec<String>, String) = match re.captures(&first) {
        Some(c) => (c["keys"].split(',').map(str::to_lowercase).collect(), c["val"].to_owned()),
        None if !default_key.is_empty() => (default_key, first),
        None => bail!(
            "wrong {opt} formatting; it should be {}, not \"{first}\"",
            spec.metavar.as_deref().unwrap_or("KEY:VALUE")
        ),
    };
    let val = if values.len() > 1 {
        let mut v = vec![Value::String(val)];
        v.extend(values[1..].iter().cloned().map(Value::String));
        Value::Array(v)
    } else {
        Value::String(val)
    };
    let entry = p.values.entry(dest.to_owned()).or_insert_with(|| json!({}));
    if !entry.is_object() {
        *entry = json!({});
    }
    let map = entry.as_object_mut().unwrap();
    for k in keys {
        if append {
            match map.entry(k).or_insert_with(|| json!([])) {
                Value::Array(a) => a.push(val.clone()),
                other => *other = json!([val.clone()]),
            }
        } else {
            map.insert(k, val.clone());
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- mapping

/// Dests Raven implements (fully or in part) in yt-dlp mode.
const SUPPORTED: &[&str] = &[
    "print_help",
    "ignoreerrors",
    "js_runtimes",
    "proxy",
    "socket_timeout",
    "playlist_items",
    "playliststart",
    "playlistend",
    "noplaylist",
    "download_archive",
    "max_downloads",
    "ratelimit",
    "retries",
    "keep_fragments",
    "http_chunk_size",
    "batchfile",
    "paths",
    "outtmpl",
    "restrictfilenames",
    "trim_file_name",
    "overwrites",
    "continue_dl",
    "nopart",
    "writedescription",
    "writeinfojson",
    "cookiefile",
    "cachedir",
    "writethumbnail",
    "quiet",
    "no_warnings",
    "simulate",
    "skip_download",
    "forceprint",
    "geturl",
    "gettitle",
    "getid",
    "getthumbnail",
    "getdescription",
    "getduration",
    "getfilename",
    "getformat",
    "dumpjson",
    "dump_single_json",
    "print_json",
    "progress_with_newline",
    "noprogress",
    "verbose",
    "no_check_certificate",
    "user_agent",
    "referer",
    "headers",
    "sleep_interval_requests",
    "format",
    "format_sort",
    "format_sort_force",
    "prefer_free_formats",
    "listformats",
    "merge_output_format",
    "extractaudio",
    "audioformat",
    "audioquality",
    "remuxvideo",
    "keepvideo",
    "addmetadata",
    "ffmpeg_location",
    "extractor_args",
];

/// Dests accepted without a warning because they do not change the result here.
const HARMLESS: &[&str] = &[
    "ignoreconfig",
    "config_locations",
    "color",
    "consoletitle",
    "listformats_table",
    "update_self",
    "mark_watched",
    "lazy_playlist",
    "noresizebuffer",
    "buffersize",
    "updatetime",
    "progress_delta",
    "encoding",
    "bidi_workaround",
    "clean_infojson",
    "allow_playlist_files",
    "hls_prefer_native",
    "concurrent_fragment_downloads",
    "fragment_retries",
    "file_access_retries",
    "skip_unavailable_fragments",
    "extractor_retries",
    "remote_components",
    "plugin_dirs",
];

pub const HELP_INTRO: &str = "\
Usage: raven [--builtin-js] [--js-runtime NAME[:PATH]] --yt-dlp [OPTIONS] URL [URL...]

Options are read the way yt-dlp reads them. Options marked * are implemented
by Raven; the others are accepted and ignored with a warning.
yt-dlp configuration files are never loaded.
";

pub fn help_text() -> String {
    let supported: BTreeSet<&str> = SUPPORTED.iter().copied().collect();
    let mut out = String::from(HELP_INTRO);
    let mut group = String::new();
    for s in table() {
        if s.help.as_deref() == Some("SUPPRESSHELP") {
            continue;
        }
        if s.group != group {
            group = s.group.clone();
            out.push_str(&format!("\n{group}:\n"));
        }
        let mark =
            if s.dest.as_deref().is_some_and(|d| supported.contains(d)) || s.action == "version" { "*" } else { " " };
        let mut names = s.names.join(", ");
        if s.takes_value {
            names.push(' ');
            names.push_str(s.metavar.as_deref().unwrap_or("VALUE"));
        }
        let help = s.help.as_deref().unwrap_or("").replace('\n', " ");
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        let help = help.replace("%default", "");
        if names.chars().count() > 30 {
            out.push_str(&format!(" {mark} {names}\n{:35}{}\n", "", wrap(&help, 65, 35)));
        } else {
            out.push_str(&format!(" {mark} {names:<31} {}\n", wrap(&help, 65, 35)));
        }
    }
    out
}

fn wrap(text: &str, width: usize, indent: usize) -> String {
    let mut lines = Vec::new();
    let mut line = String::new();
    for w in text.split(' ') {
        if !line.is_empty() && line.chars().count() + w.chars().count() + 1 > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(w);
    }
    lines.push(line);
    lines.join(&format!("\n{}", " ".repeat(indent)))
}

/// What to do after parsing in yt-dlp mode.
pub enum Outcome {
    Run(Box<Settings>),
    Help,
    Version,
}

fn js_runtimes(list: &[String], warnings: &mut Vec<String>) -> RuntimeChoice {
    if list.is_empty() {
        return RuntimeChoice::Disabled;
    }
    let mut out: Vec<(RuntimeKind, Option<PathBuf>)> = Vec::new();
    for item in list {
        let (name, path) = match item.split_once(':') {
            Some((n, p)) if n.len() > 1 => (n.to_ascii_lowercase(), Some(PathBuf::from(p))),
            _ => (item.to_ascii_lowercase(), None),
        };
        match name.as_str() {
            "deno" => out.push((RuntimeKind::Deno, path)),
            "node" => out.push((RuntimeKind::Node, path)),
            "quickjs" | "quickjs-ng" => {
                if path.is_some() {
                    warnings.push("--js-runtimes quickjs: Raven uses its built-in QuickJS; the path is ignored".into());
                }
                out.push((RuntimeKind::BuiltinQuickJs, None));
            }
            other => {
                warnings.push(format!("--js-runtimes {other}: not supported by Raven (use deno, node or quickjs)"))
            }
        }
    }
    if out.is_empty() { RuntimeChoice::Auto } else { RuntimeChoice::List(out) }
}

/// Turn parsed yt-dlp options into Raven settings.
pub fn to_settings(p: Parsed, globals: &GlobalFlags) -> anyhow::Result<Outcome> {
    if p.flag("print_help") == Some(true) {
        return Ok(Outcome::Help);
    }
    if p.values.contains_key("_version") {
        return Ok(Outcome::Version);
    }
    let mut o = Options::default();
    let mut w: Vec<String> = p.notes.clone();

    // Warn once for each used option Raven does not implement.
    let mut warned = BTreeSet::new();
    let t = table();
    for (opt, idx) in &p.used {
        let s = &t[*idx];
        let Some(dest) = s.dest.as_deref() else { continue };
        if dest == "_" || SUPPORTED.contains(&dest) || HARMLESS.contains(&dest) {
            continue;
        }
        if warned.insert(opt.clone()) {
            let hint = match dest {
                "cookiesfrombrowser" => "; export a cookies.txt file and use --cookies FILE instead",
                "username" | "password" | "twofactor" | "usenetrc" | "netrc_location" | "netrc_cmd" => {
                    "; log in with --cookies FILE instead"
                }
                "writesubtitles" | "writeautomaticsub" | "subtitleslangs" | "embedsubtitles" => {
                    " (subtitles are not downloaded yet; -j output lists them)"
                }
                "impersonate" => " (no browser impersonation in Raven)",
                _ => "",
            };
            w.push(format!("{opt} is not supported by Raven and was ignored{hint}"));
        }
    }

    // General
    if let Some(v) = p.get("ignoreerrors") {
        o.ignore_errors = !matches!(v, Value::Bool(false));
    }
    if p.values.contains_key("js_runtimes") {
        o.js_runtime = js_runtimes(&p.list("js_runtimes"), &mut w);
    }
    for (ie, v) in p.dict("extractor_args") {
        let args = v.as_str().unwrap_or("");
        parse_extractor_args(&format!("{ie}:{args}"), &mut o.extractor_args)?;
    }
    // Network
    o.http.proxy = p.string("proxy");
    if let Some(t) = p.string("socket_timeout") {
        let secs: f64 = t.parse().with_context(|| format!("invalid --socket-timeout \"{t}\""))?;
        o.http.timeout = Duration::from_secs_f64(secs.max(0.1));
    }
    if let Some(r) = p.string("retries") {
        o.http.retries = if r == "inf" || r == "infinite" {
            u32::MAX
        } else {
            r.parse().with_context(|| format!("invalid retry count \"{r}\""))?
        };
    }
    o.http.cookies_file = p.string("cookiefile").map(PathBuf::from);
    o.http.user_agent = p.string("user_agent");
    o.http.referer = p.string("referer");
    for (k, v) in p.dict("headers") {
        o.http.extra_headers.push((k, v.as_str().unwrap_or("").trim().to_owned()));
    }
    o.http.no_check_certificate = p.flag("no_check_certificate").unwrap_or(false);
    if let Some(s) = p.string("sleep_interval_requests") {
        o.sleep_requests = Some(s.parse().with_context(|| format!("invalid --sleep-requests \"{s}\""))?);
    }
    // Selection
    o.no_playlist = p.flag("noplaylist").unwrap_or(false);
    o.playlist_items = p.string("playlist_items");
    if o.playlist_items.is_none() && (p.values.contains_key("playliststart") || p.values.contains_key("playlistend")) {
        let start = p.string("playliststart").unwrap_or_else(|| "1".into());
        let end = p.string("playlistend").filter(|e| e != "-1").unwrap_or_default();
        o.playlist_items = Some(format!("{start}:{end}"));
    }
    o.download_archive = p.string("download_archive").map(PathBuf::from);
    if let Some(m) = p.string("max_downloads") {
        o.max_downloads = Some(m.parse().with_context(|| format!("invalid --max-downloads \"{m}\""))?);
    }
    // Download
    o.rate_limit = p.string("ratelimit").map(|r| parse_size(&r, "rate")).transpose()?;
    o.http_chunk_size = p.string("http_chunk_size").map(|r| parse_size(&r, "chunk size")).transpose()?;
    o.keep_fragments = p.flag("keep_fragments").unwrap_or(false);
    // Filesystem
    let batch_file = p.string("batchfile");
    let paths = p.dict("paths");
    let path_args: Vec<String> = paths.iter().map(|(k, v)| format!("{k}:{}", v.as_str().unwrap_or(""))).collect();
    apply_paths(&mut o, &path_args, &mut w);
    for (k, v) in p.dict("outtmpl") {
        if k == "default" {
            o.output_template = v.as_str().unwrap_or("").to_owned();
        } else {
            w.push(format!(
                "-o {k}: (output templates for other file types) is not supported by Raven and was ignored"
            ));
        }
    }
    o.restrict_filenames = p.flag("restrictfilenames").unwrap_or(false);
    if let Some(n) = p.string("trim_file_name") {
        o.trim_file_name = Some(n.parse().with_context(|| format!("invalid --trim-filenames \"{n}\""))?);
    }
    o.overwrites = match p.get("overwrites") {
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    };
    o.continue_dl = p.flag("continue_dl").unwrap_or(true);
    o.use_part = !p.flag("nopart").unwrap_or(false);
    o.write_description = p.flag("writedescription").unwrap_or(false);
    o.write_info_json = p.flag("writeinfojson").unwrap_or(false);
    o.write_thumbnail = p.flag("writethumbnail").unwrap_or(false);
    match p.get("cachedir") {
        Some(Value::String(d)) => o.cache_dir = Some(PathBuf::from(d)),
        Some(Value::Bool(false)) => o.no_cache = true,
        _ => {}
    }
    // Verbosity and simulation
    for (when, list) in p.dict("forceprint") {
        let when = format!("{when}:");
        for tmpl in list.as_array().into_iter().flatten().filter_map(Value::as_str) {
            if when == "playlist:" {
                w.push("--print playlist: is not supported by Raven and was ignored".into());
                continue;
            }
            o.print.push(print_when(&format!("{when}{tmpl}")));
        }
    }
    for (dest, field) in [
        ("geturl", "urls"),
        ("gettitle", "title"),
        ("getid", "id"),
        ("getthumbnail", "thumbnail"),
        ("getdescription", "description"),
        ("getduration", "duration_string"),
        ("getfilename", "filename"),
        ("getformat", "format"),
    ] {
        if p.flag(dest) == Some(true) {
            o.print.push((PrintWhen::Video, field.to_owned()));
        }
    }
    o.dump_json = p.flag("dumpjson").unwrap_or(false);
    o.dump_single_json = p.flag("dump_single_json").unwrap_or(false);
    let print_json = p.flag("print_json").unwrap_or(false);
    let any_getting = o.dump_json || o.dump_single_json || !o.print.is_empty();
    o.simulate = match p.get("simulate") {
        Some(Value::Bool(b)) => *b,
        _ => any_getting,
    };
    o.skip_download = p.flag("skip_download").unwrap_or(false);
    o.verbose = p.flag("verbose").unwrap_or(false);
    // Formats
    o.format = p.string("format");
    if let Some(Value::Array(a)) = p.get("format_sort") {
        o.format_sort = a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect();
    }
    o.format_sort_force = p.flag("format_sort_force").unwrap_or(false);
    o.prefer_free_formats = p.flag("prefer_free_formats").unwrap_or(false);
    o.list_formats = p.flag("listformats").unwrap_or(false);
    o.merge_output_format = p.string("merge_output_format");
    // Post-processing
    o.extract_audio = p.flag("extractaudio").unwrap_or(false);
    if let Some(f) = p.string("audioformat") {
        o.audio_format = AudioFormat::parse(&f)?;
    }
    if let Some(q) = p.string("audioquality") {
        o.audio_quality = q;
    }
    o.remux_video = p.string("remuxvideo");
    o.keep_video = p.flag("keepvideo").unwrap_or(false);
    o.embed_metadata = p.flag("addmetadata").unwrap_or(false);
    o.ffmpeg_location = p.string("ffmpeg_location").map(PathBuf::from);

    // The leading Raven flags win over yt-dlp's --js-runtimes.
    if let Some(choice) = globals.runtime_choice()? {
        if p.values.contains_key("js_runtimes") {
            w.push("--js-runtimes is overridden by Raven's --builtin-js/--js-runtime".into());
        }
        o.js_runtime = choice;
    }

    let quiet = p.flag("quiet").unwrap_or(false) || any_getting || print_json;
    let no_warnings = p.flag("no_warnings").unwrap_or(false);
    let no_progress = p.flag("noprogress").unwrap_or(false);
    let newline = p.flag("progress_with_newline").unwrap_or(false);
    Ok(Outcome::Run(Box::new(Settings {
        opts: o,
        urls: p.positional,
        batch_file,
        quiet,
        no_warnings,
        no_progress,
        newline,
        print_json,
        warnings: w,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(s: &str) -> Parsed {
        parse(s.split_whitespace().map(str::to_owned).collect()).unwrap()
    }

    fn settings(s: &str) -> Settings {
        match to_settings(parse_str(s), &GlobalFlags::default()).unwrap() {
            Outcome::Run(s) => *s,
            _ => panic!("not a run"),
        }
    }

    #[test]
    fn table_loads() {
        assert!(table().len() > 300);
        assert!(SUPPORTED.iter().all(|d| table().iter().any(|s| s.dest.as_deref() == Some(*d))), "unknown dest");
        assert!(HARMLESS.iter().all(|d| table().iter().any(|s| s.dest.as_deref() == Some(*d))));
    }

    #[test]
    fn long_options() {
        let p = parse_str("--format=bv+ba --merge-output-format mkv URL");
        assert_eq!(p.string("format").as_deref(), Some("bv+ba"));
        assert_eq!(p.string("merge_output_format").as_deref(), Some("mkv"));
        assert_eq!(p.positional, ["URL"]);
        // Unique prefixes are accepted.
        assert_eq!(parse_str("--merge-out mp4").string("merge_output_format").as_deref(), Some("mp4"));
        assert!(parse(vec!["--no-".into()]).is_err());
        assert!(parse(vec!["--nonexistent-thing".into()]).is_err());
    }

    #[test]
    fn short_clusters() {
        let p = parse_str("-xkf140 URL");
        assert_eq!(p.flag("extractaudio"), Some(true));
        assert_eq!(p.flag("keepvideo"), Some(true));
        assert_eq!(p.string("format").as_deref(), Some("140"));
        let p = parse_str("-o %(id)s.%(ext)s -P home:dl");
        assert_eq!(p.dict("outtmpl")["default"], "%(id)s.%(ext)s");
        assert_eq!(p.dict("paths")["home"], "dl");
    }

    #[test]
    fn callbacks() {
        let p = parse_str(
            "-S res:720 -S vcodec:h264 --print title --print after_move:filepath --extractor-args youtube:player_client=tv,web",
        );
        assert_eq!(p.list("format_sort"), ["vcodec:h264", "res:720"]);
        assert_eq!(p.dict("forceprint")["video"], json!(["title"]));
        assert_eq!(p.dict("forceprint")["after_move"], json!(["filepath"]));
        assert_eq!(p.dict("extractor_args")["youtube"], "player_client=tv,web");
    }

    #[test]
    fn presets() {
        let s = settings("-t mp3 URL");
        assert!(s.opts.extract_audio);
        assert_eq!(s.opts.audio_format, AudioFormat::Mp3);
        assert_eq!(s.opts.format.as_deref(), Some("ba[acodec^=mp3]/ba/b"));
    }

    #[test]
    fn mapping() {
        let s = settings("-j --no-simulate -i --cookies c.txt --write-subs -w URL1 URL2");
        assert!(s.opts.dump_json && !s.opts.simulate && s.quiet && s.opts.ignore_errors);
        assert_eq!(s.opts.http.cookies_file, Some(PathBuf::from("c.txt")));
        assert_eq!(s.opts.overwrites, Some(false));
        assert_eq!(s.urls, ["URL1", "URL2"]);
        assert!(s.warnings.iter().any(|w| w.starts_with("--write-subs")));
        let s = settings("--get-title --get-url URL");
        assert!(s.opts.simulate);
        assert_eq!(s.opts.print.len(), 2);
        let s = settings("--js-runtimes node --js-runtimes quickjs URL");
        assert!(matches!(s.opts.js_runtime, RuntimeChoice::List(ref l) if l.len() == 2));
    }
}
