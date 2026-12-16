//! Raven's own command line (the default mode).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, bail};
use clap::{ArgAction, Parser};
use raven_dl::ffmpeg::AudioFormat;
use raven_dl::options::parse_extractor_args;
use raven_dl::{Options, PrintWhen};

use crate::settings::{GlobalFlags, Settings};

const AFTER_HELP: &str = "\
yt-dlp compatible mode:
  raven [--builtin-js] [--js-runtime NAME[:PATH]] --yt-dlp [yt-dlp options] URL...

  Everything after --yt-dlp is read exactly like yt-dlp's command line.
  Only --builtin-js and --js-runtime may come before it.

Requirements:
  ffmpeg on PATH (or --ffmpeg-location) to merge video+audio, extract audio
  and download HLS streams. YouTube uses deno or node when found, otherwise
  the built-in QuickJS engine.

See docs/GUIDE.md for examples.";

#[derive(Parser, Debug)]
#[command(
    name = "raven",
    version,
    about = "Download audio and video from YouTube, TikTok and Instagram",
    after_help = AFTER_HELP,
    max_term_width = 100
)]
pub struct Cli {
    /// Video URLs (or bare YouTube video ids)
    #[arg(value_name = "URL")]
    pub urls: Vec<String>,

    // ------------------------------------------------------------ general
    /// Skip looking for deno/node and solve YouTube challenges with the built-in QuickJS
    #[arg(long, help_heading = "JavaScript runtime")]
    pub builtin_js: bool,
    /// Use only these runtimes, in order: deno, node, quickjs (built-in), auto or none.
    /// Repeatable; an optional path may follow the name, e.g. node:/opt/node/bin/node
    #[arg(long, value_name = "NAME[:PATH]", help_heading = "JavaScript runtime")]
    pub js_runtime: Vec<String>,

    /// Keep going after download errors (e.g. in a carousel post)
    #[arg(short = 'i', long, help_heading = "General")]
    pub ignore_errors: bool,
    /// File with URLs to download, one per line ('-' for standard input)
    #[arg(short = 'a', long, value_name = "FILE", help_heading = "General")]
    pub batch_file: Option<String>,
    /// Extractor arguments, e.g. youtube:player_client=tv,web (repeatable)
    #[arg(long, value_name = "IE:ARGS", help_heading = "General")]
    pub extractor_args: Vec<String>,

    // ------------------------------------------------------------ network
    /// HTTP/HTTPS/SOCKS proxy, e.g. socks5://127.0.0.1:1080
    #[arg(long, value_name = "URL", help_heading = "Network")]
    pub proxy: Option<String>,
    /// Seconds to wait before giving up on a connection
    #[arg(long, value_name = "SECONDS", help_heading = "Network")]
    pub socket_timeout: Option<f64>,
    /// Number of retries for failed requests (default 10)
    #[arg(short = 'R', long, value_name = "N", help_heading = "Network")]
    pub retries: Option<u32>,
    /// Netscape-format cookies file (e.g. exported from your browser)
    #[arg(long, value_name = "FILE", help_heading = "Network")]
    pub cookies: Option<PathBuf>,
    /// Custom User-Agent
    #[arg(long, value_name = "UA", help_heading = "Network")]
    pub user_agent: Option<String>,
    /// Custom Referer
    #[arg(long, value_name = "URL", help_heading = "Network")]
    pub referer: Option<String>,
    /// Extra HTTP header FIELD:VALUE (repeatable)
    #[arg(long = "add-header", value_name = "FIELD:VALUE", help_heading = "Network")]
    pub add_headers: Vec<String>,
    /// Do not verify TLS certificates
    #[arg(long, help_heading = "Network")]
    pub no_check_certificates: bool,
    /// Seconds to sleep between extraction requests
    #[arg(long, value_name = "SECONDS", help_heading = "Network")]
    pub sleep_requests: Option<f64>,

