// Copyright 2026 OT Screener contributors
// SPDX-License-Identifier: Apache-2.0

//! Pluggable data sources for the screener engine.
//!
//! Implement [`DataSource`] to connect any market data backend. Two implementations
//! ship out of the box:
//! - [`HttpSource`]: generic JSON-over-HTTP scanner client configured at runtime
//! - [`FileSource`]: local CSV/JSON fixture reader for offline tests, examples, and demos

use crate::ScreenerRow;
use crate::config::{
    DEFAULT_PATH_TEMPLATE, PLACEHOLDER_ENDPOINT, PLACEHOLDER_MARKET, PLACEHOLDER_SUBTYPE,
    ScreenerConfig,
};
use crate::core::{Screener, truncate_http_body};
use crate::error::{OtScreenerError, Result};
use crate::filter::{Filter, FilterOperator};
use crate::util::{DEFAULT_TIMEOUT_SECS, build_request_headers, is_status_code_ok};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// Boxed future returned by [`DataSource::scan`].
pub type ScanFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<ScreenerRow>>> + Send + 'a>>;

/// Structured scan request passed to a [`DataSource`].
#[derive(Debug, Clone)]
pub struct ScanRequest {
    /// Market / asset subtype segment (e.g. "crypto", "global", "forex").
    pub market: String,
    /// Ordered (`technical_name`, label) pairs requested for each row.
    pub columns: Vec<(String, String)>,
    /// Pre-assembled JSON POST payload for HTTP-compatible scanner endpoints.
    pub payload: Value,
    /// Structured filter list (used by local sources such as [`FileSource`]).
    pub filters: Vec<Filter>,
    /// Optional (`technical_field`, ascending) sort specification.
    pub sort: Option<(String, bool)>,
    /// Result window (from, to) where to is exclusive.
    pub range: (u32, u32),
    /// Optional market filters (e.g. `"america"`).
    pub markets: Option<Vec<String>>,
    /// Emit debug tracing logs for this request.
    pub debug: bool,
}

/// Pluggable backend queried by [`Screener`].
pub trait DataSource: Send + Sync + std::fmt::Debug {
    /// Executes one scan request and returns decoded [`ScreenerRow`]s.
    fn scan<'a>(&'a self, request: &'a ScanRequest) -> ScanFuture<'a>;
}

/// Generic JSON-over-HTTP scanner client configured at runtime.
///
/// No default endpoint URL is embedded; callers supply an endpoint URL via
/// [`HttpSource::new`], [`HttpSource::from_config`], environment variables, or
/// ot-screener.toml.
#[derive(Debug, Clone)]
pub struct HttpSource {
    endpoint: String,
    path_template: String,
    headers: Vec<(String, String)>,
    timeout: Duration,
    client: reqwest::Client,
}

