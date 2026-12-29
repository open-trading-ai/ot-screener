// Copyright 2026 OT Screener contributors
// SPDX-License-Identifier: Apache-2.0

//! Webhook alerts for screener rows, deduplicated per symbol and UTC day.

use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::ScreenerRow;
use crate::error::{OtScreenerError, Result};

/// Default deduplication state file, relative to the current working directory.
pub const DEFAULT_STATE_FILE: &str = "./ot-screener-webhook-state.json";

/// Webhook destination and delivery settings. There is no default destination.
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookConfig {
    /// HTTPS endpoint receiving a JSON POST (HTTP only for local testing); must be configured by the user.
    pub url: Option<String>,
    /// Optional bearer token.
    pub token: Option<String>,
    /// Optional secret used to sign requests with HMAC-SHA256.
    pub secret: Option<String>,
    /// Optional top-level field in the JSON response used to check delivery.
    pub success_field: Option<String>,
    /// String values of `success_field` that mean the alert was delivered.
    pub success_values: Vec<String>,
    /// Message template: {symbol}, {ticker}, {exchange}, or selected column labels.
    pub message: String,
    /// File recording successfully delivered alerts.
    pub state_file: PathBuf,
    /// Timeout for each webhook request, in seconds.
    pub timeout_secs: u64,
}

impl Default for WebhookConfig {
    fn default() -> Self {
        Self {
            url: None,
            token: None,
            secret: None,
            success_field: None,
            success_values: Vec::new(),
            message: "Alert: {ticker}".to_string(),
            state_file: PathBuf::from(DEFAULT_STATE_FILE),
            timeout_secs: 15,
        }
    }
}

impl fmt::Debug for WebhookConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookConfig")
            .field("url", &self.url.as_ref().map(|_| "[REDACTED]"))
            .field("token", &self.token.as_ref().map(|_| "[REDACTED]"))
            .field("secret", &self.secret.as_ref().map(|_| "[REDACTED]"))
            .field("success_field", &self.success_field)
            .field("success_values", &self.success_values)
            .field("message", &self.message)
            .field("state_file", &self.state_file)
            .field("timeout_secs", &self.timeout_secs)
            .finish()
    }
}

fn config_error(message: impl Into<String>) -> OtScreenerError {
    OtScreenerError::Config(message.into())
}

fn parse_timeout(value: &str) -> Result<u64> {
    value
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| config_error("webhook timeout_secs must be a positive integer"))
}

impl WebhookConfig {
    pub(crate) fn apply_toml(&mut self, key: &str, val: &str, line_idx: usize) -> Result<()> {
        let invalid = || {
            config_error(format!(
                "ot-screener.toml line {}: invalid [webhook] entry",
                line_idx + 1
            ))
        };
        if key == "timeout_secs" {
            self.timeout_secs = parse_timeout(val)?;
            return Ok(());
        }
        if !matches!(
            key,
            "url"
                | "token"
                | "secret"
                | "success_field"
                | "success_values"
                | "message"
                | "state_file"
        ) {
            return Err(invalid());
        }
        let value = crate::config::unquote_toml_str(val).map_err(|_| invalid())?;
        self.set(key, &value);
        Ok(())
    }

