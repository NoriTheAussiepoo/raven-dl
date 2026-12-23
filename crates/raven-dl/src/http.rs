//! HTTP client: reqwest plus a shared cookie jar, default browser headers and retries.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, Response};
use reqwest_cookie_store::{CookieStore, CookieStoreMutex, RawCookie};
use serde_json::Value;
use url::Url;

use crate::context::{Reporter, Silent};
use crate::error::{Error, Result, http_reason};

/// The browser User-Agent Raven sends by default (yt-dlp picks a recent Chrome too).
pub const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36";

#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub proxy: Option<String>,
    pub timeout: Duration,
    pub retries: u32,
    pub no_check_certificate: bool,
    pub cookies_file: Option<std::path::PathBuf>,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            user_agent: None,
            referer: None,
            extra_headers: Vec::new(),
            proxy: None,
            timeout: Duration::from_secs(20),
            retries: 10,
            no_check_certificate: false,
            cookies_file: None,
        }
    }
}

/// Body of a request.
#[derive(Debug, Clone)]
pub enum Body {
    Json(Value),
    Form(Vec<(String, String)>),
}

/// A request description that can be sent (and re-sent on retry).
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub query: Vec<(String, String)>,
    pub body: Option<Body>,
    /// Range header value, e.g. `bytes=0-1023`.
    pub range: Option<String>,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self { method: Method::GET, url: url.into(), headers: vec![], query: vec![], body: None, range: None }
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self { method: Method::POST, ..Self::get(url) }
    }

    pub fn header(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.headers.push((k.into(), v.into()));
        self
    }

    pub fn headers<I, K, V>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        self.headers.extend(it.into_iter().map(|(k, v)| (k.into(), v.into())));
        self
    }

    pub fn query(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.query.push((k.into(), v.into()));
        self
    }

    pub fn json(mut self, v: Value) -> Self {
        self.body = Some(Body::Json(v));
        self
    }

    pub fn form(mut self, pairs: Vec<(String, String)>) -> Self {
        self.body = Some(Body::Form(pairs));
        self
    }

    pub fn range(mut self, r: impl Into<String>) -> Self {
        self.range = Some(r.into());
        self
    }
}

/// Shared HTTP client. Cheap to clone.
#[derive(Clone)]
pub struct HttpClient {
    client: reqwest::Client,
    jar: Arc<CookieStoreMutex>,
    opts: Arc<HttpOptions>,
    reporter: Arc<dyn Reporter>,
}

