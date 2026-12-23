//! Downloading the bytes of one format.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;

use crate::error::{Error, Result};
use crate::ffmpeg::Ffmpeg;
use crate::http::{HttpClient, Request, check_status};
use crate::info::{Format, Protocol};

/// Progress of a running download.
#[derive(Debug, Clone)]
pub struct Progress {
    pub filename: PathBuf,
    pub downloaded: u64,
    pub total: Option<u64>,
    /// Bytes per second.
    pub speed: Option<f64>,
    /// Seconds remaining.
    pub eta: Option<f64>,
    pub elapsed: f64,
    pub finished: bool,
    /// For streams downloaded by ffmpeg: media seconds done / total.
    pub media_time: Option<(f64, Option<f64>)>,
}

pub type ProgressFn<'a> = &'a (dyn Fn(&Progress) + Send + Sync);

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Resume `.part` files.
    pub continue_dl: bool,
    /// Write to `<name>.part` first, then rename.
    pub use_part: bool,
    /// Max bytes per second.
    pub rate_limit: Option<u64>,
    /// Override the format's chunk size.
    pub chunk_size: Option<u64>,
    pub retries: u32,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self { continue_dl: true, use_part: true, rate_limit: None, chunk_size: None, retries: 10 }
    }
}

pub fn part_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

/// Download `fmt` to `dest`.
pub async fn download(
    http: &HttpClient,
    ffmpeg: Option<&Ffmpeg>,
    fmt: &Format,
    dest: &Path,
    duration: Option<f64>,
    opts: &DownloadOptions,
    progress: ProgressFn<'_>,
) -> Result<()> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent).await?;
    }
    match fmt.protocol {
        Protocol::Https => http_download(http, fmt, dest, opts, progress).await,
        Protocol::M3u8 => {
            let ffmpeg = ffmpeg.ok_or_else(|| Error::Ffmpeg(crate::ffmpeg::MISSING_FFMPEG.into()))?;
            let tmp = part_path(dest);
            let mut headers: Vec<(String, String)> =
                fmt.http_headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
                headers.push(("User-Agent".into(), http.user_agent()));
            }
            let start = Instant::now();
            let name = dest.to_path_buf();
            let cb = move |t: f64| {
                progress(&Progress {
                    filename: name.clone(),
                    downloaded: 0,
                    total: None,
                    speed: None,
                    eta: duration.filter(|d| *d > 0.0 && t > 0.0).map(|d| {
                        let el = start.elapsed().as_secs_f64();
                        el / t * (d - t).max(0.0)
                    }),
                    elapsed: start.elapsed().as_secs_f64(),
                    finished: false,
                    media_time: Some((t, duration)),
                })
            };
            ffmpeg.download_hls(&fmt.url, &headers, &tmp, &cb).await?;
            tokio::fs::rename(&tmp, dest).await?;
            let size = tokio::fs::metadata(dest).await.map(|m| m.len()).unwrap_or(0);
            progress(&Progress {
                filename: dest.to_path_buf(),
                downloaded: size,
                total: Some(size),
                speed: None,
                eta: None,
                elapsed: start.elapsed().as_secs_f64(),
                finished: true,
                media_time: None,
            });
            Ok(())
        }
    }
}

struct Tracker<'a> {
    name: PathBuf,
    start: Instant,
    last_emit: Instant,
    resumed_from: u64,
    downloaded: u64,
    total: Option<u64>,
    rate_limit: Option<u64>,
    progress: ProgressFn<'a>,
}

