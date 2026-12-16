//! # raven-dl
//!
//! A Rust port of a focused part of [yt-dlp]: download audio and video from
//! **YouTube**, **TikTok** and **Instagram**.
//!
//! ```no_run
//! use std::sync::Arc;
//! use raven_dl::{Options, Raven, Silent};
//!
//! # async fn run() -> raven_dl::Result<()> {
//! let raven = Raven::new(Options::default(), Arc::new(Silent))?;
//! let info = raven.extract("https://www.youtube.com/watch?v=dQw4w9WgXcQ").await?;
//! println!("{:#?}", info);
//! raven.download_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").await?;
//! # Ok(()) }
//! ```
//!
//! ffmpeg must be installed system-wide to merge video and audio, extract
//! audio and download HLS streams. YouTube needs a JavaScript runtime for its
//! player challenges: deno or node if found, else the built-in QuickJS.
//!
//! [yt-dlp]: https://github.com/yt-dlp/yt-dlp

pub mod context;
pub mod download;
pub mod error;
pub mod extractor;
pub mod ffmpeg;
pub mod format_select;
pub mod format_sort;
pub mod http;
pub mod info;
pub mod jsc;
pub mod manifest;
pub mod options;
pub mod template;
pub mod utils;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value};

pub use context::{Context, Reporter, Silent};
pub use download::Progress;
pub use error::{Error, Result};
pub use format_select::{FormatSelector, Selection};
pub use format_sort::FormatSorter;
pub use info::{Extracted, Format, MediaInfo, Playlist, Protocol};
pub use options::{Options, PrintWhen};

use crate::ffmpeg::Ffmpeg;

/// Version of this crate.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What happened to one media item.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub id: String,
    pub title: String,
    /// Final file, when something was downloaded.
    pub filepath: Option<PathBuf>,
    pub skipped: bool,
}

/// The main entry point: extract, select formats, download, post-process.
pub struct Raven {
    ctx: Arc<Context>,
    ffmpeg: Option<Ffmpeg>,
    archive: std::sync::Mutex<std::collections::HashSet<String>>,
    downloads: std::sync::atomic::AtomicUsize,
}