    // ------------------------------------------------------------ formats
    /// Format selector, e.g. 'bv*+ba/b', 'bv[height<=720]+ba', '137+140' (default: best video + best audio)
    #[arg(short = 'f', long, value_name = "FORMAT", help_heading = "Formats")]
    pub format: Option<String>,
    /// Sort order for "best", e.g. res:1080,vcodec:h264 (yt-dlp -S syntax)
    #[arg(short = 'S', long, value_name = "SORT", help_heading = "Formats")]
    pub format_sort: Vec<String>,
    /// Use only the -S order, ignoring the site's own preferences
    #[arg(long, help_heading = "Formats")]
    pub format_sort_force: bool,
    /// Prefer free containers (webm/opus) at equal quality
    #[arg(long, help_heading = "Formats")]
    pub prefer_free_formats: bool,
    /// Container for merged files: mp4, webm, mkv, mov, avi, flv (slash-separated preference)
    #[arg(long, value_name = "EXT", help_heading = "Formats")]
    pub merge_output_format: Option<String>,
    /// List the available formats and exit
    #[arg(short = 'F', long, help_heading = "Formats")]
    pub list_formats: bool,

    // ------------------------------------------------------------ selection
    /// For carousel/playlist posts: items to download, e.g. 1,3,5-7,-1
    #[arg(short = 'I', long, value_name = "ITEMS", help_heading = "Selection")]
    pub playlist_items: Option<String>,
    /// Download only the video when the URL also names a playlist
    #[arg(long, help_heading = "Selection")]
    pub no_playlist: bool,
    /// Stop after this many downloads
    #[arg(long, value_name = "N", help_heading = "Selection")]
    pub max_downloads: Option<usize>,
    /// Record downloaded ids in FILE and skip ids already in it
    #[arg(long, value_name = "FILE", help_heading = "Selection")]
    pub download_archive: Option<PathBuf>,

    // ------------------------------------------------------------ output
    /// Output filename template (default: "%(title)s [%(id)s].%(ext)s")
    #[arg(short = 'o', long, value_name = "TEMPLATE", help_heading = "Output")]
    pub output: Option<String>,
    /// Folder to download into (home:PATH, temp:PATH, or just PATH)
    #[arg(short = 'P', long, value_name = "[TYPE:]PATH", help_heading = "Output")]
    pub paths: Vec<String>,
    /// ASCII-only filenames without spaces or '&'
    #[arg(long, help_heading = "Output")]
    pub restrict_filenames: bool,
    /// Shorten file names to this many characters (extension excluded)
    #[arg(long, value_name = "LENGTH", help_heading = "Output")]
    pub trim_filenames: Option<usize>,
    /// Never overwrite files
    #[arg(short = 'w', long, help_heading = "Output", conflicts_with = "force_overwrites")]
    pub no_overwrites: bool,
    /// Overwrite existing files
    #[arg(long, help_heading = "Output")]
    pub force_overwrites: bool,
    /// Start partially downloaded files from scratch
    #[arg(long, help_heading = "Output")]
    pub no_continue: bool,
    /// Write directly into the final file instead of a .part file
    #[arg(long, help_heading = "Output")]
    pub no_part: bool,
    /// Also write the metadata to NAME.info.json
    #[arg(long, help_heading = "Output")]
    pub write_info_json: bool,
    /// Also write the description to NAME.description
    #[arg(long, help_heading = "Output")]
    pub write_description: bool,
    /// Also download the thumbnail
    #[arg(long, help_heading = "Output")]
    pub write_thumbnail: bool,
    /// Folder for the cache (YouTube player data)
    #[arg(long, value_name = "DIR", help_heading = "Output")]
    pub cache_dir: Option<PathBuf>,
    /// Do not use a cache
    #[arg(long, help_heading = "Output")]
    pub no_cache_dir: bool,

    // ------------------------------------------------------------ what to do
    /// Do not download, only extract
    #[arg(short = 's', long, help_heading = "Simulation and printing")]
    pub simulate: bool,
    /// Download even when -j or --print would normally imply --simulate
    #[arg(long, help_heading = "Simulation and printing", conflicts_with = "simulate")]
    pub no_simulate: bool,
    /// Skip the media download, but write the --write-* files
    #[arg(long, help_heading = "Simulation and printing")]
    pub skip_download: bool,
    /// Print the info JSON of each video (implies --simulate)
    #[arg(short = 'j', long, help_heading = "Simulation and printing")]
    pub dump_json: bool,
    /// Print one JSON for each URL, with carousel items inside (implies --simulate)
    #[arg(short = 'J', long, help_heading = "Simulation and printing")]
    pub dump_single_json: bool,
    /// Print a template or field; prefix "after_move:" to print after downloading,
    /// e.g. -O title, -O "%(id)s %(height)sp", -O after_move:filepath (repeatable)
    #[arg(short = 'O', long, value_name = "[WHEN:]TEMPLATE", help_heading = "Simulation and printing")]
    pub print: Vec<String>,