impl Tracker<'_> {
    fn speed(&self) -> Option<f64> {
        let el = self.start.elapsed().as_secs_f64();
        (el > 0.05).then(|| (self.downloaded - self.resumed_from) as f64 / el)
    }

    fn emit(&mut self, finished: bool) {
        if !finished && self.last_emit.elapsed() < Duration::from_millis(150) {
            return;
        }
        self.last_emit = Instant::now();
        let speed = self.speed();
        let eta = match (self.total, speed) {
            (Some(t), Some(s)) if s > 0.0 && t >= self.downloaded => Some((t - self.downloaded) as f64 / s),
            _ => None,
        };
        (self.progress)(&Progress {
            filename: self.name.clone(),
            downloaded: self.downloaded,
            total: self.total,
            speed,
            eta,
            elapsed: self.start.elapsed().as_secs_f64(),
            finished,
            media_time: None,
        });
    }

    async fn throttle(&self) {
        let Some(limit) = self.rate_limit.filter(|l| *l > 0) else { return };
        let el = self.start.elapsed().as_secs_f64();
        let expected = (self.downloaded - self.resumed_from) as f64 / limit as f64;
        if expected > el {
            tokio::time::sleep(Duration::from_secs_f64((expected - el).min(5.0))).await;
        }
    }
}

/// Parse `bytes 0-99/1234` → (start, total).
fn content_range(resp: &reqwest::Response) -> Option<(u64, Option<u64>)> {
    let v = resp.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let v = v.strip_prefix("bytes ")?;
    let (range, total) = v.split_once('/')?;
    let start = range.split('-').next()?.parse().ok()?;
    Some((start, total.parse().ok()))
}