impl Raven {
    pub fn new(opts: Options, reporter: Arc<dyn Reporter>) -> Result<Self> {
        let ffmpeg = Ffmpeg::find(opts.ffmpeg_location.as_deref());
        let archive = match &opts.download_archive {
            Some(p) => std::fs::read_to_string(p)
                .map(|s| s.lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect())
                .unwrap_or_default(),
            None => Default::default(),
        };
        let ctx = Arc::new(Context::new(Arc::new(opts), reporter)?);
        Ok(Self {
            ctx,
            ffmpeg,
            archive: std::sync::Mutex::new(archive),
            downloads: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    pub fn context(&self) -> &Context {
        &self.ctx
    }

    pub fn options(&self) -> &Options {
        &self.ctx.opts
    }

    pub fn ffmpeg(&self) -> Option<&Ffmpeg> {
        self.ffmpeg.as_ref()
    }

    /// Extract metadata for `url`, following redirects to other URLs.
    pub async fn extract(&self, url: &str) -> Result<Extracted> {
        let mut url = url.to_owned();
        for _ in 0..5 {
            match extractor::extract(&self.ctx, &url).await? {
                Extracted::Url { url: next } => url = next,
                other => return Ok(other),
            }
        }
        Err(Error::Extractor("too many redirects between extractors".into()))
    }

    /// Sort formats worst → best with the user's and extractor's preferences.
    pub fn sort_formats(&self, info: &mut MediaInfo) -> Result<()> {
        let o = self.options();
        let sorter =
            FormatSorter::new(&o.format_sort, &info.format_sort_fields, o.format_sort_force, o.prefer_free_formats)?;
        if o.verbose {
            self.ctx.debug(&format!("Formats sorted by: {}", sorter.describe()));
        }
        sorter.sort(&mut info.formats);
        Ok(())
    }

    /// The `-f` expression that applies when the user gave none.
    pub fn default_format_spec(&self, info: &MediaInfo) -> String {
        let o = self.options();
        if o.extract_audio {
            return "ba/b".into();
        }
        let live = info.is_live == Some(true);
        if self.ffmpeg.is_some() && !live { "bv*+ba/b".into() } else { "b/bv*+ba".into() }
    }

    /// Choose what to download for `info` (formats must already be sorted).
    pub fn select_formats(&self, info: &MediaInfo) -> Result<Vec<Selection>> {
        let spec = self.options().format.clone().unwrap_or_else(|| self.default_format_spec(info));
        let selector = FormatSelector::parse(&spec)?;
        let visible: Vec<Format> =
            info.formats.iter().filter(|f| f.preference.is_none_or(|p| p > -1000)).cloned().collect();
        let selected = selector.select(&visible);
        if selected.is_empty() {
            return Err(Error::FormatSelection(format!(
                "[info] {}: Requested format is not available. Use --list-formats for a list of available formats",
                info.id
            )));
        }
        Ok(selected)
    }

    /// Fields available to output and print templates for this item and selection.
    pub fn template_fields(&self, info: &MediaInfo, sel: Option<&Selection>) -> Map<String, Value> {
        let mut map = match serde_json::to_value(info) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        if let Some(sel) = sel {
            let ext = self.output_ext(sel);
            let combined = sel.combined(&ext);
            if let Ok(Value::Object(f)) = serde_json::to_value(&combined) {
                for (k, v) in f {
                    if k == "http_headers" || k == "url" && sel.is_merge() {
                        continue;
                    }
                    map.insert(k, v);
                }
            }
            map.insert("ext".into(), Value::String(ext));
            map.insert("resolution".into(), Value::String(combined.resolution()));
            map.insert(
                "format".into(),
                Value::String(sel.formats.iter().map(|f| f.display_name()).collect::<Vec<_>>().join("+")),
            );
            if sel.is_merge() {
                map.insert("requested_formats".into(), serde_json::to_value(&sel.formats).unwrap_or(Value::Null));
                map.insert(
                    "url".into(),
                    Value::String(sel.formats.iter().map(|f| f.url.clone()).collect::<Vec<_>>().join("\n")),
                );
            }
        }
        map.insert("epoch".into(), Value::from(utils::now_unix()));
        map.insert(
            "autonumber".into(),
            Value::from(self.downloads.load(std::sync::atomic::Ordering::Relaxed) as u64 + 1),
        );
        map
    }

    /// Final extension of a selection (merge container or the format's own).
    pub fn output_ext(&self, sel: &Selection) -> String {
        if sel.is_merge() {
            format_select::merge_ext(&sel.formats, self.options().merge_output_format.as_deref())
        } else {
            sel.formats[0].ext.clone()
        }
    }

    /// Path for this item, from the output template.
    pub fn prepare_filename(&self, info: &MediaInfo, sel: Option<&Selection>) -> Result<PathBuf> {
        let o = self.options();
        let fields = self.template_fields(info, sel);
        let san = template::Sanitize { enabled: true, restricted: o.restrict_filenames };
        let rendered = template::render(&o.output_template, &fields, san)?;
        let mut path = PathBuf::new();
        let comps: Vec<&str> = rendered.split(['/', '\\']).filter(|c| !c.is_empty()).collect();
        let absolute = Path::new(&rendered).is_absolute() || rendered.starts_with('/');
        if absolute {
            path.push(&rendered);
        } else {
            if let Some(home) = &o.paths_home {
                path.push(home);
            }
            for (i, c) in comps.iter().enumerate() {
                let c = if i + 1 == comps.len() { trim_name(c, o.trim_file_name) } else { (*c).to_owned() };
                path.push(c);
            }
        }
        Ok(path)
    }

    fn in_archive(&self, info: &MediaInfo) -> bool {
        let key = format!("{} {}", info.extractor.to_lowercase(), info.id);
        self.archive.lock().map(|a| a.contains(&key)).unwrap_or(false)
    }

    fn record_archive(&self, info: &MediaInfo) {
        let Some(path) = &self.options().download_archive else { return };
        let key = format!("{} {}", info.extractor.to_lowercase(), info.id);
        if let Ok(mut a) = self.archive.lock() {
            if a.insert(key.clone()) {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{key}");
                }
            }
        }
    }

    /// Extract and download everything `url` points to.
    pub async fn download_url(&self, url: &str) -> Result<Vec<Outcome>> {
        let extracted = self.extract(url).await?;
        self.process(extracted).await
    }

    /// Download already extracted results.
    pub async fn process(&self, extracted: Extracted) -> Result<Vec<Outcome>> {
        let mut out = Vec::new();
        match extracted {
            Extracted::Media(m) => out.push(self.process_media(*m).await?),
            Extracted::Playlist(p) => {
                let n = p.entries.len();
                self.ctx
                    .reporter
                    .info(&format!("[download] Downloading playlist: {}", p.title.as_deref().unwrap_or(&p.id)));
                let wanted = parse_playlist_items(self.options().playlist_items.as_deref(), n)?;
                let mut errors = Vec::new();
                for (i, entry) in p.entries.into_iter().enumerate() {
                    if !wanted.contains(&(i + 1)) {
                        continue;
                    }
                    self.ctx.reporter.info(&format!("[download] Downloading item {} of {n}", i + 1));
                    let r = match entry {
                        Extracted::Media(m) => self.process_media(*m).await.map(|o| vec![o]),
                        other => Box::pin(self.process(other)).await,
                    };
                    match r {
                        Ok(mut o) => out.append(&mut o),
                        Err(e) if self.options().ignore_errors => {
                            self.ctx.reporter.warning(&format!("ERROR: {e}"));
                            errors.push(e);
                        }
                        Err(e) => return Err(e),
                    }
                    if self.max_downloads_reached() {
                        break;
                    }
                }
                self.ctx.reporter.info(&format!(
                    "[download] Finished downloading playlist: {}",
                    p.title.as_deref().unwrap_or(&p.id)
                ));
            }
            Extracted::Url { url } => return Box::pin(self.download_url(&url)).await,
        }
        Ok(out)
    }

    pub fn max_downloads_reached(&self) -> bool {
        self.options().max_downloads.is_some_and(|m| self.downloads.load(std::sync::atomic::Ordering::Relaxed) >= m)
    }

    /// Select, (optionally) print, download and post-process one item.
    pub async fn process_media(&self, mut info: MediaInfo) -> Result<Outcome> {
        let o = self.options().clone();
        let mut outcome = Outcome { id: info.id.clone(), title: info.title.clone(), filepath: None, skipped: false };
        if self.in_archive(&info) {
            self.ctx.reporter.info(&format!("[download] {} has already been recorded in the archive", info.id));
            outcome.skipped = true;
            return Ok(outcome);
        }
        self.sort_formats(&mut info)?;
        if o.list_formats {
            return Ok(outcome);
        }
        let selections = self.select_formats(&info)?;
        if !o.print.is_empty() || o.dump_json {
            // printing is handled by the caller through `print_for` / `info_json`
        }
        self.ctx.reporter.info(&format!(
            "[info] {}: Downloading {} format(s): {}",
            info.id,
            selections.len(),
            selections.iter().map(Selection::format_id).collect::<Vec<_>>().join(", ")
        ));
        if o.is_simulating() || o.skip_download {
            if o.skip_download && !o.simulate {
                self.write_side_files(&info, selections.first()).await?;
            }
            return Ok(outcome);
        }
        for sel in &selections {
            let path = self.download_selection(&info, sel).await?;
            outcome.filepath = Some(path);
        }
        self.downloads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.record_archive(&info);
        Ok(outcome)
    }

    /// `--write-info-json`, `--write-description`, `--write-thumbnail`.
    pub async fn write_side_files(&self, info: &MediaInfo, sel: Option<&Selection>) -> Result<()> {
        let o = self.options();
        let base = self.prepare_filename(info, sel)?;
        let stem = base.with_extension("");
        let with_ext = |ext: &str| {
            let mut s = stem.as_os_str().to_owned();
            s.push(format!(".{ext}"));
            PathBuf::from(s)
        };
        if let Some(parent) = base.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent).await?;
        }
        if o.write_info_json {
            let p = with_ext("info.json");
            self.ctx.reporter.info(&format!("[info] Writing video metadata as JSON to: {}", p.display()));
            let mut v = self.info_json(info, sel);
            if let Some(m) = v.as_object_mut() {
                m.remove("formats_raw");
            }
            tokio::fs::write(&p, serde_json::to_vec(&v)?).await?;
        }
        if o.write_description {
            let p = with_ext("description");
            self.ctx.reporter.info(&format!("[info] Writing video description to: {}", p.display()));
            tokio::fs::write(&p, info.description.clone().unwrap_or_default()).await?;
        }
        if o.write_thumbnail {
            if let Some(thumb) =
                info.thumbnails.iter().rev().find(|t| t.preference.is_some()).or(info.thumbnails.last())
            {
                let ext = utils::ext_from_url(&thumb.url).unwrap_or_else(|| "jpg".into());
                let p = with_ext(&ext);
                match self.ctx.http.send(&http::Request::get(&thumb.url)).await {
                    Ok(resp) => {
                        let bytes = resp.bytes().await?;
                        tokio::fs::write(&p, &bytes).await?;
                        self.ctx.reporter.info(&format!("[info] Writing video thumbnail to: {}", p.display()));
                    }
                    Err(e) => self.ctx.reporter.warning(&format!("Unable to download thumbnail: {e}")),
                }
            }
        }
        Ok(())
    }

