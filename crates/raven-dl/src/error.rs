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

    /// True for errors that are worth retrying (network trouble, 5xx).
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(e) => e.is_timeout() || e.is_connect() || e.is_request() || e.is_body(),
            Error::HttpStatus { status, .. } => *status >= 500,
            Error::Io(_) => true,
            _ => false,
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
