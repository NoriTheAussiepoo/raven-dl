//! Error type shared by the whole library.

use std::fmt;

/// Every fallible operation in Raven returns this error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// No extractor accepts the URL.
    #[error("unsupported URL: {0}")]
    UnsupportedUrl(String),

    /// The site answered, but the page or API did not contain what we needed.
    #[error("{0}")]
    Extractor(String),

    /// The content needs an account (pass cookies with `--cookies`).
    #[error("{0}")]
    LoginRequired(String),

    /// The content is not available from the current country.
    #[error("{0}")]
    GeoRestricted(String),

    /// The video exists but no downloadable format was found.
    #[error("{0}")]
    NoFormats(String),

    /// An HTTP request finished with a status code we treat as failure.
    #[error("HTTP Error {status}: {reason} ({url})")]
    HttpStatus { status: u16, reason: String, url: String },

    /// The format selector did not match any format, or could not be parsed.
    #[error("{0}")]
    FormatSelection(String),

    /// ffmpeg is missing or failed.
    #[error("{0}")]
    Ffmpeg(String),

    /// The YouTube JavaScript challenge could not be solved.
    #[error("{0}")]
    JsChallenge(String),

    /// The user asked for something invalid (bad option value, bad template...).
    #[error("{0}")]
    InvalidInput(String),

    #[error(transparent)]
    Http(#[from] reqwest::Error),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Url(#[from] url::ParseError),
}

impl Error {
    pub fn extractor(msg: impl fmt::Display) -> Self {
        Error::Extractor(msg.to_string())
    }

    /// True for HTTP 403/429 responses, which usually mean blocking or rate limiting.
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Error::HttpStatus { status: 403 | 429, .. })
    }

    /// A one-line reason for retry messages, without the request URL (media URLs
    /// are very long and carry access tokens).
    pub(crate) fn short_reason(&self) -> String {
        match self {
            Error::Http(e) => http_reason(e),
            Error::HttpStatus { status, reason, .. } => format!("HTTP Error {status}: {reason}"),
            e => e.to_string(),
        }
    }

    /// True for errors that are worth retrying (network trouble, 5xx).
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(e) => {
                // A connection lost mid-body arrives as a decode error wrapping a body error.
                let lost_body = std::error::Error::source(e)
                    .and_then(|s| s.downcast_ref::<reqwest::Error>())
                    .is_some_and(reqwest::Error::is_body);
                e.is_timeout() || e.is_connect() || e.is_request() || e.is_body() || lost_body
            }
            Error::HttpStatus { status, .. } => *status >= 500,
            Error::Io(_) => true,
            _ => false,
        }
    }
}

/// The innermost cause of a reqwest error, which names the actual problem.
pub(crate) fn http_reason(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        return "timed out".into();
    }
    let Some(mut cause) = std::error::Error::source(e) else { return "connection failed".into() };
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