    /// The info JSON for `--dump-json` (formats plus the selected format fields).
    pub fn info_json(&self, info: &MediaInfo, sel: Option<&Selection>) -> Value {
        let mut map = self.template_fields(info, sel);
        map.remove("autonumber");
        if let Some(sel) = sel {
            map.insert("format_id".into(), Value::String(sel.format_id()));
        }
        Value::Object(map)
    }

    async fn download_selection(&self, info: &MediaInfo, sel: &Selection) -> Result<PathBuf> {
        let o = self.options();
        let final_path = self.prepare_filename(info, Some(sel))?;
        let audio_target = o.extract_audio.then(|| {
            let acodec = sel.formats.iter().find(|f| f.has_audio()).and_then(|f| f.acodec.clone());
            ffmpeg::audio_plan(o.audio_format, acodec.as_deref(), &o.audio_quality)
        });
        let expected_final = match &audio_target {
            Some((ext, _)) => final_path.with_extension(ext),
            None => match &o.remux_video {
                Some(r) => final_path.with_extension(remux_target(r, &self.output_ext(sel))),
                None => final_path.clone(),
            },
        };
        if o.overwrites != Some(true) && expected_final.exists() {
            self.ctx.reporter.info(&format!("[download] {} has already been downloaded", expected_final.display()));
            return Ok(expected_final);
        }
        self.write_side_files(info, Some(sel)).await?;

        let needs_ffmpeg = sel.is_merge()
            || o.extract_audio
            || o.remux_video.is_some()
            || o.embed_metadata
            || sel.formats.iter().any(|f| f.protocol == Protocol::M3u8);
        if needs_ffmpeg && self.ffmpeg.is_none() {
            return Err(Error::Ffmpeg(ffmpeg::MISSING_FFMPEG.into()));
        }

        let dl_opts = download::DownloadOptions {
            continue_dl: o.continue_dl,
            use_part: o.use_part,
            rate_limit: o.rate_limit,
            chunk_size: o.http_chunk_size,
            retries: o.http.retries,
        };
        let reporter = self.ctx.reporter.clone();
        let progress = move |p: &Progress| reporter.progress(p);

        let mut current = if sel.is_merge() {
            let mut parts = Vec::new();
            for f in &sel.formats {
                let part = with_suffix(&final_path, &format!(".f{}.{}", f.format_id, f.ext));
                self.ctx.reporter.info(&format!("[download] Destination: {}", part.display()));
                download::download(&self.ctx.http, self.ffmpeg.as_ref(), f, &part, info.duration, &dl_opts, &progress)
                    .await?;
                parts.push((part, f.clone()));
            }
            self.ctx.reporter.info(&format!("[Merger] Merging formats into \"{}\"", final_path.display()));
            let tmp = with_suffix(&final_path, &format!(".temp.{}", ext_of(&final_path)));
            self.ffmpeg.as_ref().unwrap().merge(&parts, &tmp).await?;
            tokio::fs::rename(&tmp, &final_path).await?;
            if !o.keep_fragments {
                for (p, _) in &parts {
                    let _ = tokio::fs::remove_file(p).await;
                }
            }
            final_path.clone()
        } else {
            self.ctx.reporter.info(&format!("[download] Destination: {}", final_path.display()));
            download::download(
                &self.ctx.http,
                self.ffmpeg.as_ref(),
                &sel.formats[0],
                &final_path,
                info.duration,
                &dl_opts,
                &progress,
            )
            .await?;
            final_path.clone()
        };

        let ff = self.ffmpeg.as_ref();
        if let Some(r) = &o.remux_video {
            if !o.extract_audio {
                let target = remux_target(r, &ext_of(&current));
                if target != ext_of(&current) {
                    let out = current.with_extension(&target);
                    self.ctx.reporter.info(&format!(
                        "[VideoRemuxer] Remuxing video from {} to {target}; Destination: {}",
                        ext_of(&current),
                        out.display()
                    ));
                    let tmp = with_suffix(&out, &format!(".temp.{target}"));
                    ff.unwrap().remux(&current, &tmp).await?;
                    tokio::fs::rename(&tmp, &out).await?;
                    tokio::fs::remove_file(&current).await.ok();
                    current = out;
                } else {
                    self.ctx.reporter.info(&format!(
                        "[VideoRemuxer] Not remuxing media file \"{}\"; already is in target format {target}",
                        current.display()
                    ));
                }
            }
        }
        if let Some((ext, args)) = audio_target {
            let out = current.with_extension(&ext);
            if out == current {
                self.ctx.reporter.info(&format!(
                    "[ExtractAudio] Not converting audio {}; the file is already in a common audio format",
                    current.display()
                ));
            } else {
                self.ctx.reporter.info(&format!("[ExtractAudio] Destination: {}", out.display()));
                let tmp = with_suffix(&out, &format!(".temp.{ext}"));
                ff.unwrap().extract_audio(&current, &tmp, args).await?;
                tokio::fs::rename(&tmp, &out).await?;
                if !o.keep_video {
                    self.ctx.reporter.info(&format!("Deleting original file {} (pass -k to keep)", current.display()));
                    tokio::fs::remove_file(&current).await.ok();
                }
                current = out;
            }
        }
        if o.embed_metadata {
            let tags = metadata_tags(info);
            self.ctx.reporter.info(&format!("[Metadata] Adding metadata to \"{}\"", current.display()));
            let tmp = with_suffix(&current, &format!(".temp.{}", ext_of(&current)));
            ff.unwrap().add_metadata(&current, &tmp, &tags).await?;
            tokio::fs::rename(&tmp, &current).await?;
        }
        Ok(current)
    }
}

