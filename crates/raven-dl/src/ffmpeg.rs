//! ffmpeg integration. ffmpeg is an external, system-wide dependency (found on `PATH`).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

use crate::error::{Error, Result};
use crate::info::Format;

pub const MISSING_FFMPEG: &str = "ffmpeg was not found. Raven needs ffmpeg installed system-wide \
     (on PATH) to merge formats, extract audio and download HLS streams. \
     Install it (e.g. `winget install ffmpeg`, `dnf install ffmpeg`, `apt install ffmpeg`) and try again";

#[derive(Debug, Clone)]
pub struct Ffmpeg {
    pub path: PathBuf,
}

/// Target of `--extract-audio`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFormat {
    Best,
    Aac,
    Alac,
    Flac,
    M4a,
    Mp3,
    Opus,
    Vorbis,
    Wav,
}

impl AudioFormat {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.to_ascii_lowercase().as_str() {
            "best" => Self::Best,
            "aac" => Self::Aac,
            "alac" => Self::Alac,
            "flac" => Self::Flac,
            "m4a" => Self::M4a,
            "mp3" => Self::Mp3,
            "opus" => Self::Opus,
            "vorbis" | "ogg" => Self::Vorbis,
            "wav" => Self::Wav,
            other => {
                return Err(Error::InvalidInput(format!(
                    "unsupported audio format \"{other}\" (choose from best, aac, alac, flac, m4a, mp3, opus, vorbis, wav)"
                )));
            }
        })
    }
}

/// Progress callback for long ffmpeg jobs: (seconds done, total seconds if known).
pub type FfmpegProgress<'a> = &'a (dyn Fn(f64) + Send + Sync);

impl Ffmpeg {
    /// Locate ffmpeg: an explicit location (file or folder) first, then `PATH`.
    pub fn find(location: Option<&Path>) -> Option<Self> {
        if let Some(loc) = location {
            let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
            let candidate = if loc.is_dir() { loc.join(exe) } else { loc.to_path_buf() };
            return candidate.is_file().then_some(Self { path: candidate });
        }
        crate::utils::which("ffmpeg").map(|path| Self { path })
    }

    pub async fn version(&self) -> Option<String> {
        let out = Command::new(&self.path).arg("-version").output().await.ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().next().map(|l| l.trim_start_matches("ffmpeg version ").split(' ').next().unwrap_or("").to_owned())
    }

