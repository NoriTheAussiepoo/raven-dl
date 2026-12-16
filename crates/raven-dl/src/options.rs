//! Everything that changes how Raven behaves. The CLI fills this in.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::error::{Error, Result};
use crate::ffmpeg::AudioFormat;
use crate::http::HttpOptions;
use crate::jsc::RuntimeChoice;

/// Extractor arguments: `ie_key → key → values` (yt-dlp's `--extractor-args`).
pub type ExtractorArgs = HashMap<String, HashMap<String, Vec<String>>>;

/// When a `--print` template is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintWhen {
    /// After extraction and format selection (the default).
    Video,
    /// After the file has been downloaded and post-processed.
    AfterMove,
}

#[derive(Debug, Clone)]
pub struct Options {
    // ----- network
    pub http: HttpOptions,
    pub sleep_requests: Option<f64>,

    // ----- selection
    /// `-f`; `None` means the default (`bv*+ba/b`, or `ba/b` with `-x`).
    pub format: Option<String>,
    pub format_sort: Vec<String>,
    pub format_sort_force: bool,
    pub prefer_free_formats: bool,
    pub merge_output_format: Option<String>,
    pub check_formats: bool,
    pub no_playlist: bool,
    pub playlist_items: Option<String>,
    pub max_downloads: Option<usize>,

    // ----- output
    pub output_template: String,
    pub paths_home: Option<PathBuf>,
    pub paths_temp: Option<PathBuf>,
    pub restrict_filenames: bool,
    pub trim_file_name: Option<usize>,
    /// `Some(true)` overwrite everything, `Some(false)` never, `None` = skip existing final files.
    pub overwrites: Option<bool>,
    pub download_archive: Option<PathBuf>,

    // ----- what to do
    pub simulate: bool,
    pub skip_download: bool,
    pub list_formats: bool,
    pub dump_json: bool,
    pub dump_single_json: bool,
    pub print: Vec<(PrintWhen, String)>,
    pub write_info_json: bool,
    pub write_description: bool,
    pub write_thumbnail: bool,

    // ----- download
    pub continue_dl: bool,
    pub use_part: bool,
    pub rate_limit: Option<u64>,
    pub http_chunk_size: Option<u64>,
    pub keep_fragments: bool,

    // ----- post-processing
    pub ffmpeg_location: Option<PathBuf>,
    pub extract_audio: bool,
    pub audio_format: AudioFormat,
    pub audio_quality: String,
    pub keep_video: bool,
    pub remux_video: Option<String>,
    pub embed_metadata: bool,

    // ----- extractors
    pub js_runtime: RuntimeChoice,
    pub extractor_args: ExtractorArgs,
    pub ignore_errors: bool,
    pub cache_dir: Option<PathBuf>,
    pub no_cache: bool,

    // ----- verbosity
    pub verbose: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            http: HttpOptions::default(),
            sleep_requests: None,
            format: None,
            format_sort: Vec::new(),
            format_sort_force: false,
            prefer_free_formats: false,
            merge_output_format: None,
            check_formats: false,
            no_playlist: false,
            playlist_items: None,
            max_downloads: None,
            output_template: crate::template::DEFAULT_TEMPLATE.to_owned(),
            paths_home: None,
            paths_temp: None,
            restrict_filenames: false,
            trim_file_name: None,
            overwrites: None,
            download_archive: None,
            simulate: false,
            skip_download: false,
            list_formats: false,
            dump_json: false,
            dump_single_json: false,
            print: Vec::new(),
            write_info_json: false,
            write_description: false,
            write_thumbnail: false,
            continue_dl: true,
            use_part: true,
            rate_limit: None,
            http_chunk_size: None,
            keep_fragments: false,
            ffmpeg_location: None,
            extract_audio: false,
            audio_format: AudioFormat::Best,
            audio_quality: "5".into(),
            keep_video: false,
            remux_video: None,
            embed_metadata: false,
            js_runtime: RuntimeChoice::Auto,
            extractor_args: ExtractorArgs::new(),
            ignore_errors: false,
            cache_dir: None,
            no_cache: false,
            verbose: false,
        }
    }
}

impl Options {
    /// Values of extractor argument `key` for extractor `ie` (lower-case).
    pub fn extractor_arg(&self, ie: &str, key: &str) -> Option<&[String]> {
        self.extractor_args.get(ie).and_then(|m| m.get(key)).map(Vec::as_slice)
    }

    pub fn extractor_arg_first(&self, ie: &str, key: &str) -> Option<&str> {
        self.extractor_arg(ie, key).and_then(|v| v.first()).map(String::as_str)
    }

    /// True when nothing will be downloaded.
    pub fn is_simulating(&self) -> bool {
        self.simulate || self.list_formats
    }
}

/// Parse `IE_KEY:ARG=V1,V2;ARG2=V3` (yt-dlp `--extractor-args` syntax) into `args`.
pub fn parse_extractor_args(spec: &str, args: &mut ExtractorArgs) -> Result<()> {
    let (ie, rest) = spec
        .split_once(':')
        .ok_or_else(|| Error::InvalidInput(format!("invalid extractor arguments \"{spec}\": expected IE_KEY:ARGS")))?;
    let entry = args.entry(ie.trim().to_ascii_lowercase()).or_default();
    for part in rest.split(';').filter(|p| !p.trim().is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        let key = k.trim().replace('-', "_").to_ascii_lowercase();
        let values: Vec<String> = v.split(',').map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
        entry.insert(key, values);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extractor_args() {
        let mut a = ExtractorArgs::new();
        parse_extractor_args("youtube:player-client=tv,web;skip=dash", &mut a).unwrap();
        assert_eq!(a["youtube"]["player_client"], ["tv", "web"]);
        assert_eq!(a["youtube"]["skip"], ["dash"]);
    }
}