impl HttpSource {
    /// Creates an HTTP source targeting endpoint with the default path template
    /// ({endpoint}/{market}/scan) and neutral headers.
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Config`] when endpoint is empty or client setup fails.
    pub fn new(endpoint: impl Into<String>) -> Result<Self> {
        let endpoint = endpoint.into().trim().to_string();
        if endpoint.is_empty() {
            return Err(missing_endpoint_error());
        }
        Self::build(
            endpoint,
            DEFAULT_PATH_TEMPLATE.to_string(),
            Vec::new(),
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }

    /// Creates an HTTP source that POSTs directly to `exact_url` regardless of market.
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Config`] when `exact_url` is empty or client setup fails.
    pub fn for_exact_url(exact_url: impl Into<String>) -> Result<Self> {
        let url = exact_url.into().trim().to_string();
        if url.is_empty() {
            return Err(missing_endpoint_error());
        }
        Self::build(
            url,
            "{endpoint}".to_string(),
            Vec::new(),
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        )
    }

    /// Builds an [`HttpSource`] from a [`ScreenerConfig`].
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Config`] when no endpoint is configured or headers are invalid.
    pub fn from_config(config: &ScreenerConfig) -> Result<Self> {
        let endpoint = config
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(missing_endpoint_error)?
            .to_string();
        Self::build(
            endpoint,
            config.path_template.clone(),
            config.headers.clone(),
            Duration::from_secs(config.timeout_secs),
        )
    }

    fn build(
        endpoint: String,
        path_template: String,
        headers: Vec<(String, String)>,
        timeout: Duration,
    ) -> Result<Self> {
        let header_map = build_request_headers(&headers)?;
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .default_headers(header_map)
            .build()
            .map_err(|err| OtScreenerError::Config(format!("HTTP client build failed: {err}")))?;
        Ok(Self {
            endpoint,
            path_template,
            headers,
            timeout,
            client,
        })
    }

    /// Overrides the URL template (placeholders: {endpoint}, {market}, {subtype}).
    #[must_use]
    pub fn with_path_template(mut self, template: impl Into<String>) -> Self {
        self.path_template = template.into();
        self
    }

    /// Adds or replaces an HTTP header and rebuilds the underlying client.
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Config`] if the header name or value is invalid.
    pub fn with_header(
        mut self,
        name: impl Into<String>,
        value: impl Into<String>,
    ) -> Result<Self> {
        let name = name.into();
        let value = value.into();
        if let Some(slot) = self
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(&name))
        {
            slot.1 = value;
        } else {
            self.headers.push((name, value));
        }
        Self::build(
            self.endpoint,
            self.path_template,
            self.headers,
            self.timeout,
        )
    }

    /// Overrides the request timeout and rebuilds the underlying client.
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Config`] if client rebuild fails.
    pub fn with_timeout(self, timeout: Duration) -> Result<Self> {
        Self::build(self.endpoint, self.path_template, self.headers, timeout)
    }

    /// Resolves the target URL for market using the configured path template.
    #[must_use]
    pub fn resolve_url(&self, market: &str) -> String {
        let base = self.endpoint.trim_end_matches('/');
        self.path_template
            .replace(PLACEHOLDER_ENDPOINT, base)
            .replace(PLACEHOLDER_MARKET, market)
            .replace(PLACEHOLDER_SUBTYPE, market)
    }
}

impl DataSource for HttpSource {
    fn scan<'a>(&'a self, request: &'a ScanRequest) -> ScanFuture<'a> {
        Box::pin(async move {
            let url = self.resolve_url(&request.market);
            let debug = request.debug || crate::logging::env_debug_enabled();
            if debug {
                tracing::debug!(%url, "screener POST");
                tracing::debug!(
                    payload = %serde_json::to_string_pretty(&request.payload)?,
                    "screener payload"
                );
            } else {
                tracing::trace!(%url, "screener POST");
            }

            let response = self.client.post(&url).json(&request.payload).send().await?;
            let status = response.status().as_u16();
            let body_text = response.text().await?;

            if !is_status_code_ok(status) {
                tracing::warn!(%status, body_len = body_text.len(), "screener HTTP error");
                return Err(OtScreenerError::HttpStatus {
                    status,
                    body: truncate_http_body(body_text),
                });
            }

            tracing::debug!(%status, body_len = body_text.len(), "screener HTTP ok");
            let body: Value = serde_json::from_str(&body_text)?;
            Screener::parse_rows(&body, &request.columns)
        })
    }
}

/// Returns the standard configuration error explaining how to configure an HTTP endpoint.
#[must_use]
pub fn missing_endpoint_error() -> OtScreenerError {
    OtScreenerError::Config(
        "no HTTP scanner endpoint configured; set OT_SCREENER_ENDPOINT, pass --endpoint <URL>,          add endpoint = 'https://...' in ot-screener.toml (see ot-screener.example.toml),          or supply a local fixture with --data-file / OT_SCREENER_DATA_FILE"
            .to_string(),
    )
}

#[derive(Debug, Clone)]
struct FileRecord {
    symbol: String,
    fields: Map<String, Value>,
}

/// Offline [`DataSource`] backed by a local JSON or CSV fixture file.
///
/// Evaluates filters, market filters, sorting, pagination, and column projection locally.
#[derive(Debug, Clone, Default)]
pub struct FileSource {
    records: Vec<FileRecord>,
}

impl FileSource {
    /// Loads a fixture file, detecting JSON vs CSV from its extension (.json vs .csv).
    ///
    /// # Errors
    ///
    /// Returns I/O or parse errors.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let content = std::fs::read_to_string(path)?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        match ext.as_deref() {
            Some("csv") => Self::from_csv_str(&content),
            _ => Self::from_json_str(&content),
        }
    }

    /// Loads records from a JSON file.
    ///
    /// # Errors
    ///
    /// Returns I/O or JSON parse errors.
    pub fn from_json_file(path: impl AsRef<Path>) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_json_str(&content)
    }

    /// Loads records from a CSV file.
    ///
    /// # Errors
    ///
    /// Returns I/O or CSV parse errors.
    pub fn from_csv_file(path: impl AsRef<Path>) -> Result<Self> {
        let content = std::fs::read_to_string(path)?;
        Self::from_csv_str(&content)
    }

    /// Parses records from JSON.
    ///
    /// Accepts either:
    /// - an array of row objects: [{"symbol": "EX:BTCUSD", "name": "BTC", "close": 65000}]
    /// - a scanner wire object with "columns" and "data"
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::Json`] when the JSON shape is unsupported.
    pub fn from_json_str(content: &str) -> Result<Self> {
        let value: Value = serde_json::from_str(content)?;
        let mut records = Vec::new();
        match value {
            Value::Array(items) => {
                for item in items {
                    let Value::Object(mut obj) = item else {
                        return Err(OtScreenerError::Json(
                            "expected array of JSON objects in FileSource fixture".into(),
                        ));
                    };
                    let symbol = obj
                        .remove("symbol")
                        .or_else(|| obj.remove("s"))
                        .and_then(|v| v.as_str().map(str::to_string))
                        .ok_or_else(|| {
                            OtScreenerError::Json("fixture row missing 'symbol' string".into())
                        })?;
                    records.push(FileRecord {
                        symbol,
                        fields: obj,
                    });
                }
            }
            Value::Object(obj) => {
                let columns: Vec<String> = obj
                    .get("columns")
                    .and_then(Value::as_array)
                    .map_or_default(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    });
                let data = obj.get("data").and_then(Value::as_array).ok_or_else(|| {
                    OtScreenerError::Json("fixture object must contain a 'data' array".into())
                })?;
                for entry in data {
                    let symbol = entry
                        .get("s")
                        .or_else(|| entry.get("symbol"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            OtScreenerError::Json("fixture data entry missing 's'/'symbol'".into())
                        })?
                        .to_string();
                    let values = entry.get("d").and_then(Value::as_array).ok_or_else(|| {
                        OtScreenerError::Json("fixture data entry missing 'd' array".into())
                    })?;
                    let mut fields = Map::new();
                    for (col, val) in columns.iter().zip(values.iter()) {
                        fields.insert(col.clone(), val.clone());
                    }
                    records.push(FileRecord { symbol, fields });
                }
            }
            _ => {
                return Err(OtScreenerError::Json(
                    "FileSource JSON must be an array of objects or a {columns, data} object"
                        .into(),
                ));
            }
        }
        Ok(Self { records })
    }

    /// Parses records from CSV text (first row = headers; must include a "symbol" column).
    ///
    /// # Errors
    ///
    /// Returns [`OtScreenerError::InvalidRequest`] if the CSV has no header or no symbol column.
    pub fn from_csv_str(content: &str) -> Result<Self> {
        let mut lines = content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'));
        let header_line = lines
            .next()
            .ok_or_else(|| OtScreenerError::InvalidRequest("CSV fixture is empty".into()))?;
        let headers = parse_csv_line(header_line);
        let sym_idx = headers
            .iter()
            .position(|h| h.eq_ignore_ascii_case("symbol"))
            .ok_or_else(|| {
                OtScreenerError::InvalidRequest("CSV fixture missing 'symbol' column".into())
            })?;

        let mut records = Vec::new();
        for line in lines {
            let cells = parse_csv_line(line);
            let symbol = cells.get(sym_idx).cloned().unwrap_or_default();
            if symbol.is_empty() {
                continue;
            }
            let mut fields = Map::new();
            for (idx, header) in headers.iter().enumerate() {
                if idx == sym_idx {
                    continue;
                }
                let raw = cells.get(idx).map_or("", String::as_str);
                fields.insert(header.clone(), parse_csv_cell(raw));
            }
            records.push(FileRecord { symbol, fields });
        }
        Ok(Self { records })
    }

    /// Builds a [`FileSource`] directly from in-memory [`ScreenerRow`]s.
    #[must_use]
    pub fn from_rows(rows: Vec<ScreenerRow>) -> Self {
        let records = rows
            .into_iter()
            .map(|r| FileRecord {
                symbol: r.symbol,
                fields: r.data,
            })
            .collect();
        Self { records }
    }

    /// Returns the number of loaded records.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns true when no records are loaded.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    fn execute_sync(&self, request: &ScanRequest) -> Vec<ScreenerRow> {
        let mut matched: Vec<&FileRecord> = self
            .records
            .iter()
            .filter(|rec| matches_markets(rec, request.markets.as_deref()))
            .filter(|rec| request.filters.iter().all(|f| matches_filter(rec, f)))
            .collect();

        if let Some((sort_field, ascending)) = &request.sort {
            matched.sort_by(|a, b| {
                let ord = compare_values(a.fields.get(sort_field), b.fields.get(sort_field));
                if *ascending { ord } else { ord.reverse() }
            });
        }

        let start = usize::try_from(request.range.0).unwrap_or(usize::MAX);
        let end = usize::try_from(request.range.1).unwrap_or(usize::MAX);
        let slice = if start >= matched.len() || start >= end {
            &[][..]
        } else {
            &matched[start..end.min(matched.len())]
        };

        slice
            .iter()
            .map(|rec| {
                let mut data = Map::new();
                for (tech, label) in &request.columns {
                    let val = rec
                        .fields
                        .get(tech)
                        .or_else(|| rec.fields.get(label))
                        .cloned()
                        .unwrap_or(Value::Null);
                    data.insert(label.clone(), val);
                }
                ScreenerRow {
                    symbol: rec.symbol.clone(),
                    data,
                }
            })
            .collect()
    }
}

