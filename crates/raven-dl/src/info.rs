//! The data model: what an extractor returns.
//!
//! Field names follow yt-dlp's info dict so that `--dump-json` output and
//! output templates (`%(title)s`) look familiar.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// How the bytes of a format are fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// A single file over HTTP(S).
    #[default]
    Https,
    /// An HLS (m3u8) media playlist; downloaded with ffmpeg.
    M3u8,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Protocol::Https => "https",
            Protocol::M3u8 => "m3u8",
        }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One downloadable stream (video, audio or both).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Format {
    pub format_id: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_url: Option<String>,
    pub ext: String,
    pub protocol: Protocol,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fps: Option<f64>,
    /// `Some("none")` means the format has no video. `None` means unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vcodec: Option<String>,
    /// `Some("none")` means the format has no audio. `None` means unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acodec: Option<String>,
    /// Total bitrate in kbit/s.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tbr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vbr: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abr: Option<f64>,
    /// Audio sample rate in Hz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asr: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filesize_approx: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dynamic_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Higher is better; -1 when unknown (yt-dlp convention).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language_preference: Option<i32>,
    /// Extractor-provided quality rank; higher is better.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<f64>,
    /// Extractor preference; higher is better. Values <= -1000 hide the format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preference: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_preference: Option<i32>,
    #[serde(skip_serializing_if = "is_false")]
    pub has_drm: bool,
    /// Headers that must be sent when downloading this format.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub http_headers: BTreeMap<String, String>,
    /// Download in ranged chunks of this many bytes (YouTube throttles otherwise).
    #[serde(skip)]
    pub http_chunk_size: Option<u64>,
}

impl Format {
    pub fn has_video(&self) -> bool {
        self.vcodec.as_deref() != Some("none")
    }

    pub fn has_audio(&self) -> bool {
        self.acodec.as_deref() != Some("none")
    }

    pub fn is_video_only(&self) -> bool {
        self.has_video() && !self.has_audio()
    }

    pub fn is_audio_only(&self) -> bool {
        self.has_audio() && !self.has_video()
    }

    /// `1920x1080`, `audio only`, or `720p` style label.
    pub fn resolution(&self) -> String {
        if !self.has_video() {
            return "audio only".into();
        }
        match (self.width, self.height) {
            (Some(w), Some(h)) => format!("{w}x{h}"),
            (None, Some(h)) => format!("{h}p"),
            (Some(w), None) => format!("{w}x?"),
            _ => "unknown".into(),
        }
    }

    /// Best known size in bytes.
    pub fn size_hint(&self) -> Option<u64> {
        self.filesize.or(self.filesize_approx)
    }

    /// Human readable description used in `-F` and in log lines.
    pub fn display_name(&self) -> String {
        let mut s = format!("{} - {}", self.format_id, self.resolution());
        if let Some(note) = &self.format_note {
            s.push_str(&format!(" ({note})"));
        }
        s
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Thumbnail {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preference: Option<i32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Subtitle {
    pub url: String,
    pub ext: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Live state of a video, using yt-dlp's values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveStatus {
    NotLive,
    IsLive,
    IsUpcoming,
    WasLive,
    PostLive,
}

/// A single piece of media and everything we know about it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaInfo {
    pub id: String,
    pub title: String,
    pub extractor: String,
    pub extractor_key: String,
    pub webpage_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_url: Option<String>,
    /// Seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
    /// Unix time of upload.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<i64>,
    /// `YYYYMMDD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upload_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub like_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repost_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live_status: Option<LiveStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub categories: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub thumbnails: Vec<Thumbnail>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub subtitles: BTreeMap<String, Vec<Subtitle>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub automatic_captions: BTreeMap<String, Vec<Subtitle>>,
    pub formats: Vec<Format>,
    /// Headers needed for every request of this media (merged into each format's).
    #[serde(skip_serializing_if = "BTreeMap::is_empty", default)]
    pub http_headers: BTreeMap<String, String>,
    /// Extra sort fields from the extractor (yt-dlp's `_format_sort_fields`).
    #[serde(skip)]
    pub format_sort_fields: Vec<String>,
    /// Set when this item is one entry of a playlist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n_entries: Option<usize>,
}

impl MediaInfo {
    /// Fill derived fields (`upload_date` from `timestamp`, `thumbnail`, per-format headers).
    pub fn finalize(&mut self) {
        if self.upload_date.is_none() {
            if let Some(ts) = self.timestamp.or(self.release_timestamp) {
                self.upload_date = Some(crate::utils::date_from_timestamp(ts));
            }
        }
        if self.thumbnail.is_none() {
            self.thumbnail = self.thumbnails.iter().max_by_key(|t| t.preference.unwrap_or(0)).map(|t| t.url.clone());
        }
        if self.is_live.is_none() {
            self.is_live = self.live_status.map(|s| s == LiveStatus::IsLive);
        }
        // Like yt-dlp: formats sharing an id become `id-0`, `id-1`, ...
        let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for f in &self.formats {
            *counts.entry(f.format_id.clone()).or_default() += 1;
        }
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for f in &mut self.formats {
            if counts.get(&f.format_id).is_some_and(|n| *n > 1) {
                let i = seen.entry(f.format_id.clone()).or_default();
                f.format_id = format!("{}-{i}", f.format_id);
                *i += 1;
            }
        }
        for f in &mut self.formats {
            for (k, v) in &self.http_headers {
                f.http_headers.entry(k.clone()).or_insert_with(|| v.clone());
            }
            if f.ext.is_empty() {
                f.ext = crate::utils::ext_from_url(&f.url).unwrap_or_else(|| "mp4".into());
            }
            // A single-stream format's total bitrate is its video or audio bitrate.
            if f.is_video_only() && f.vbr.is_none() {
                f.vbr = f.tbr;
            }
            if f.is_audio_only() && f.abr.is_none() {
                f.abr = f.tbr;
            }
        }
    }
}

/// A list of items, such as an Instagram carousel post.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub extractor: String,
    pub webpage_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub entries: Vec<Extracted>,
}

/// What an extractor gives back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "_type", rename_all = "snake_case")]
pub enum Extracted {
    #[serde(rename = "video")]
    Media(Box<MediaInfo>),
    Playlist(Playlist),
    /// Points somewhere else; the URL is extracted again.
    Url {
        url: String,
    },
}
