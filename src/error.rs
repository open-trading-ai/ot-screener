// Copyright 2026 OT Screener contributors
// SPDX-License-Identifier: Apache-2.0

//! Error types for HTTP, JSON, configuration, I/O, and request construction failures.

use thiserror::Error;

/// Crate-wide result alias.
pub type Result<T> = std::result::Result<T, OtScreenerError>;

/// Errors produced by configuration, payload building, data sources, or response parsing.
#[derive(Debug, Error)]
pub enum OtScreenerError {
    /// Upstream HTTP endpoint returned a non-success status code.
    #[error("HTTP {status}: {body}")]
    HttpStatus {
        /// Response status code.
        status: u16,
        /// Response body (truncated when longer than 4 KiB).
        body: String,
    },

    /// Request timed out.
    #[error("request timed out")]
    Timeout,

    /// Underlying network / transport failure.
    #[error("network error: {0}")]
    Network(#[source] reqwest::Error),

    /// Response body or catalog file was not valid JSON or did not match the expected shape.
    #[error("JSON error: {0}")]
    Json(String),

    /// Caller built an invalid filter, range, or column set.
    #[error("invalid request: {0}")]
    InvalidRequest(String),

    /// Filter `left` is not in the allowed field set for this screener.
    #[error("invalid field name: {0}")]
    InvalidFieldName(String),

    /// Configuration or data-source setup error (for example, no endpoint configured).
    #[error("configuration error: {0}")]
    Config(String),

    /// One or more webhook deliveries failed after all alerts were processed.
    #[error("{0} webhook alert(s) failed; not recorded")]
    WebhookDelivery(usize),

    /// Local file I/O failure (reading config, field catalog, or fixture files).
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl From<reqwest::Error> for OtScreenerError {
    fn from(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else {
            Self::Network(err)
        }
    }
}

impl From<serde_json::Error> for OtScreenerError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err.to_string())
    }
}