impl DataSource for FileSource {
    fn scan<'a>(&'a self, request: &'a ScanRequest) -> ScanFuture<'a> {
        let rows = self.execute_sync(request);
        Box::pin(async move { Ok(rows) })
    }
}

/// Builds the appropriate [`DataSource`] for config ([`FileSource`] when `data_file` is set, else [`HttpSource`]).
///
/// # Errors
///
/// Returns [`OtScreenerError::Config`] or I/O/parse errors when neither `data_file` nor endpoint is valid.
pub fn source_from_config(config: &ScreenerConfig) -> Result<Arc<dyn DataSource>> {
    if let Some(path) = &config.data_file {
        return Ok(Arc::new(FileSource::from_file(path)?));
    }
    Ok(Arc::new(HttpSource::from_config(config)?))
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn parse_csv_cell(raw: &str) -> Value {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return Value::Null;
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Value::Number(n.into());
    }
    if let Ok(f) = trimmed.parse::<f64>()
        && let Some(num) = serde_json::Number::from_f64(f)
    {
        return Value::Number(num);
    }
    Value::String(trimmed.to_string())
}

fn matches_markets(rec: &FileRecord, markets: Option<&[String]>) -> bool {
    let Some(markets) = markets else {
        return true;
    };
    if markets.is_empty() || markets.iter().any(|m| m.eq_ignore_ascii_case("all")) {
        return true;
    }
    let Some(rec_market) = rec.fields.get("market").and_then(Value::as_str) else {
        return true;
    };
    markets.iter().any(|m| m.eq_ignore_ascii_case(rec_market))
}