    // ------------------------------------------------------------ download
    /// Maximum download rate, e.g. 500K or 4.2M (bytes per second)
    #[arg(short = 'r', long, value_name = "RATE", help_heading = "Download")]
    pub limit_rate: Option<String>,
    /// Download in chunks of this size, e.g. 10M
    #[arg(long, value_name = "SIZE", help_heading = "Download")]
    pub http_chunk_size: Option<String>,
    /// Keep the separate video/audio files after merging
    #[arg(long, help_heading = "Download")]
    pub keep_fragments: bool,

    // ------------------------------------------------------------ post-processing
    /// Convert to an audio-only file (needs ffmpeg)
    #[arg(short = 'x', long, help_heading = "Post-processing")]
    pub extract_audio: bool,
    /// With -x: best, aac, alac, flac, m4a, mp3, opus, vorbis or wav (default best)
    #[arg(long, value_name = "FORMAT", help_heading = "Post-processing")]
    pub audio_format: Option<String>,
    /// With -x: 0 (best) to 10 (worst) VBR, or a bitrate such as 128K (default 5)
    #[arg(long, value_name = "QUALITY", help_heading = "Post-processing")]
    pub audio_quality: Option<String>,
    /// Keep the original file after -x
    #[arg(short = 'k', long, help_heading = "Post-processing")]
    pub keep_video: bool,
    /// Remux into another container, e.g. mkv or 'webm>mkv/mp4'
    #[arg(long, value_name = "FORMAT", help_heading = "Post-processing")]
    pub remux_video: Option<String>,
    /// Write title, artist, date and description into the file
    #[arg(long, help_heading = "Post-processing")]
    pub embed_metadata: bool,
    /// Path of ffmpeg (the binary or its folder)
    #[arg(long, value_name = "PATH", help_heading = "Post-processing")]
    pub ffmpeg_location: Option<PathBuf>,

    // ------------------------------------------------------------ verbosity
    /// Print only errors (and what -j / --print ask for)
    #[arg(short = 'q', long, help_heading = "Verbosity")]
    pub quiet: bool,
    /// Do not print warnings
    #[arg(long, help_heading = "Verbosity")]
    pub no_warnings: bool,
    /// Print progress on new lines instead of updating one line
    #[arg(long, help_heading = "Verbosity")]
    pub newline: bool,
    /// Do not print download progress
    #[arg(long, help_heading = "Verbosity")]
    pub no_progress: bool,
    /// Print debugging information
    #[arg(short = 'v', long, action = ArgAction::SetTrue, help_heading = "Verbosity")]
    pub verbose: bool,
}

/// Split a `--print` value into its time and template (`after_move:%(filepath)s`).
pub fn print_when(spec: &str) -> (PrintWhen, String) {
    for (prefix, when) in [
        ("video:", PrintWhen::Video),
        ("pre_process:", PrintWhen::Video),
        ("after_filter:", PrintWhen::Video),
        ("before_dl:", PrintWhen::Video),
        ("post_process:", PrintWhen::AfterMove),
        ("after_move:", PrintWhen::AfterMove),
        ("after_video:", PrintWhen::AfterMove),
    ] {
        if let Some(rest) = spec.strip_prefix(prefix) {
            return (when, rest.to_owned());
        }
    }
    (PrintWhen::Video, spec.to_owned())
}

pub fn parse_size(s: &str, what: &str) -> anyhow::Result<u64> {
    raven_dl::utils::parse_bytes(s).with_context(|| format!("invalid {what} \"{s}\" (use e.g. 500K, 10M)"))
}

/// `home:PATH`, `temp:PATH` or `PATH` → (home, temp).
pub fn apply_paths(opts: &mut Options, values: &[String], warnings: &mut Vec<String>) {
    for v in values {
        match v.split_once(':') {
            Some((k, p)) if k.len() > 1 && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                match k.to_ascii_lowercase().as_str() {
                    "home" => opts.paths_home = Some(PathBuf::from(p)),
                    "temp" => opts.paths_temp = Some(PathBuf::from(p)),
                    other => warnings.push(format!("--paths {other}: is not supported by Raven and was ignored")),
                }
            }
            _ => opts.paths_home = Some(PathBuf::from(v)),
        }
    }
}