impl HttpClient {
    pub fn new(opts: HttpOptions) -> Result<Self> {
        let store = match &opts.cookies_file {
            Some(path) => load_netscape_cookies(path)?,
            None => CookieStore::default(),
        };
        let jar = Arc::new(CookieStoreMutex::new(store));

        let mut headers = HeaderMap::new();
        let ua = opts.user_agent.clone().unwrap_or_else(|| DEFAULT_USER_AGENT.to_owned());
        headers.insert(reqwest::header::USER_AGENT, hv(&ua)?);
        headers.insert(
            reqwest::header::ACCEPT,
            HeaderValue::from_static("text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
        );
        headers.insert(reqwest::header::ACCEPT_LANGUAGE, HeaderValue::from_static("en-us,en;q=0.5"));
        headers.insert("Sec-Fetch-Mode", HeaderValue::from_static("navigate"));
        if let Some(r) = &opts.referer {
            headers.insert(reqwest::header::REFERER, hv(r)?);
        }
        for (k, v) in &opts.extra_headers {
            headers.insert(hn(k)?, hv(v)?);
        }

        let mut builder = reqwest::Client::builder()
            .cookie_provider(jar.clone())
            .default_headers(headers)
            .connect_timeout(opts.timeout)
            .read_timeout(opts.timeout)
            .redirect(reqwest::redirect::Policy::limited(10));
        if let Some(p) = &opts.proxy {
            if p.is_empty() {
                builder = builder.no_proxy();
            } else {
                builder = builder.proxy(reqwest::Proxy::all(p)?);
            }
        }
        if opts.no_check_certificate {
            builder = builder.danger_accept_invalid_certs(true);
        }
        Ok(Self { client: builder.build()?, jar, opts: Arc::new(opts), reporter: Arc::new(Silent) })
    }

    /// Tell `reporter` whenever a request is retried.
    pub fn with_reporter(mut self, reporter: Arc<dyn Reporter>) -> Self {
        self.reporter = reporter;
        self
    }

    /// Warn that something failed and is about to be tried again.
    pub(crate) fn report_retry(&self, what: &str, reason: &str, attempt: u32, max: u32) {
        self.reporter.warning(&format!("{what}: {reason}. Retrying ({attempt}/{max})..."));
    }

    pub fn options(&self) -> &HttpOptions {
        &self.opts
    }

    pub fn user_agent(&self) -> String {
        self.opts.user_agent.clone().unwrap_or_else(|| DEFAULT_USER_AGENT.to_owned())
    }

    // ------------------------------------------------------------ cookies

    /// Value of cookie `name` that would be sent to `url`.
    pub fn cookie(&self, url: &str, name: &str) -> Option<String> {
        let url = Url::parse(url).ok()?;
        let store = self.jar.lock().ok()?;
        store.matches(&url).into_iter().find(|c| c.name() == name).map(|c| c.value().to_owned())
    }

    /// Set a cookie for `domain` (a leading dot means "and subdomains").
    pub fn set_cookie(&self, domain: &str, name: &str, value: &str) {
        let host = domain.trim_start_matches('.');
        let Ok(url) = Url::parse(&format!("https://{host}/")) else { return };
        let raw = format!("{name}={value}; Domain={host}; Path=/; Secure");
        if let (Ok(cookie), Ok(mut store)) = (RawCookie::parse(raw), self.jar.lock()) {
            let _ = store.insert_raw(&cookie, &url);
        }
    }

    pub fn remove_cookie(&self, domain: &str, name: &str) {
        if let Ok(mut store) = self.jar.lock() {
            let host = domain.trim_start_matches('.');
            store.remove(host, "/", name);
        }
    }

    // ------------------------------------------------------------ requests

    /// Send a request, retrying transient failures. Returns the response even for
    /// error status codes; use [`HttpClient::send`] to treat those as errors.
    pub async fn send_raw(&self, req: &Request) -> Result<Response> {
        let host = Url::parse(&req.url).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default();
        let what = format!("Request to {host} failed");
        let mut attempt = 0;
        loop {
            match self.build(req)?.send().await {
                Ok(resp) if resp.status().is_server_error() && attempt < self.opts.retries.min(3) => {
                    tracing::debug!("HTTP {} for {}, retrying", resp.status(), req.url);
                    let max = self.opts.retries.min(3);
                    self.report_retry(&what, &format!("HTTP Error {}", resp.status()), attempt + 1, max);
                }
                Ok(resp) => return Ok(resp),
                Err(e) if attempt < self.opts.retries && (e.is_timeout() || e.is_connect() || e.is_request()) => {
                    tracing::debug!("request error for {}: {e}; retrying", req.url);
                    self.report_retry(&what, &http_reason(&e), attempt + 1, self.opts.retries);
                }
                Err(e) => return Err(e.into()),
            }
            attempt += 1;
            tokio::time::sleep(Duration::from_millis(500 * u64::from(attempt.min(6)))).await;
        }
    }

    /// Send a request; HTTP status >= 400 becomes [`Error::HttpStatus`].
    pub async fn send(&self, req: &Request) -> Result<Response> {
        let resp = self.send_raw(req).await?;
        check_status(resp)
    }

    pub async fn text(&self, req: &Request) -> Result<(String, Url)> {
        let resp = self.send(req).await?;
        let url = resp.url().clone();
        Ok((resp.text().await?, url))
    }

    pub async fn get_text(&self, url: &str) -> Result<String> {
        Ok(self.text(&Request::get(url)).await?.0)
    }

    pub async fn json(&self, req: &Request) -> Result<Value> {
        let resp = self.send(req).await?;
        let text = resp.text().await?;
        serde_json::from_str(&text).map_err(|e| Error::Extractor(format!("Failed to parse JSON from {}: {e}", req.url)))
    }

    fn build(&self, req: &Request) -> Result<reqwest::RequestBuilder> {
        let mut rb = self.client.request(req.method.clone(), &req.url);
        if !req.query.is_empty() {
            rb = rb.query(&req.query);
        }
        let mut headers = HeaderMap::new();
        for (k, v) in &req.headers {
            headers.insert(hn(k)?, hv(v)?);
        }
        if let Some(r) = &req.range {
            headers.insert(reqwest::header::RANGE, hv(r)?);
        }
        rb = rb.headers(headers);
        match &req.body {
            Some(Body::Json(v)) => rb = rb.json(v),
            Some(Body::Form(pairs)) => rb = rb.form(pairs),
            None => {}
        }
        Ok(rb)
    }
}

pub fn check_status(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_client_error() || status.is_server_error() {
        return Err(Error::HttpStatus {
            status: status.as_u16(),
            reason: status.canonical_reason().unwrap_or("").to_owned(),
            url: resp.url().to_string(),
        });
    }
    Ok(resp)
}

fn hn(k: &str) -> Result<HeaderName> {
    HeaderName::from_bytes(k.as_bytes()).map_err(|_| Error::InvalidInput(format!("invalid header name {k:?}")))
}

fn hv(v: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(v).map_err(|_| Error::InvalidInput(format!("invalid header value {v:?}")))
}

/// Read a Netscape/Mozilla `cookies.txt` file (the format browser extensions export).
pub fn load_netscape_cookies(path: &Path) -> Result<CookieStore> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::InvalidInput(format!("cannot read cookies file {}: {e}", path.display())))?;
    let mut store = CookieStore::default();
    let now = crate::utils::now_unix();
    let mut loaded = 0usize;
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() < 7 {
            continue;
        }
        let (domain, subdomains, path, secure, expires, name, value) =
            (fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6]);
        let expires: i64 = expires.parse().unwrap_or(0);
        if expires != 0 && expires < now {
            continue;
        }
        let host = domain.trim_start_matches('.');
        let Ok(url) = Url::parse(&format!("https://{host}{path}")) else { continue };
        let mut raw = format!("{name}={value}; Path={path}");
        if subdomains.eq_ignore_ascii_case("TRUE") || domain.starts_with('.') {
            raw.push_str(&format!("; Domain={host}"));
        }
        if secure.eq_ignore_ascii_case("TRUE") {
            raw.push_str("; Secure");
        }
        if expires > now {
            raw.push_str(&format!("; Max-Age={}", expires - now));
        }
        if let Ok(cookie) = RawCookie::parse(raw) {
            if store.insert_raw(&cookie, &url).is_ok() {
                loaded += 1;
            }
        }
    }
    tracing::debug!("loaded {loaded} cookies from {}", path.display());
    Ok(store)
}