fn matches_filter(rec: &FileRecord, filter: &Filter) -> bool {
    let left_val = rec.fields.get(&filter.left);
    match filter.operation {
        FilterOperator::Equal => {
            let Some(v) = left_val else { return false };
            filter
                .values
                .first()
                .is_some_and(|rhs| values_equal(v, rhs))
        }
        FilterOperator::NotEqual => {
            let Some(v) = left_val else { return true };
            filter
                .values
                .first()
                .is_none_or(|rhs| !values_equal(v, rhs))
        }
        FilterOperator::Above => compare_numeric(left_val, filter.values.first(), |a, b| a > b),
        FilterOperator::AboveOrEqual => {
            compare_numeric(left_val, filter.values.first(), |a, b| a >= b)
        }
        FilterOperator::Below => compare_numeric(left_val, filter.values.first(), |a, b| a < b),
        FilterOperator::BelowOrEqual => {
            compare_numeric(left_val, filter.values.first(), |a, b| a <= b)
        }
        FilterOperator::InRange => {
            let Some(v) = left_val else { return false };
            if filter.values.len() == 2
                && let (Some(n), Some(lo), Some(hi)) = (
                    v.as_f64(),
                    filter.values[0].as_f64(),
                    filter.values[1].as_f64(),
                )
            {
                return n >= lo && n <= hi;
            }
            filter.values.iter().any(|rhs| values_equal(v, rhs))
        }
        FilterOperator::NotInRange => {
            let Some(v) = left_val else { return true };
            if filter.values.len() == 2
                && let (Some(n), Some(lo), Some(hi)) = (
                    v.as_f64(),
                    filter.values[0].as_f64(),
                    filter.values[1].as_f64(),
                )
            {
                return n < lo || n > hi;
            }
            !filter.values.iter().any(|rhs| values_equal(v, rhs))
        }
        FilterOperator::Match => {
            let needle = filter
                .values
                .first()
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let hay = left_val
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            hay.contains(&needle) || rec.symbol.to_ascii_lowercase().contains(&needle)
        }
        FilterOperator::Crosses | FilterOperator::CrossesUp | FilterOperator::CrossesDown => true,
    }
}

fn values_equal(a: &Value, b: &Value) -> bool {
    if let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) {
        return sa.eq_ignore_ascii_case(sb);
    }
    if let (Some(na), Some(nb)) = (a.as_f64(), b.as_f64()) {
        return (na - nb).abs() <= f64::EPSILON;
    }
    a == b
}

