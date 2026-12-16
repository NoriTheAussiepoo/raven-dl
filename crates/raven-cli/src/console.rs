//! Terminal output: status lines, warnings, progress, and the `-F` table.

use std::io::{IsTerminal, Write};
use std::sync::Mutex;
use std::time::Instant;

use raven_dl::utils::{format_bytes, format_duration};
use raven_dl::{Format, MediaInfo, Progress, Reporter};

pub struct Console {
    pub quiet: bool,
    pub no_warnings: bool,
    pub verbose: bool,
    pub newline: bool,
    pub no_progress: bool,
    tty: bool,
    state: Mutex<ProgressState>,
}

#[derive(Default)]
struct ProgressState {
    /// Length of the progress line on screen (0 when none is shown).
    shown: usize,
    last: Option<Instant>,
}

impl Console {
    pub fn new(quiet: bool, no_warnings: bool, verbose: bool, newline: bool, no_progress: bool) -> Self {
        Self {
            quiet,
            no_warnings,
            verbose,
            newline,
            no_progress,
            tty: std::io::stdout().is_terminal(),
            state: Mutex::new(ProgressState::default()),
        }
    }

    /// Finish an in-place progress line before printing something else.
    fn clear_progress(&self) {
        if let Ok(mut s) = self.state.lock() {
            if s.shown > 0 {
                println!();
                s.shown = 0;
            }
        }
    }

    /// Output that was asked for (JSON, --print): always shown.
    pub fn out(&self, text: &str) {
        self.clear_progress();
        let mut stdout = std::io::stdout().lock();
        let _ = writeln!(stdout, "{text}");
        let _ = stdout.flush();
    }

    pub fn error(&self, msg: &str) {
        self.clear_progress();
        eprintln!("ERROR: {msg}");
    }
}

impl Reporter for Console {
    fn info(&self, msg: &str) {
        if !self.quiet {
            self.clear_progress();
            println!("{msg}");
        }
    }

    fn warning(&self, msg: &str) {
        if !self.no_warnings {
            self.clear_progress();
            eprintln!("WARNING: {msg}");
        }
    }

    fn debug(&self, msg: &str) {
        if self.verbose {
            self.clear_progress();
            eprintln!("[debug] {msg}");
        }
    }