    async fn run(&self, args: Vec<OsString>, progress: Option<FfmpegProgress<'_>>) -> Result<()> {
        let mut cmd = Command::new(&self.path);
        cmd.args(["-y", "-hide_banner", "-nostdin", "-loglevel", "error"]);
        if progress.is_some() {
            cmd.args(["-progress", "pipe:1", "-nostats"]);
        }
        cmd.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        tracing::debug!("ffmpeg command: {:?} {:?}", self.path, args);
        let mut child = cmd.spawn().map_err(|e| Error::Ffmpeg(format!("could not start ffmpeg: {e}")))?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let err_task = tokio::spawn(async move {
            let mut lines = Vec::new();
            if let Some(stderr) = stderr {
                let mut r = BufReader::new(stderr).lines();
                while let Ok(Some(l)) = r.next_line().await {
                    lines.push(l);
                }
            }
            lines
        });
        if let (Some(stdout), Some(cb)) = (stdout, progress) {
            let mut r = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = r.next_line().await {
                if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.trim().parse::<f64>().ok()) {
                    cb(us / 1_000_000.0);
                }
            }
        }
        let status = child.wait().await?;
        let errors = err_task.await.unwrap_or_default();
        if !status.success() {
            let tail: Vec<String> = errors.iter().rev().take(5).rev().cloned().collect();
            return Err(Error::Ffmpeg(format!(
                "ffmpeg exited with {status}: {}",
                if tail.is_empty() { "no error output".into() } else { tail.join(" | ") }
            )));
        }
        Ok(())
    }

    /// Merge separately downloaded streams into one file without re-encoding.
    pub async fn merge(&self, inputs: &[(PathBuf, Format)], output: &Path) -> Result<()> {
        let mut args: Vec<OsString> = Vec::new();
        for (path, _) in inputs {
            args.push("-i".into());
            args.push(path.into());
        }
        args.extend(["-c".into(), "copy".into()]);
        for (i, (_, f)) in inputs.iter().enumerate() {
            if f.has_video() {
                args.extend(["-map".into(), format!("{i}:v:0").into()]);
            }
            if f.has_audio() {
                args.extend(["-map".into(), format!("{i}:a:0").into()]);
            }
        }
        args.extend(container_args(output));
        args.push(output.into());
        self.run(args, None).await
    }

    /// Download an HLS stream (`url` is a media playlist) into `output`.
    pub async fn download_hls(
        &self,
        url: &str,
        headers: &[(String, String)],
        output: &Path,
        progress: FfmpegProgress<'_>,
    ) -> Result<()> {
        let mut args: Vec<OsString> = Vec::new();
        if !headers.is_empty() {
            let h: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
            args.extend(["-headers".into(), h.into()]);
        }
        args.extend(["-i".into(), url.into(), "-c".into(), "copy".into()]);
        let ext = output.extension().and_then(|e| e.to_str()).unwrap_or("");
        if matches!(ext, "mp4" | "m4a") || output.to_string_lossy().ends_with(".mp4.part") {
            args.extend(["-bsf:a".into(), "aac_adtstoasc".into(), "-f".into(), "mp4".into()]);
        }
        args.push(output.into());
        self.run(args, Some(progress)).await
    }

    /// Convert or copy the audio track of `input` into `output`.
    pub async fn extract_audio(&self, input: &Path, output: &Path, codec_args: Vec<String>) -> Result<()> {
        let mut args: Vec<OsString> = vec!["-i".into(), input.into(), "-vn".into(), "-map".into(), "0:a:0".into()];
        args.extend(codec_args.into_iter().map(OsString::from));
        args.push(output.into());
        self.run(args, None).await
    }

    /// Remux into another container without re-encoding.
    pub async fn remux(&self, input: &Path, output: &Path) -> Result<()> {
        let mut args: Vec<OsString> =
            vec!["-i".into(), input.into(), "-map".into(), "0".into(), "-dn".into(), "-ignore_unknown".into()];
        args.extend(["-c".into(), "copy".into()]);
        args.extend(container_args(output));
        args.push(output.into());
        self.run(args, None).await
    }

    /// Write title/artist/date/... tags into the file.
    pub async fn add_metadata(&self, input: &Path, output: &Path, tags: &[(String, String)]) -> Result<()> {
        let mut args: Vec<OsString> =
            vec!["-i".into(), input.into(), "-map".into(), "0".into(), "-dn".into(), "-ignore_unknown".into()];
        args.extend(["-c".into(), "copy".into()]);
        for (k, v) in tags {
            args.push("-metadata".into());
            args.push(format!("{k}={v}").into());
        }
        args.extend(container_args(output));
        args.push(output.into());
        self.run(args, None).await
    }
}

fn container_args(output: &Path) -> Vec<OsString> {
    let name = output.to_string_lossy().to_ascii_lowercase();
    let name = name.trim_end_matches(".temp").trim_end_matches(".part");
    let ext = name.rsplit('.').next().unwrap_or("");
    match ext {
        "mp4" | "m4a" | "mov" => vec!["-movflags".into(), "+faststart".into(), "-f".into(), "mp4".into()],
        "mkv" => vec!["-f".into(), "matroska".into()],
        "webm" => vec!["-f".into(), "webm".into()],
        "opus" | "ogg" => vec!["-f".into(), "ogg".into()],
        "mp3" => vec!["-f".into(), "mp3".into()],
        "flac" => vec!["-f".into(), "flac".into()],
        "wav" => vec!["-f".into(), "wav".into()],
        "avi" => vec!["-f".into(), "avi".into()],
        "flv" => vec!["-f".into(), "flv".into()],
        _ => vec![],
    }
}