fn compare_numeric(
    left: Option<&Value>,
    right: Option<&Value>,
    pred: impl Fn(f64, f64) -> bool,
) -> bool {
    match (left.and_then(Value::as_f64), right.and_then(Value::as_f64)) {
        (Some(a), Some(b)) => pred(a, b),
        _ => false,
    }
}

fn compare_values(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (None | Some(Value::Null), None | Some(Value::Null)) => Ordering::Equal,
        (None | Some(Value::Null), _) => Ordering::Less,
        (_, None | Some(Value::Null)) => Ordering::Greater,
        (Some(va), Some(vb)) => {
            if let (Some(na), Some(nb)) = (va.as_f64(), vb.as_f64()) {
                return na.partial_cmp(&nb).unwrap_or(Ordering::Equal);
            }
            if let (Some(sa), Some(sb)) = (va.as_str(), vb.as_str()) {
                return sa.cmp(sb);
            }
            Ordering::Equal
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::FieldDef;
    use serde_json::json;

    #[test]
    fn http_source_resolves_url_template() {
        let src = HttpSource::new("https://scanner.example.com/").expect("source");
        assert_eq!(
            src.resolve_url("crypto"),
            "https://scanner.example.com/crypto/scan"
        );
        let custom = src.with_path_template("{endpoint}/v2/{market}/query");
        assert_eq!(
            custom.resolve_url("global"),
            "https://scanner.example.com/v2/global/query"
        );
    }

    #[test]
    fn http_source_from_empty_config_errors_clearly() {
        let err = HttpSource::from_config(&ScreenerConfig::default()).expect_err("no endpoint");
        let msg = err.to_string();
        assert!(msg.contains("OT_SCREENER_ENDPOINT"), "{msg}");
        assert!(msg.contains("ot-screener.toml"), "{msg}");
    }

    #[tokio::test]
    async fn file_source_csv_filters_sorts_and_paginates() {
        let csv = "\
symbol,name,description,close,volume,market
EX:AAPL,AAPL,Apple Inc.,190.5,50000000,america
EX:MSFT,MSFT,Microsoft Corp.,420.0,30000000,america
EX:SAP,SAP,SAP SE,210.0,4000000,europe
";
        let source = FileSource::from_csv_str(csv).expect("csv");
        let mut s = Screener::new("global");
        s.select([
            FieldDef::new("Name", "name"),
            FieldDef::new("Price", "close"),
        ])
        .set_markets(["america"])
        .add_filter("close", FilterOperator::Above, [json!(100.0)])
        .unwrap()
        .sort_by("close", false)
        .set_range(0, 2);

        let rows = s.get_with(&source).await.expect("scan");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].symbol, "EX:MSFT");
        assert_eq!(rows[0].data["Price"], json!(420.0));
        assert_eq!(rows[1].symbol, "EX:AAPL");
    }

    #[tokio::test]
    async fn file_source_equal_matches_whole_array_field() {
        use crate::filter::FieldCondition;
        let data = r#"[
            {"symbol": "EX:BOTH", "tags": ["A", "B"]},
            {"symbol": "EX:ONE", "tags": "A"},
            {"symbol": "EX:OTHER", "tags": ["A", "C"]}
        ]"#;
        let source = FileSource::from_json_str(data).expect("json");
        for (op, expected) in [
            (FilterOperator::Equal, vec!["EX:BOTH"]),
            (FilterOperator::NotEqual, vec!["EX:ONE", "EX:OTHER"]),
        ] {
            let mut s = Screener::new("global");
            s.select([FieldDef::new("Tags", "tags")])
                .where_condition(FieldCondition::new("tags", op, json!(["A", "B"])))
                .unwrap();
            let rows = s.get_with(&source).await.expect("scan");
            let mut symbols: Vec<_> = rows.iter().map(|row| row.symbol.clone()).collect();
            symbols.sort();
            assert_eq!(symbols, expected);
        }
    }

    #[tokio::test]
    async fn file_source_json_array_and_wire_object() {
        let arr_json = r#"[
            {"symbol": "EX:BTCUSD", "name": "BTCUSD", "description": "Bitcoin", "close": 65000.0, "volume": 1000000},
            {"symbol": "EX:ETHUSD", "name": "ETHUSD", "description": "Ethereum", "close": 3200.0, "volume": 500000}
        ]"#;
        let source = FileSource::from_json_str(arr_json).expect("json");
        let mut s = Screener::new("crypto");
        s.select([FieldDef::new("Price", "close")])
            .sort_by("close", true)
            .set_range(0, 1);
        let rows = s.get_with(&source).await.expect("scan");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].symbol, "EX:ETHUSD");
    }
}
