//! Shared state passed to extractors: HTTP client, options, messages, caches.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::OnceCell;

use crate::download::Progress;
use crate::error::Result;
use crate::http::HttpClient;
use crate::jsc::JsRuntime;
use crate::options::Options;

/// Receives messages and progress from the library. All methods default to no-ops.
pub trait Reporter: Send + Sync {
    /// Normal status lines, e.g. `[youtube] abc: Downloading webpage`.
    fn info(&self, _msg: &str) {}
    fn warning(&self, _msg: &str) {}
    fn debug(&self, _msg: &str) {}
    fn progress(&self, _p: &Progress) {}
}

/// A reporter that ignores everything.
pub struct Silent;
impl Reporter for Silent {}

/// Small JSON cache on disk (`<cache dir>/raven/<section>/<key>.json`).
#[derive(Debug, Clone)]
pub struct Cache {
    dir: Option<PathBuf>,
}

impl Cache {
    pub fn new(opts: &Options) -> Self {
        if opts.no_cache {
            return Self { dir: None };
        }
        let dir = opts.cache_dir.clone().or_else(|| dirs::cache_dir().map(|d| d.join("raven")));
        Self { dir }
    }

    fn path(&self, section: &str, key: &str) -> Option<PathBuf> {
        let safe: String =
            key.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
        Some(self.dir.as_ref()?.join(section).join(format!("{safe}.json")))
    }

    pub fn load(&self, section: &str, key: &str) -> Option<Value> {
        let p = self.path(section, key)?;
        serde_json::from_slice(&std::fs::read(p).ok()?).ok()
    }

    pub fn store(&self, section: &str, key: &str, value: &Value) {
        let Some(p) = self.path(section, key) else { return };
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, value.to_string());
    }
}

/// Everything an extractor needs.
pub struct Context {
    pub http: HttpClient,
    pub opts: Arc<Options>,
    pub reporter: Arc<dyn Reporter>,
    pub cache: Cache,
    js_runtime: OnceCell<Option<JsRuntime>>,
}

impl Context {
    pub fn new(opts: Arc<Options>, reporter: Arc<dyn Reporter>) -> Result<Self> {
        let http = HttpClient::new(opts.http.clone())?.with_reporter(reporter.clone());
        Ok(Self { cache: Cache::new(&opts), http, opts, reporter, js_runtime: OnceCell::new() })
    }

    /// `[ie] id: message`
    pub fn to_screen(&self, ie: &str, id: Option<&str>, msg: &str) {
        match id {
            Some(id) => self.reporter.info(&format!("[{ie}] {id}: {msg}")),
            None => self.reporter.info(&format!("[{ie}] {msg}")),
        }
    }

    pub fn warn(&self, msg: &str) {
        self.reporter.warning(msg);
    }

    pub fn debug(&self, msg: &str) {
        if self.opts.verbose {
            self.reporter.debug(msg);
        }
        tracing::debug!("{msg}");
    }

    /// The JavaScript runtime for YouTube challenges (detected once, on first use).
    pub async fn js_runtime(&self) -> Option<&JsRuntime> {
        self.js_runtime
            .get_or_init(|| async {
                let (rt, notes) = crate::jsc::detect(&self.opts.js_runtime).await;
                for n in &notes {
                    self.debug(&format!("[jsc] {n}"));
                }
                match &rt {
                    Some(rt) => self.debug(&format!("[jsc] Using JavaScript runtime: {rt}")),
                    None => self.warn(
                        "No usable JavaScript runtime was found; YouTube formats that need the player's \
                         JavaScript challenges solved will be missing. Install deno or node, or use a Raven \
                         build with the built-in QuickJS",
                    ),
                }
                rt
            })
            .await
            .as_ref()
    }

    pub async fn sleep_between_requests(&self) {
        if let Some(s) = self.opts.sleep_requests.filter(|s| *s > 0.0) {
            tokio::time::sleep(std::time::Duration::from_secs_f64(s)).await;
        }
    }
}
