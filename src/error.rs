use std::path::PathBuf;

/// Application error type for jimjam.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("failed to read file {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("YAML parse error: {0}")]
    Yaml(#[from] serde_saphyr::Error),

    #[error("invalid glob pattern: {0}")]
    GlobPattern(#[from] glob::PatternError),

    #[error("invalid HTTP method '{0}'")]
    InvalidMethod(String),

    #[error("invalid HTTP status code {0}")]
    InvalidStatus(u16),

    #[error("invalid HTTP header name '{name}': {source}")]
    InvalidHeaderName {
        name: String,
        #[source]
        source: axum::http::header::InvalidHeaderName,
    },

    #[error("invalid HTTP header value for '{name}': {source}")]
    InvalidHeaderValue {
        name: String,
        #[source]
        source: axum::http::header::InvalidHeaderValue,
    },

    #[error("invalid regex pattern '{pattern}': {source}")]
    InvalidRegex {
        pattern: String,
        #[source]
        source: regex::Error,
    },

    #[error("file watcher error: {0}")]
    Notify(#[from] notify::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