async fn http_download(
    http: &HttpClient,
    fmt: &Format,
    dest: &Path,
    opts: &DownloadOptions,
    progress: ProgressFn<'_>,
) -> Result<()> {
    let tmp = if opts.use_part { part_path(dest) } else { dest.to_path_buf() };
    let mut resume_from = 0u64;
    if opts.continue_dl {
        if let Ok(meta) = tokio::fs::metadata(&tmp).await {
            resume_from = meta.len();
        }
    }
    if let (Some(total), true) = (fmt.filesize, resume_from > 0) {
        if resume_from == total {
            tokio::fs::rename(&tmp, dest).await?;
            return Ok(());
        }
        if resume_from > total {
            resume_from = 0;
        }
    }
    let mut file =
        if resume_from > 0 { OpenOptions::new().append(true).open(&tmp).await? } else { File::create(&tmp).await? };

    let chunk = opts.chunk_size.or(fmt.http_chunk_size).filter(|c| *c > 0);
    let headers: Vec<(String, String)> = fmt.http_headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let now = Instant::now();
    let mut t = Tracker {
        name: dest.to_path_buf(),
        start: now,
        last_emit: now - Duration::from_secs(1),
        resumed_from: resume_from,
        downloaded: resume_from,
        total: fmt.filesize,
        rate_limit: opts.rate_limit,
        progress,
    };
    let mut retries_left = opts.retries;

    loop {
        if t.total.is_some_and(|total| t.downloaded >= total) {
            break;
        }
        let range = match (chunk, t.total) {
            (Some(c), Some(total)) => Some(format!("bytes={}-{}", t.downloaded, (t.downloaded + c - 1).min(total - 1))),
            (Some(c), None) => Some(format!("bytes={}-{}", t.downloaded, t.downloaded + c - 1)),
            (None, _) if t.downloaded > 0 => Some(format!("bytes={}-", t.downloaded)),
            (None, _) => None,
        };
        let mut req = Request::get(&fmt.url).headers(headers.clone());
        if let Some(r) = &range {
            req = req.range(r.clone());
        }
        let result: Result<bool> = async {
            let resp = http.send_raw(&req).await?;
            if resp.status().as_u16() == 416 {
                // Range not satisfiable: we already have everything.
                if t.total.is_none() {
                    t.total = Some(t.downloaded);
                }
                return Ok(true);
            }
            let resp = check_status(resp)?;
            let partial = resp.status().as_u16() == 206;
            if range.is_some() && !partial && t.downloaded > 0 {
                // Server ignored the range: start over.
                file.set_len(0).await?;
                t.downloaded = 0;
                t.resumed_from = 0;
            }
            if partial {
                if let Some((_, Some(total))) = content_range(&resp) {
                    t.total = Some(total);
                }
            } else if t.total.is_none() {
                t.total = resp.content_length();
            }
            let mut got = 0u64;
            let mut stream = resp.bytes_stream();
            while let Some(bytes) = stream.next().await {
                let bytes = bytes?;
                file.write_all(&bytes).await?;
                got += bytes.len() as u64;
                t.downloaded += bytes.len() as u64;
                t.emit(false);
                t.throttle().await;
            }
            // A chunked request that returned less than asked means the end.
            let done = match (chunk, partial) {
                (Some(c), true) => got < c || t.total.is_some_and(|total| t.downloaded >= total),
                _ => true,
            };
            if got == 0 && chunk.is_some() {
                return Ok(true);
            }
            Ok(done)
        }
        .await;
        match result {
            Ok(true) => break,
            Ok(false) => continue,
            Err(e) if e.is_transient() && retries_left > 0 => {
                retries_left -= 1;
                tracing::debug!("download error: {e}; retrying ({retries_left} left)");
                http.report_retry("Download interrupted", &e.short_reason(), opts.retries - retries_left, opts.retries);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            Err(e) => {
                file.flush().await.ok();
                return Err(e);
            }
        }
    }
    file.flush().await?;
    drop(file);
    if let Some(total) = t.total {
        if t.downloaded < total {
            return Err(Error::Extractor(format!("Download incomplete: got {} of {} bytes", t.downloaded, total)));
        }
    }
    if t.downloaded == 0 {
        return Err(Error::Extractor("The downloaded file is empty".into()));
    }
    t.total = Some(t.downloaded);
    t.emit(true);
    if tmp != dest {
        tokio::fs::rename(&tmp, dest).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::context::Reporter;
    use crate::http::HttpOptions;

    #[derive(Default)]
    struct Warnings(Mutex<Vec<String>>);
    impl Reporter for Warnings {
        fn warning(&self, msg: &str) {
            self.0.lock().unwrap().push(msg.to_owned());
        }
    }

    /// The server hangs up halfway through; the download resumes and says so.
    #[tokio::test]
    async fn interrupted_download_resumes_with_a_warning() {
        let body: Vec<u8> = (0..1000u32).map(|i| i as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v.mp4?token=secret", listener.local_addr().unwrap());
        let served = body.clone();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for i in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0, "client closed early");
                    req.extend_from_slice(&buf[..n]);
                }
                requests.push(String::from_utf8_lossy(&req).to_lowercase());
                if i == 0 {
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n").unwrap();
                    s.write_all(&served[..400]).unwrap();
                } else {
                    s.write_all(
                        b"HTTP/1.1 206 Partial Content\r\nContent-Length: 600\r\n\
                          Content-Range: bytes 400-999/1000\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
                    s.write_all(&served[400..]).unwrap();
                }
            }
            requests
        });

        let dir = std::env::temp_dir().join(format!("raven-retry-{}", std::process::id()));
        let dest = dir.join("v.mp4");
        let warnings = Arc::new(Warnings::default());
        let opts = HttpOptions { proxy: Some(String::new()), ..Default::default() };
        let http = HttpClient::new(opts).unwrap().with_reporter(warnings.clone());
        let fmt = Format { url, ..Default::default() };
        let result = download(&http, None, &fmt, &dest, None, &DownloadOptions::default(), &|_| {}).await;
        let got = std::fs::read(&dest);
        std::fs::remove_dir_all(&dir).ok();

        result.unwrap();
        assert_eq!(got.unwrap(), body);
        assert!(server.join().unwrap()[1].contains("range: bytes=400-"));
        let w = warnings.0.lock().unwrap();
        assert_eq!(w.len(), 1, "{w:?}");
        assert!(w[0].starts_with("Download interrupted: ") && w[0].ends_with("Retrying (1/10)..."), "{w:?}");
        assert!(!w[0].contains("secret"), "{w:?}");
        println!("{}", w[0]);
    }
}