    fn progress(&self, p: &Progress) {
        if self.quiet || self.no_progress {
            return;
        }
        let Ok(mut s) = self.state.lock() else { return };
        let now = Instant::now();
        let in_place = self.tty && !self.newline;
        let interval = if in_place { 0.1 } else { 1.0 };
        if !p.finished && s.last.is_some_and(|t| now.duration_since(t).as_secs_f64() < interval) {
            return;
        }
        s.last = Some(now);
        let line = progress_line(p);
        let mut out = std::io::stdout().lock();
        if in_place {
            let pad = s.shown.saturating_sub(line.chars().count());
            let _ = write!(out, "\r{line}{}", " ".repeat(pad));
            s.shown = line.chars().count();
            if p.finished {
                let _ = writeln!(out);
                s.shown = 0;
            }
        } else {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
    }
}

fn rate(speed: Option<f64>) -> String {
    match speed {
        Some(s) if s > 0.0 => format!("{}/s", format_bytes(s)),
        _ => "Unknown B/s".into(),
    }
}

fn progress_line(p: &Progress) -> String {
    if let Some((done, total)) = p.media_time {
        let pct = total.filter(|t| *t > 0.0).map(|t| format!(" ({:.1}%)", (done / t * 100.0).min(100.0)));
        let total = total.map(|t| format!(" of {}", format_duration(t))).unwrap_or_default();
        let size = if p.downloaded > 0 { format!(", {}", format_bytes(p.downloaded as f64)) } else { String::new() };
        if p.finished {
            return format!("[download] 100% {}{size} in {}", format_duration(done), format_duration(p.elapsed));
        }
        return format!("[download] {}{total}{}{size}", format_duration(done), pct.unwrap_or_default());
    }
    if p.finished {
        return format!(
            "[download] 100% of {:>10} in {} at {}",
            format_bytes(p.downloaded as f64),
            format_duration(p.elapsed),
            rate(if p.elapsed > 0.0 { Some(p.downloaded as f64 / p.elapsed) } else { p.speed })
        );
    }
    match p.total {
        Some(total) if total > 0 => format!(
            "[download] {:>5.1}% of {:>10} at {:>12} ETA {}",
            p.downloaded as f64 / total as f64 * 100.0,
            format_bytes(total as f64),
            rate(p.speed),
            p.eta.map(format_duration).unwrap_or_else(|| "Unknown".into())
        ),
        _ => format!("[download] {:>10} at {:>12}", format_bytes(p.downloaded as f64), rate(p.speed)),
    }
}

// ---------------------------------------------------------------- -F

fn kbps(v: Option<f64>) -> String {
    v.map(|x| format!("{x:.0}k")).unwrap_or_default()
}

fn codec(c: Option<&str>) -> String {
    c.unwrap_or("unknown").to_owned()
}

/// yt-dlp-style format table, worst first.
pub fn format_table(info: &MediaInfo) -> String {
    let header = [
        "ID",
        "EXT",
        "RESOLUTION",
        "FPS",
        "CH",
        "│",
        "FILESIZE",
        "TBR",
        "PROTO",
        "│",
        "VCODEC",
        "VBR",
        "ACODEC",
        "ABR",
        "ASR",
        "MORE INFO",
    ];
    let right =
        [false, false, false, true, true, false, true, true, false, false, false, true, false, true, true, false];
    let mut rows: Vec<Vec<String>> = Vec::new();
    for f in &info.formats {
        rows.push(format_row(f, info.duration));
    }
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for r in &rows {
        for (i, c) in r.iter().enumerate() {
            widths[i] = widths[i].max(c.chars().count());
        }
    }
    let render = |cells: &[String]| -> String {
        let mut parts = Vec::new();
        for (i, c) in cells.iter().enumerate() {
            let pad = widths[i].saturating_sub(c.chars().count());
            let last = i + 1 == cells.len();
            parts.push(if right[i] {
                format!("{}{c}", " ".repeat(pad))
            } else if last {
                c.clone()
            } else {
                format!("{c}{}", " ".repeat(pad))
            });
        }
        parts.join(" ").trim_end().to_owned()
    };
    let head: Vec<String> = header.iter().map(|s| s.to_string()).collect();
    let mut out = vec![render(&head)];
    let rule: Vec<String> = widths
        .iter()
        .enumerate()
        .map(|(i, w)| if header[i] == "│" { "┼".to_owned() } else { "─".repeat(*w) })
        .collect();
    out.push(rule.join("─"));
    for r in rows {
        out.push(render(&r));
    }
    out.join("\n")
}

fn format_row(f: &Format, duration: Option<f64>) -> Vec<String> {
    let size = match (f.filesize, f.filesize_approx) {
        (Some(s), _) => format_bytes(s as f64),
        (None, Some(s)) => format!("≈{}", format_bytes(s as f64)),
        (None, None) => match (f.tbr, duration) {
            (Some(t), Some(d)) => format!("≈{}", format_bytes(t * 125.0 * d)),
            _ => String::new(),
        },
    };
    let audio_only = f.is_audio_only();
    let video_only = f.is_video_only();
    let mut more: Vec<String> = Vec::new();
    if let Some(l) = &f.language {
        more.push(format!("[{l}]"));
    }
    if let Some(n) = &f.format_note {
        more.push(n.clone());
    }
    if let Some(c) = &f.container {
        more.push(c.clone());
    }
    if f.dynamic_range.as_deref().is_some_and(|d| d != "SDR") {
        more.push(f.dynamic_range.clone().unwrap_or_default());
    }
    vec![
        f.format_id.clone(),
        f.ext.clone(),
        if audio_only { "audio only".into() } else { f.resolution() },
        f.fps.map(|x| format!("{x:.0}")).unwrap_or_default(),
        f.audio_channels.map(|c| c.to_string()).unwrap_or_default(),
        "│".into(),
        size,
        kbps(f.tbr),
        f.protocol.as_str().into(),
        "│".into(),
        if audio_only { "audio only".into() } else { codec(f.vcodec.as_deref()) },
        kbps(f.vbr),
        if video_only { "video only".into() } else { codec(f.acodec.as_deref()) },
        kbps(f.abr),
        f.asr.map(|a| format!("{}k", a / 1000)).unwrap_or_default(),
        more.join(", "),
    ]
}