impl Cli {
    pub fn into_settings(self) -> anyhow::Result<Settings> {
        let mut o = Options::default();
        let mut warnings = Vec::new();

        let globals = GlobalFlags { builtin_js: self.builtin_js, js_runtime: self.js_runtime };
        if let Some(choice) = globals.runtime_choice()? {
            o.js_runtime = choice;
        }
        o.ignore_errors = self.ignore_errors;
        for ea in &self.extractor_args {
            parse_extractor_args(ea, &mut o.extractor_args)?;
        }

        o.http.proxy = self.proxy;
        if let Some(t) = self.socket_timeout {
            if t.is_nan() || t <= 0.0 {
                bail!("--socket-timeout must be a positive number of seconds");
            }
            o.http.timeout = Duration::from_secs_f64(t);
        }
        if let Some(r) = self.retries {
            o.http.retries = r;
        }
        o.http.cookies_file = self.cookies;
        o.http.user_agent = self.user_agent;
        o.http.referer = self.referer;
        for h in &self.add_headers {
            let (k, v) = h.split_once(':').with_context(|| format!("invalid header \"{h}\" (use FIELD:VALUE)"))?;
            o.http.extra_headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
        o.http.no_check_certificate = self.no_check_certificates;
        o.sleep_requests = self.sleep_requests;

        o.format = self.format;
        // Later -S options take priority, like yt-dlp.
        for s in self.format_sort.iter().rev() {
            o.format_sort.extend(s.split(',').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()));
        }
        o.format_sort_force = self.format_sort_force;
        o.prefer_free_formats = self.prefer_free_formats;
        o.merge_output_format = self.merge_output_format;
        o.list_formats = self.list_formats;

        o.playlist_items = self.playlist_items;
        o.no_playlist = self.no_playlist;
        o.max_downloads = self.max_downloads;
        o.download_archive = self.download_archive;

        if let Some(t) = self.output {
            o.output_template = t;
        }
        apply_paths(&mut o, &self.paths, &mut warnings);
        o.restrict_filenames = self.restrict_filenames;
        o.trim_file_name = self.trim_filenames;
        o.overwrites = if self.force_overwrites {
            Some(true)
        } else if self.no_overwrites {
            Some(false)
        } else {
            None
        };
        o.continue_dl = !self.no_continue;
        o.use_part = !self.no_part;
        o.write_info_json = self.write_info_json;
        o.write_description = self.write_description;
        o.write_thumbnail = self.write_thumbnail;
        o.cache_dir = self.cache_dir;
        o.no_cache = self.no_cache_dir;

        o.print = self.print.iter().map(|p| print_when(p)).collect();
        o.dump_json = self.dump_json;
        o.dump_single_json = self.dump_single_json;
        let printing = o.dump_json || o.dump_single_json || !o.print.is_empty();
        o.simulate = self.simulate || (printing && !self.no_simulate);
        o.skip_download = self.skip_download;

        o.rate_limit = self.limit_rate.as_deref().map(|r| parse_size(r, "rate")).transpose()?;
        o.http_chunk_size = self.http_chunk_size.as_deref().map(|r| parse_size(r, "chunk size")).transpose()?;
        o.keep_fragments = self.keep_fragments;

        o.extract_audio = self.extract_audio;
        if let Some(f) = &self.audio_format {
            o.audio_format = AudioFormat::parse(f)?;
        }
        if let Some(q) = self.audio_quality {
            o.audio_quality = q;
        }
        o.keep_video = self.keep_video;
        o.remux_video = self.remux_video;
        o.embed_metadata = self.embed_metadata;
        o.ffmpeg_location = self.ffmpeg_location;
        o.verbose = self.verbose;

        Ok(Settings {
            opts: o,
            urls: self.urls,
            batch_file: self.batch_file,
            quiet: self.quiet || printing,
            no_warnings: self.no_warnings,
            no_progress: self.no_progress,
            newline: self.newline,
            print_json: false,
            warnings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    #[test]
    fn settings() {
        let cli =
            Cli::try_parse_from(["raven", "-f", "bv+ba", "-j", "-S", "res:720", "-O", "after_move:filepath", "URL"])
                .unwrap();
        let s = cli.into_settings().unwrap();
        assert_eq!(s.opts.format.as_deref(), Some("bv+ba"));
        assert!(s.opts.simulate && s.quiet);
        assert_eq!(s.opts.format_sort, ["res:720"]);
        assert_eq!(s.opts.print, [(PrintWhen::AfterMove, "filepath".to_owned())]);
        assert_eq!(s.urls, ["URL"]);
    }
}