    fn set(&mut self, key: &str, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        match key {
            "url" => self.url = Some(value.to_string()),
            "token" => self.token = Some(value.to_string()),
            "secret" => self.secret = Some(value.to_string()),
            "success_field" => self.success_field = Some(value.to_string()),
            "success_values" => {
                self.success_values = value
                    .split(',')
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "message" => value.clone_into(&mut self.message),
            "state_file" => self.state_file = PathBuf::from(value),
            _ => {}
        }
    }

    pub(crate) fn apply_env(&mut self) -> Result<()> {
        self.apply_env_with(|name| std::env::var(name).ok())
    }

    fn apply_env_with(&mut self, get: impl Fn(&str) -> Option<String>) -> Result<()> {
        for (suffix, key) in [
            ("URL", "url"),
            ("TOKEN", "token"),
            ("SECRET", "secret"),
            ("SUCCESS_FIELD", "success_field"),
            ("SUCCESS_VALUES", "success_values"),
            ("MESSAGE", "message"),
            ("STATE_FILE", "state_file"),
        ] {
            if let Some(value) = get(&format!("OT_SCREENER_WEBHOOK_{suffix}")) {
                self.set(key, &value);
            }
        }
        if let Some(value) = get("OT_SCREENER_WEBHOOK_TIMEOUT") {
            let value = value.trim();
            if !value.is_empty() {
                self.timeout_secs = parse_timeout(value)?;
            }
        }
        Ok(())
    }

    fn accepts(&self, body: &str) -> bool {
        let Some(field) = self.success_field.as_deref() else {
            return true;
        };
        serde_json::from_str::<Value>(body)
            .ok()
            .as_ref()
            .and_then(|v| v.as_object())
            .and_then(|v| v.get(field))
            .and_then(Value::as_str)
            .is_some_and(|v| self.success_values.iter().any(|allowed| allowed == v))
    }

    /// Renders the message for one row in a single pass.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed placeholders or missing row values.
    pub fn render(&self, row: &ScreenerRow) -> Result<String> {
        let mut out = String::new();
        let mut rest = self.message.as_str();
        while let Some(start) = rest.find('{') {
            out.push_str(&rest[..start]);
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else {
                return Err(config_error("webhook message has an unclosed '{'"));
            };
            let key = &after[..end];
            let value = field_value(row, key).ok_or_else(|| {
                OtScreenerError::InvalidRequest(format!(
                    "webhook template field '{key}' is missing for {}",
                    row.symbol
                ))
            })?;
            out.push_str(&value);
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

fn field_value(row: &ScreenerRow, key: &str) -> Option<String> {
    match key {
        "symbol" => {
            return Some(
                row.symbol
                    .rsplit_once(':')
                    .map_or(row.symbol.as_str(), |(_, symbol)| symbol)
                    .to_string(),
            );
        }
        "ticker" => return Some(row.symbol.clone()),
        "exchange" => {
            if let Some((exchange, _)) = row.symbol.split_once(':') {
                return Some(exchange.to_string());
            }
        }
        _ => {}
    }
    let label = match key {
        "change" => "Change %",
        other => other,
    };
    let value = row.data.get(label).or_else(|| {
        row.data
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(label))
            .map(|(_, value)| value)
    })?;
    match value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// Delivery mode. Previewing never sends requests or writes state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Only render the messages.
    Preview,
    /// Send messages and record successful deliveries.
    Send,
}

/// Result of processing one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookEvent {
    /// The message that would be sent.
    Preview {
        /// Full instrument identifier.
        symbol: String,
        /// Rendered message.
        message: String,
    },
    /// The instrument was already notified today (UTC).
    Skipped {
        /// Full instrument identifier.
        symbol: String,
    },
    /// The receiver returned an HTTP response.
    Response {
        /// Full instrument identifier.
        symbol: String,
        /// Rendered message.
        message: String,
        /// HTTP status code.
        status: u16,
        /// Response body, with the configured token redacted.
        body: String,
    },
    /// The receiver returned a 2xx response that did not match the configured success check.
    Rejected {
        /// Full instrument identifier.
        symbol: String,
        /// Rendered message.
        message: String,
        /// HTTP status code.
        status: u16,
        /// Response body, with the configured token and secret redacted.
        body: String,
    },
    /// The delivery failed with a non-success HTTP response or a request error.
    Failed {
        /// Full instrument identifier.
        symbol: String,
        /// Rendered message.
        message: String,
        /// HTTP status code, or `None` if no response was received.
        status: Option<u16>,
        /// Response body or error, with the configured token and secret redacted.
        error: String,
    },
}

impl fmt::Display for WebhookEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Preview { symbol, message } => {
                write!(f, "{symbol}: preview {}", json!({ "message": message }))
            }
            Self::Skipped { symbol } => write!(f, "{symbol}: skipped, already sent today (UTC)"),
            Self::Response {
                symbol,
                status,
                body,
                ..
            } => write!(f, "{symbol}: HTTP {status}\n{body}"),
            Self::Rejected {
                symbol,
                status,
                body,
                ..
            } => write!(
                f,
                "{symbol}: rejected (HTTP {status}), not recorded\n{body}"
            ),
            Self::Failed {
                symbol,
                status: Some(status),
                error,
                ..
            } => write!(f, "{symbol}: failed (HTTP {status}), not recorded\n{error}"),
            Self::Failed {
                symbol,
                status: None,
                error,
                ..
            } => write!(f, "{symbol}: failed, not recorded: {error}"),
        }
    }
}