/// `mp4>mkv/webm` style remux rules → target extension for a source extension.
fn remux_target(rule: &str, source_ext: &str) -> String {
    for part in rule.split('/') {
        match part.split_once('>') {
            Some((src, dst)) if src.split(',').any(|s| s.eq_ignore_ascii_case(source_ext)) => return dst.to_owned(),
            Some(_) => continue,
            None => return part.to_owned(),
        }
    }
    source_ext.to_owned()
}

fn metadata_tags(info: &MediaInfo) -> Vec<(String, String)> {
    let mut tags = vec![("title".to_owned(), info.title.clone())];
    if let Some(a) = info.artist.clone().or_else(|| info.uploader.clone()).or_else(|| info.channel.clone()) {
        tags.push(("artist".into(), a));
    }
    if let Some(d) = &info.upload_date {
        tags.push(("date".into(), d.clone()));
    }
    if let Some(d) = &info.description {
        tags.push(("description".into(), d.clone()));
        tags.push(("synopsis".into(), d.clone()));
    }
    tags.push(("purl".into(), info.webpage_url.clone()));
    tags.push(("comment".into(), info.webpage_url.clone()));
    if let Some(a) = &info.album {
        tags.push(("album".into(), a.clone()));
    }
    if let Some(t) = &info.track {
        tags.push(("track".into(), t.clone()));
    }
    tags
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_owned()
}