/// Decide output extension and ffmpeg codec arguments for `--extract-audio`.
///
/// `acodec` is the codec of the downloaded file; `quality` is yt-dlp's
/// `--audio-quality` (0 best .. 10 worst, or a bitrate such as `128K`).
pub fn audio_plan(target: AudioFormat, acodec: Option<&str>, quality: &str) -> (String, Vec<String>) {
    let ac = acodec.unwrap_or("").to_ascii_lowercase();
    let copy = |ext: &str| (ext.to_owned(), vec!["-c:a".to_owned(), "copy".to_owned()]);
    let vbr: Option<u32> = quality.trim().parse::<f64>().ok().map(|q| q.clamp(0.0, 10.0) as u32);
    let bitrate = |kbps_for_q: &dyn Fn(u32) -> u32| -> Vec<String> {
        match vbr {
            Some(q) => vec!["-b:a".into(), format!("{}k", kbps_for_q(q))],
            None => vec!["-b:a".into(), quality.trim().to_ascii_lowercase()],
        }
    };
    let table = |q: u32| [320, 288, 256, 224, 192, 160, 128, 112, 96, 80, 64][q.min(10) as usize];
    match target {
        AudioFormat::Best => {
            if ac.starts_with("mp4a") || ac == "aac" {
                copy("m4a")
            } else if ac.starts_with("opus") {
                copy("opus")
            } else if ac.starts_with("vorbis") {
                copy("ogg")
            } else if ac.starts_with("mp3") {
                copy("mp3")
            } else if ac.starts_with("flac") {
                copy("flac")
            } else {
                // Unknown codec: fall back to a widely playable re-encode.
                audio_plan(AudioFormat::Mp3, acodec, quality)
            }
        }
        AudioFormat::Mp3 => {
            if ac.starts_with("mp3") && vbr.is_some() {
                return copy("mp3");
            }
            let mut a = vec!["-c:a".to_owned(), "libmp3lame".to_owned()];
            match vbr {
                Some(q) => a.extend(["-q:a".to_owned(), q.min(9).to_string()]),
                None => a.extend(bitrate(&table)),
            }
            ("mp3".into(), a)
        }
        AudioFormat::Aac | AudioFormat::M4a => {
            if (ac.starts_with("mp4a") || ac == "aac") && vbr.is_some() {
                return copy("m4a");
            }
            let mut a = vec!["-c:a".to_owned(), "aac".to_owned()];
            a.extend(bitrate(&table));
            ("m4a".into(), a)
        }
        AudioFormat::Opus => {
            if ac.starts_with("opus") && vbr.is_some() {
                return copy("opus");
            }
            let mut a = vec!["-c:a".to_owned(), "libopus".to_owned()];
            a.extend(bitrate(&|q| table(q).min(256)));
            ("opus".into(), a)
        }
        AudioFormat::Vorbis => {
            if ac.starts_with("vorbis") && vbr.is_some() {
                return copy("ogg");
            }
            let mut a = vec!["-c:a".to_owned(), "libvorbis".to_owned()];
            match vbr {
                Some(q) => a.extend(["-q:a".to_owned(), (10 - q).to_string()]),
                None => a.extend(bitrate(&table)),
            }
            ("ogg".into(), a)
        }
        AudioFormat::Flac => ("flac".into(), vec!["-c:a".into(), "flac".into()]),
        AudioFormat::Alac => ("m4a".into(), vec!["-c:a".into(), "alac".into()]),
        AudioFormat::Wav => ("wav".into(), vec!["-c:a".into(), "pcm_s16le".into()]),
    }
}