/// Sends or previews webhook alerts.
pub struct Webhook {
    config: WebhookConfig,
    url: reqwest::Url,
    client: reqwest::Client,
}

impl fmt::Debug for Webhook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Webhook")
            .field("config", &self.config)
            .field("url", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn unix_secs() -> Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| config_error("system clock is before the Unix epoch"))
        .map(|duration| duration.as_secs())
}

fn utc_day() -> Result<u64> {
    unix_secs().map(|secs| secs / 86_400)
}

fn sign(secret: &str, timestamp: u64, body: &[u8]) -> Result<String> {
    use hmac::{Hmac, Mac};
    use std::fmt::Write as _;

    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| config_error("invalid webhook secret"))?;
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    let mut out = String::from("sha256=");
    for byte in mac.finalize().into_bytes() {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(out)
}

fn save_history(path: &Path, history: &BTreeMap<String, u64>) -> Result<()> {
    let tmp = sibling(path, ".tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(history)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn lock_state(path: &Path) -> Result<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(sibling(path, ".lock"))?;
    file.try_lock().map_err(|e| match e {
        std::fs::TryLockError::WouldBlock => {
            config_error("another webhook delivery is using the same state file")
        }
        std::fs::TryLockError::Error(err) => OtScreenerError::Io(err),
    })?;
    Ok(file)
}

impl Webhook {
    /// Validates the configuration and creates an HTTP client.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL, token or timeout is invalid or the URL is missing.
    pub fn new(config: WebhookConfig) -> Result<Self> {
        let raw = config.url.as_deref().ok_or_else(|| {
            config_error(
                "no webhook URL configured; set OT_SCREENER_WEBHOOK_URL or [webhook] url in ot-screener.toml",
            )
        })?;
        let url = reqwest::Url::parse(raw)
            .ok()
            .filter(|u| {
                u.has_host()
                    && (u.scheme() == "https"
                        || (u.scheme() == "http"
                            && matches!(
                                u.host_str(),
                                Some("localhost" | "127.0.0.1" | "[::1]")
                            )))
            })
            .ok_or_else(|| {
                config_error(
                    "webhook URL must use HTTPS (HTTP is allowed only for localhost, 127.0.0.1 and [::1])",
                )
            })?;
        let valid_check = match config.success_field.as_deref() {
            None => config.success_values.is_empty(),
            Some(field) => !field.is_empty() && !config.success_values.is_empty(),
        };
        if !valid_check {
            return Err(config_error(
                "webhook success_field and success_values must be set together",
            ));
        }
        if config.timeout_secs == 0 {
            return Err(config_error(
                "webhook timeout_secs must be a positive integer",
            ));
        }
        if let Some(token) = config.token.as_ref().filter(|t| !t.is_empty()) {
            reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| config_error("webhook token is not a valid HTTP header value"))?;
        }
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(config.timeout_secs))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(reqwest::Error::without_url)?;
        Ok(Self {
            config,
            url,
            client,
        })
    }

    fn redact(&self, mut text: String) -> String {
        for secret in [&self.config.token, &self.config.secret]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
        {
            text = text.replace(secret, "[REDACTED]");
        }
        text
    }

    async fn post(&self, message: &str) -> Result<reqwest::Response> {
        let payload = serde_json::to_vec(&json!({ "message": message }))?;
        let mut request = self
            .client
            .post(self.url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(secret) = self.config.secret.as_deref().filter(|s| !s.is_empty()) {
            let timestamp = unix_secs()?;
            request = request
                .header("X-OT-Timestamp", timestamp.to_string())
                .header("X-OT-Signature", sign(secret, timestamp, &payload)?);
        }
        request = request.body(payload);
        if let Some(token) = self.config.token.as_ref().filter(|t| !t.is_empty()) {
            request = request.bearer_auth(token);
        }
        Ok(request.send().await.map_err(reqwest::Error::without_url)?)
    }

    /// Processes one alert per row. Successful deliveries are recorded immediately.
    /// Failed deliveries are never retried automatically. A failed delivery or an alert rejected
    /// by the configured response check is reported and not recorded; processing
    /// then continues with the remaining rows.
    ///
    /// # Errors
    ///
    /// Returns an error on invalid templates, unreadable or corrupt state, or a state
    /// write that fails after a successful delivery. If any delivery failed (request
    /// error or non-success HTTP response), returns an error with the number of
    /// failures after processing all rows.
    pub async fn notify(
        &self,
        rows: &[ScreenerRow],
        delivery: Delivery,
        report: impl FnMut(&WebhookEvent),
    ) -> Result<()> {
        self.notify_with_clock(rows, delivery, utc_day, report)
            .await
    }

    async fn notify_with_clock(
        &self,
        rows: &[ScreenerRow],
        delivery: Delivery,
        mut today: impl FnMut() -> Result<u64>,
        mut report: impl FnMut(&WebhookEvent),
    ) -> Result<()> {
        let path = &self.config.state_file;
        // Keep the lock until all rows are processed, preventing duplicate concurrent sends.
        let _lock = if delivery == Delivery::Send && !rows.is_empty() {
            Some(lock_state(path)?)
        } else {
            None
        };

        let mut history: BTreeMap<String, u64> = match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| {
                config_error(format!("invalid webhook state file {}", path.display()))
            })?,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };

        // Validate every template before sending the first message.
        let rendered = rows
            .iter()
            .map(|row| self.config.render(row).map(|message| (row, message)))
            .collect::<Result<Vec<_>>>()?;

        let mut failed = 0_usize;
        for (row, message) in rendered {
            let day = today()?;
            history.retain(|_, recorded| *recorded == day);
            let symbol = row.symbol.clone();
            if history.get(&symbol) == Some(&day) {
                report(&WebhookEvent::Skipped { symbol });
                continue;
            }
            if delivery == Delivery::Preview {
                history.insert(symbol.clone(), day);
                report(&WebhookEvent::Preview { symbol, message });
                continue;
            }
            let response = match self.post(&message).await {
                Ok(response) => response,
                Err(err) => {
                    failed += 1;
                    report(&WebhookEvent::Failed {
                        symbol,
                        message,
                        status: None,
                        error: self.redact(err.to_string()),
                    });
                    continue;
                }
            };
            let status = response.status();
            let body = match response.text().await {
                Ok(body) => body,
                Err(e) => format!("could not read response: {}", e.without_url()),
            };
            let accepted = status.is_success() && self.config.accepts(&body);
            let body = self.redact(body);
            if !status.is_success() {
                failed += 1;
                report(&WebhookEvent::Failed {
                    symbol,
                    message,
                    status: Some(status.as_u16()),
                    error: body,
                });
                continue;
            }
            if !accepted {
                report(&WebhookEvent::Rejected {
                    symbol,
                    message,
                    status: status.as_u16(),
                    body,
                });
                continue;
            }
            let unsaved = if accepted {
                history.insert(symbol.clone(), today()?);
                save_history(path, &history).err()
            } else {
                None
            };
            report(&WebhookEvent::Response {
                symbol: symbol.clone(),
                message,
                status: status.as_u16(),
                body,
            });
            if let Some(err) = unsaved {
                return Err(config_error(format!(
                    "{symbol} was delivered but not recorded: {err}"
                )));
            }
        }
        if failed > 0 {
            return Err(OtScreenerError::WebhookDelivery(failed));
        }
        Ok(())
    }

    #[cfg(test)]
    async fn notify_on_day(
        &self,
        rows: &[ScreenerRow],
        delivery: Delivery,
        today: u64,
        report: impl FnMut(&WebhookEvent),
    ) -> Result<()> {
        self.notify_with_clock(rows, delivery, || Ok(today), report)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ScreenerConfig;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    fn row(symbol: &str) -> ScreenerRow {
        ScreenerRow {
            symbol: symbol.into(),
            data: json!({"Name": "{Price}", "Price": 100.5, "Change %": 3.2, "Empty": null})
                .as_object()
                .unwrap()
                .clone(),
        }
    }

    #[test]
    fn renders_symbols_and_row_fields() {
        let mut cfg = WebhookConfig {
            message: "BUY {symbol} {ticker} {exchange} {price} {change} {Name}".into(),
            ..WebhookConfig::default()
        };
        assert_eq!(
            cfg.render(&row("EXA:BTCUSDT")).unwrap(),
            "BUY BTCUSDT EXA:BTCUSDT EXA 100.5 3.2 {Price}"
        );
        cfg.message = "BUY {symbol}".into();
        assert_eq!(cfg.render(&row("BTCUSDT")).unwrap(), "BUY BTCUSDT");
        for template in ["{Missing}", "{Empty}", "{symbol"] {
            cfg.message = template.into();
            assert!(cfg.render(&row("EXA:BTCUSDT")).is_err());
        }
    }

    #[test]
    fn loads_config_and_environment_overrides() {
        assert!(ScreenerConfig::default().webhook.url.is_none());
        assert!(Webhook::new(WebhookConfig::default()).is_err());
        let cfg = ScreenerConfig::from_toml_str(
            r#"
[webhook]
url = "https://hooks.example.com/alerts"
token = "file-secret"
message = "BUY {symbol}"
state_file = "./state.json"
timeout_secs = 7

[headers]
X-Test = "ok"
"#,
        )
        .unwrap();
        let mut webhook = cfg.webhook;
        assert_eq!(
            webhook.url.as_deref(),
            Some("https://hooks.example.com/alerts")
        );
        assert_eq!(webhook.token.as_deref(), Some("file-secret"));
        assert_eq!(webhook.message, "BUY {symbol}");
        assert_eq!(webhook.state_file, PathBuf::from("./state.json"));
        assert_eq!(webhook.timeout_secs, 7);

        webhook
            .apply_env_with(|name| match name {
                "OT_SCREENER_WEBHOOK_URL" => Some("http://127.0.0.1/alerts".into()),
                "OT_SCREENER_WEBHOOK_TOKEN" => Some("env-secret".into()),
                "OT_SCREENER_WEBHOOK_MESSAGE" => Some("SELL {symbol}".into()),
                "OT_SCREENER_WEBHOOK_STATE_FILE" => Some("./other.json".into()),
                "OT_SCREENER_WEBHOOK_TIMEOUT" => Some("3".into()),
                _ => None,
            })
            .unwrap();
        assert_eq!(webhook.url.as_deref(), Some("http://127.0.0.1/alerts"));
        assert_eq!(webhook.token.as_deref(), Some("env-secret"));
        assert_eq!(webhook.message, "SELL {symbol}");
        assert_eq!(webhook.state_file, PathBuf::from("./other.json"));
        assert_eq!(webhook.timeout_secs, 3);
        assert!(!format!("{webhook:?}").contains("env-secret"));
        assert!(!format!("{webhook:?}").contains("127.0.0.1"));

        webhook.apply_env_with(|_| Some(String::new())).unwrap();
        assert_eq!(webhook.token.as_deref(), Some("env-secret"));
    }

    #[test]
    fn rejects_invalid_config_without_exposing_secrets() {
        let err = ScreenerConfig::from_toml_str("[webhook]\ntoken = unquoted-secret\n")
            .unwrap_err()
            .to_string();
        assert!(!err.contains("unquoted-secret"));
        assert!(ScreenerConfig::from_toml_str("[webhook]\ntimeout_secs = 0\n").is_err());
        assert!(ScreenerConfig::from_toml_str("[webhook]\ntypo = \"x\"\n").is_err());
        let cfg = WebhookConfig {
            url: Some("file:///private-secret".into()),
            ..WebhookConfig::default()
        };
        assert!(
            !Webhook::new(cfg)
                .unwrap_err()
                .to_string()
                .contains("private-secret")
        );
        let hook = Webhook::new(WebhookConfig {
            url: Some("http://127.0.0.1/alerts?token=debug-secret".into()),
            token: Some("header-secret".into()),
            ..WebhookConfig::default()
        })
        .unwrap();
        let debug = format!("{hook:?}");
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("debug-secret"));
        assert!(!debug.contains("header-secret"));
        assert!(!debug.contains("127.0.0.1"));
    }

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn previews_and_deduplicates_successful_deliveries_per_day() {
        let dir = TempDir(
            std::env::temp_dir().join(format!("ot-screener-webhook-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let state = dir.0.join("state.json");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for status in ["400 Bad Request", "200 OK", "200 OK", "200 OK"] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                let len: usize = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                requests.push(headers + &String::from_utf8(body).unwrap());
                let reply = "received test-secret";
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
            requests
        });
        let hook = Webhook::new(WebhookConfig {
            url: Some(format!("http://{addr}/alerts")),
            token: Some("test-secret".into()),
            state_file: state.clone(),
            ..WebhookConfig::default()
        })
        .unwrap();
        let rows = [row("EXA:BTCUSDT"), row("EXA:BTCUSDT"), row("EXB:BTCUSDT")];
        let run = async |items: &[ScreenerRow], delivery, day| {
            let mut events = Vec::new();
            let result = hook
                .notify_on_day(items, delivery, day, |e| events.push(e.clone()))
                .await;
            (result, events)
        };

        let (result, events) = run(&rows, Delivery::Preview, 10).await;
        result.unwrap();
        assert!(matches!(
            events.as_slice(),
            [
                WebhookEvent::Preview { .. },
                WebhookEvent::Skipped { .. },
                WebhookEvent::Preview { .. }
            ]
        ));
        assert!(!state.exists());

        let (result, _) = run(&rows[..1], Delivery::Send, 10).await;
        assert!(result.is_err());
        assert!(!state.exists());

        let (result, events) = run(&rows, Delivery::Send, 10).await;
        result.unwrap();
        assert!(matches!(events[1], WebhookEvent::Skipped { .. }));
        assert!(
            events
                .iter()
                .all(|e| !e.to_string().contains("test-secret"))
        );

        let (result, events) = run(&rows, Delivery::Send, 10).await;
        result.unwrap();
        assert!(
            events
                .iter()
                .all(|e| matches!(e, WebhookEvent::Skipped { .. }))
        );

        run(&rows[..1], Delivery::Send, 11).await.0.unwrap();
        let requests = server.join().unwrap();
        assert_eq!(requests.len(), 4);
        assert!(requests[0].starts_with("POST /alerts "));
        assert!(
            requests[0]
                .to_lowercase()
                .contains("authorization: bearer test-secret")
        );

        std::fs::write(&state, "broken").unwrap();
        assert!(run(&rows, Delivery::Send, 11).await.0.is_err());
    }

    #[tokio::test]
    async fn records_the_utc_day_of_each_delivery() {
        let dir = TempDir(
            std::env::temp_dir().join(format!("ot-screener-webhook-day-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let state = dir.0.join("state.json");
        let addr = serve_ok(2);
        let hook = Webhook::new(WebhookConfig {
            url: Some(format!("http://{addr}/alerts")),
            state_file: state.clone(),
            ..WebhookConfig::default()
        })
        .unwrap();
        let step = std::cell::Cell::new(0_u32);
        let rows = [row("EXA:BTCUSDT"), row("EXB:BTCUSDT")];
        hook.notify_with_clock(
            &rows,
            Delivery::Send,
            || {
                let n = step.get();
                step.set(n + 1);
                Ok(if n < 2 { 10 } else { 11 })
            },
            |_| {},
        )
        .await
        .unwrap();
        let history: BTreeMap<String, u64> =
            serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(history.get("EXA:BTCUSDT"), None);
        assert_eq!(history.get("EXB:BTCUSDT"), Some(&11));
    }

    #[tokio::test]
    async fn reports_delivery_before_a_failed_state_write() {
        let dir = TempDir(
            std::env::temp_dir().join(format!("ot-screener-webhook-state-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let state = dir.0.join("state.json");
        std::fs::create_dir_all(sibling(&state, ".tmp")).unwrap();
        let addr = serve_ok(1);
        let hook = Webhook::new(WebhookConfig {
            url: Some(format!("http://{addr}/alerts")),
            state_file: state,
            ..WebhookConfig::default()
        })
        .unwrap();
        let mut events = Vec::new();
        let err = hook
            .notify_on_day(&[row("EXA:BTCUSDT")], Delivery::Send, 10, |event| {
                events.push(event.clone());
            })
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("delivered but not recorded"));
        assert!(matches!(
            events.as_slice(),
            [WebhookEvent::Response { status: 200, .. }]
        ));
    }

    #[test]
    fn requires_https_except_for_local_hosts() {
        let make = |url: &str| {
            Webhook::new(WebhookConfig {
                url: Some(url.into()),
                ..WebhookConfig::default()
            })
        };
        for url in [
            "https://hooks.example.com/alerts",
            "http://localhost:8080/alerts",
            "http://127.0.0.1:8080/alerts",
            "http://[::1]:8080/alerts",
        ] {
            assert!(make(url).is_ok(), "{url}");
        }
        for url in [
            "http://hooks.example.com/alerts",
            "http://localhost.example.com/alerts",
            "http://localhost@hooks.example.com/alerts",
            "http://192.168.1.10/alerts",
            "ftp://localhost/alerts",
        ] {
            let err = make(url).unwrap_err().to_string();
            assert!(err.contains("must use HTTPS"), "{url}: {err}");
        }
    }

    #[test]
    fn signs_timestamp_and_body() {
        assert_eq!(
            sign("secret", 1_700_000_000, br#"{"message":"BUY BTCUSDT"}"#).unwrap(),
            "sha256=00c664ef65ea65e3529e887bdff63478dd0bd8a8ff19ad6a9118539de620e177"
        );
    }

    fn success_config() -> WebhookConfig {
        let cfg = ScreenerConfig::from_toml_str(
            r#"
[webhook]
secret = "file-signing-key"
success_field = "state"
success_values = "done"
"#,
        )
        .unwrap();
        let mut cfg = cfg.webhook;
        cfg.apply_env_with(|name| match name {
            "OT_SCREENER_WEBHOOK_SECRET" => Some("signing-key".into()),
            "OT_SCREENER_WEBHOOK_SUCCESS_FIELD" => Some("status".into()),
            "OT_SCREENER_WEBHOOK_SUCCESS_VALUES" => Some("processed, duplicate".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.success_values, ["processed", "duplicate"]);
        assert!(cfg.accepts(r#"{"status":"processed"}"#));
        assert!(cfg.accepts(r#"{"status":"duplicate"}"#));
        for body in [
            r#"{"status":"rejected"}"#,
            r#"{"status":1}"#,
            r#"{"other":{"status":"processed"}}"#,
            "",
            "not json",
        ] {
            assert!(!cfg.accepts(body), "{body}");
        }
        assert!(WebhookConfig::default().accepts("not json"));
        assert!(!format!("{cfg:?}").contains("signing-key"));
        cfg
    }

    #[tokio::test]
    async fn rejected_and_redirected_deliveries_are_not_recorded() {
        let mut cfg = success_config();
        let dir = TempDir(
            std::env::temp_dir().join(format!("ot-screener-webhook-check-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        cfg.url = Some(format!("http://{addr}/alerts"));
        cfg.state_file = dir.0.join("state.json");
        let incomplete = WebhookConfig {
            success_values: Vec::new(),
            ..cfg.clone()
        };
        assert!(Webhook::new(incomplete).is_err());

        let server = std::thread::spawn(move || {
            for (status, reply) in [
                ("200 OK", r#"{"status":"rejected","message":"signing-key"}"#),
                ("200 OK", r#"{"status":"processed"}"#),
                ("302 Found", ""),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).unwrap();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nLocation: /elsewhere\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        let state = cfg.state_file.clone();
        let hook = Webhook::new(cfg).unwrap();
        let mut events = Vec::new();
        hook.notify_on_day(
            &[row("EXA:BTCUSDT"), row("EXA:ETHUSDT")],
            Delivery::Send,
            10,
            |e| events.push(e.clone()),
        )
        .await
        .unwrap();
        assert!(matches!(
            events.as_slice(),
            [
                WebhookEvent::Rejected { .. },
                WebhookEvent::Response { status: 200, .. }
            ]
        ));
        assert!(events[0].to_string().contains("rejected"));
        assert!(!events[0].to_string().contains("signing-key"));
        let history: BTreeMap<String, u64> =
            serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(history, BTreeMap::from([("EXA:ETHUSDT".to_string(), 10)]));

        let err = hook
            .notify_on_day(&[row("EXA:SOLUSDT")], Delivery::Send, 10, |_| {})
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("1 webhook alert(s) failed"),
            "{err}"
        );
        let history: BTreeMap<String, u64> =
            serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
        assert!(!history.contains_key("EXA:SOLUSDT"));
        server.join().unwrap();
    }

    #[tokio::test]
    async fn continues_after_failed_deliveries_and_records_only_successes() {
        let dir = TempDir(
            std::env::temp_dir().join(format!("ot-screener-webhook-failed-{}", std::process::id())),
        );
        std::fs::create_dir_all(&dir.0).unwrap();
        let state = dir.0.join("state.json");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for reply in [
                Some(("409 Conflict", "duplicate test-secret")),
                None, // Close the connection without a response.
                Some(("200 OK", "ok")),
                Some(("200 OK", "ok")),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((k, v)) = line.split_once(':')
                        && k.eq_ignore_ascii_case("content-length")
                    {
                        len = v.trim().parse().unwrap();
                    }
                }
                reader.read_exact(&mut vec![0; len]).unwrap();
                if let Some((status, body)) = reply {
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
            }
        });
        let hook = Webhook::new(WebhookConfig {
            url: Some(format!("http://{addr}/alerts")),
            token: Some("test-secret".into()),
            state_file: state.clone(),
            timeout_secs: 5,
            ..WebhookConfig::default()
        })
        .unwrap();
        let rows = [row("EXA:BTCUSDT"), row("EXA:ETHUSDT"), row("EXA:SOLUSDT")];
        let mut events = Vec::new();
        let err = hook
            .notify_on_day(&rows, Delivery::Send, 10, |e| events.push(e.clone()))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("2 webhook alert(s) failed"),
            "{err}"
        );
        assert!(matches!(
            events.as_slice(),
            [
                WebhookEvent::Failed {
                    status: Some(409),
                    ..
                },
                WebhookEvent::Failed { status: None, .. },
                WebhookEvent::Response { status: 200, .. }
            ]
        ));
        assert!(events[0].to_string().contains("HTTP 409"));
        assert!(events[0].to_string().contains("duplicate [REDACTED]"));
        assert!(!events[0].to_string().contains("test-secret"));
        let history: BTreeMap<String, u64> =
            serde_json::from_str(&std::fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(history, BTreeMap::from([("EXA:SOLUSDT".to_string(), 10)]));

        let mut events = Vec::new();
        hook.notify_on_day(
            &[row("EXA:BTCUSDT"), row("EXA:SOLUSDT")],
            Delivery::Send,
            10,
            |e| events.push(e.clone()),
        )
        .await
        .unwrap();
        assert!(matches!(
            events.as_slice(),
            [
                WebhookEvent::Response { status: 200, .. },
                WebhookEvent::Skipped { .. }
            ]
        ));
        server.join().unwrap();
    }

    fn serve_ok(count: usize) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for _ in 0..count {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut headers = String::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    headers.push_str(&line);
                }
                let len: usize = headers
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse().unwrap())
                    })
                    .unwrap();
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let reply = "ok";
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .unwrap();
            }
        });
        addr
    }
}