/// `name.mp4` + `.f137.mp4` → `name.f137.mp4` (replaces the extension).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let stem = path.with_extension("");
    let mut s = stem.into_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Shorten the file name (not the extension) to `max` characters.
fn trim_name(name: &str, max: Option<usize>) -> String {
    let Some(max) = max else { return name.to_owned() };
    match name.rsplit_once('.') {
        Some((stem, ext)) if stem.chars().count() > max => {
            format!("{}.{ext}", stem.chars().take(max).collect::<String>())
        }
        _ => name.to_owned(),
    }
}

/// Parse `--playlist-items` (`1,3,5-7,-1`) into 1-based indexes.
pub fn parse_playlist_items(spec: Option<&str>, n: usize) -> Result<Vec<usize>> {
    let Some(spec) = spec.filter(|s| !s.trim().is_empty()) else { return Ok((1..=n).collect()) };
    let resolve = |s: &str| -> Result<usize> {
        let v: i64 = s.trim().parse().map_err(|_| Error::InvalidInput(format!("invalid playlist item \"{s}\"")))?;
        Ok(if v < 0 { (n as i64 + v + 1).max(1) as usize } else { v as usize })
    };
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((a, b)) = part.split_once(':').or_else(|| part.split_once('-').filter(|(a, _)| !a.is_empty())) {
            let a = if a.is_empty() { 1 } else { resolve(a)? };
            let b = if b.is_empty() { n } else { resolve(b)? };
            out.extend(a..=b.min(n));
        } else {
            out.push(resolve(part)?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remux_rules() {
        assert_eq!(remux_target("mkv", "mp4"), "mkv");
        assert_eq!(remux_target("webm>mkv/mp4", "webm"), "mkv");
        assert_eq!(remux_target("webm>mkv/mp4", "mov"), "mp4");
        assert_eq!(remux_target("webm>mkv", "mp4"), "mp4");
    }

    #[test]
    fn playlist_items() {
        assert_eq!(parse_playlist_items(Some("1,3-4,-1"), 6).unwrap(), vec![1, 3, 4, 6]);
        assert_eq!(parse_playlist_items(None, 3).unwrap(), vec![1, 2, 3]);
    }

    #[test]
    fn suffix() {
        assert_eq!(with_suffix(Path::new("a/b c.mp4"), ".f137.mp4"), PathBuf::from("a/b c.f137.mp4"));
    }
}
