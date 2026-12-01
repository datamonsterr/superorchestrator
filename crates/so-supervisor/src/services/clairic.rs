//! Cloudflare Workers AI Clairic client for structured run report extraction (SPEC 7.8).
//!
//! API credentials (`CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN`) are loaded from
//! `[report].key_file`. The API token is never logged, printed, stored, or placed in errors.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use so_core::config::{Report as ReportConfig, ReportExtract, endpoint_allowed};
use so_core::expand_tilde;
use so_core::report::{
    Checkpoint, CheckpointResult, ReportSource, ReportStatus, RunReport, TestCounts,
};
use so_router::jev::parse_dotenv;

/// Default Cloudflare Workers AI REST API base URL.
pub const DEFAULT_BASE_URL: &str = "https://api.cloudflare.com/client/v4";

/// Maximum response body size accepted from Clairic (1 MiB).
const MAX_RESPONSE_BYTES: usize = 1_000_000;

/// Maximum characters sent in `state` before capping to head + tail.
const MAX_STATE_CHARS: usize = 6_000;
const STATE_HEAD_CHARS: usize = 1_500;
const STATE_TAIL_CHARS: usize = 4_500;

// Pricing per 1M input tokens (Clairic bills input tokens only; output tokens are not billed).
// Source: https://developers.cloudflare.com/ai/models/@cf/cloudflare/clairic/
const CLAIRIC_PRICE_PER_1M_INPUT_TOKENS: f64 = 0.24;
const CLAIRIC_FLASH_PRICE_PER_1M_INPUT_TOKENS: f64 = 0.10;

/// Cloudflare Workers AI credentials. `api_token` is redacted in `Debug`.
#[derive(Clone)]
pub struct Credentials {
    pub account_id: String,
    api_token: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("account_id", &self.account_id)
            .field("api_token", &"[REDACTED]")
            .finish()
    }
}

impl Credentials {
    pub fn new(account_id: impl Into<String>, api_token: impl Into<String>) -> Self {
        Self {
            account_id: account_id.into(),
            api_token: api_token.into(),
        }
    }
}

const ENV_ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";
const ENV_API_TOKEN: &str = "CLOUDFLARE_API_TOKEN";

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Loads `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` from `key_file` (expanding `~`).
/// Returns `None` if the file is missing, unreadable, or lacks either non-empty key.
pub fn load_credentials(key_file: &str) -> Option<Credentials> {
    resolve_credentials(key_file, |_| None)
}

/// Resolves `CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` from `env` first,
/// falling back to `key_file` (expanding `~`) for any missing key.
pub(crate) fn resolve_credentials(
    key_file: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<Credentials> {
    let mut account_id = non_empty(env(ENV_ACCOUNT_ID));
    let mut api_token = non_empty(env(ENV_API_TOKEN));

    if account_id.is_none() || api_token.is_none() {
        let dotenv: BTreeMap<String, String> = expand_tilde(key_file)
            .ok()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| parse_dotenv(&text))
            .unwrap_or_default();
        if account_id.is_none() {
            account_id = non_empty(dotenv.get(ENV_ACCOUNT_ID).cloned());
        }
        if api_token.is_none() {
            api_token = non_empty(dotenv.get(ENV_API_TOKEN).cloned());
        }
    }

    Some(Credentials {
        account_id: account_id?,
        api_token: api_token?,
    })
}

/// Outcome of a report extraction attempt, including telemetry for `report_extracted`.
#[derive(Debug, Clone)]
pub struct ExtractionResult {
    pub report: RunReport,
    pub event_data: Value,
}

/// Builds a `RunReport` from a final result/error text and optional checkpoints:
/// 1. `child` if `raw_result_json` parses as a valid `RunReport`
/// 2. `clairic` if `cfg.extract == Clairic`, credentials load, and extraction succeeds above `min_confidence`
/// 3. `none` (`status: unknown`) on any failure, timeout, missing credentials, or `extract == off`
pub async fn extract_report(
    http: &reqwest::Client,
    cfg: &ReportConfig,
    base_url: &str,
    raw_result_json: Option<&str>,
    error_text: Option<&str>,
    checkpoints: &[Checkpoint],
) -> ExtractionResult {
    let start = Instant::now();

    if let Some(raw) = raw_result_json
        && let Some(report) = parse_child_report(raw)
    {
        let ms = elapsed_ms(start);
        return ExtractionResult {
            report,
            event_data: json!({
                "source": "child",
                "ms": ms,
            }),
        };
    }

    if cfg.extract == ReportExtract::Off {
        let ms = elapsed_ms(start);
        return unknown_result(
            &cfg.model,
            None,
            None,
            ms,
            Some("extraction disabled".to_string()),
        );
    }

    let Some(creds) = load_credentials(&cfg.key_file) else {
        let ms = elapsed_ms(start);
        return unknown_result(
            &cfg.model,
            None,
            None,
            ms,
            Some("missing credentials".to_string()),
        );
    };

    let text = extraction_input(raw_result_json, error_text);
    if text.trim().is_empty() {
        let ms = elapsed_ms(start);
        return unknown_result(
            &cfg.model,
            None,
            None,
            ms,
            Some("empty run output".to_string()),
        );
    }

    let timeout = Duration::from_secs(cfg.timeout.0.as_secs().max(1));
    match call_clairic(
        http,
        base_url,
        &creds,
        &cfg.model,
        timeout,
        cfg.min_confidence,
        &text,
        checkpoints,
    )
    .await
    {
        Ok(ok) => {
            let ms = elapsed_ms(start);
            let mut ev = Map::new();
            ev.insert("source".into(), json!("clairic"));
            ev.insert("model".into(), json!(cfg.model));
            if let Some(tokens) = ok.input_tokens {
                ev.insert("input_tokens".into(), json!(tokens));
            }
            if let Some(cost) = ok.cost_usd {
                ev.insert("cost_usd".into(), json!(cost));
            }
            ev.insert("ms".into(), json!(ms));
            ExtractionResult {
                report: ok.report,
                event_data: Value::Object(ev),
            }
        }
        Err(err) => {
            let ms = elapsed_ms(start);
            unknown_result(
                &cfg.model,
                err.input_tokens,
                err.cost_usd,
                ms,
                Some(err.message),
            )
        }
    }
}

/// Parses a child-supplied report from `result_json` (either a structured object or JSON text).
pub fn parse_child_report(raw_result_json: &str) -> Option<RunReport> {
    let value: Value = serde_json::from_str(raw_result_json).ok()?;
    match &value {
        Value::Object(_) => RunReport::from_value(&value),
        Value::String(s) => RunReport::from_text(s),
        _ => None,
    }
}

fn extraction_input(raw_result_json: Option<&str>, error_text: Option<&str>) -> String {
    if let Some(raw) = raw_result_json {
        if let Ok(Value::String(s)) = serde_json::from_str::<Value>(raw) {
            return s;
        }
        return raw.to_string();
    }
    error_text.unwrap_or("").to_string()
}

fn unknown_result(
    model: &str,
    input_tokens: Option<u64>,
    cost_usd: Option<f64>,
    ms: u64,
    error: Option<String>,
) -> ExtractionResult {
    let mut ev = Map::new();
    ev.insert("source".into(), json!("none"));
    ev.insert("model".into(), json!(model));
    if let Some(tokens) = input_tokens {
        ev.insert("input_tokens".into(), json!(tokens));
    }
    if let Some(cost) = cost_usd {
        ev.insert("cost_usd".into(), json!(cost));
    }
    ev.insert("ms".into(), json!(ms));
    if let Some(err) = error {
        ev.insert("error".into(), json!(err));
    }
    ExtractionResult {
        report: RunReport {
            status: ReportStatus::Unknown,
            checkpoints: Vec::new(),
            blockers: Vec::new(),
            pr_url: None,
            tests: None,
            changed_files: Vec::new(),
            next: None,
            notes: None,
            source: ReportSource::None,
        },
        event_data: Value::Object(ev),
    }
}

struct ClairicOk {
    report: RunReport,
    input_tokens: Option<u64>,
    cost_usd: Option<f64>,
}

pub(crate) struct ClairicErr {
    pub message: String,
    pub input_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

impl ClairicErr {
    pub(crate) fn msg(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            input_tokens: None,
            cost_usd: None,
        }
    }
}

/// A single extracted field from a Clairic Workers AI response.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ClairicField {
    #[serde(default)]
    pub value: Value,
    #[serde(default)]
    pub valid: bool,
    #[serde(default)]
    pub confidence: f64,
    pub confidences: Option<Vec<f64>>,
}

impl ClairicField {
    pub(crate) fn text(&self, min_confidence: f64) -> Option<String> {
        if !self.valid || self.confidence < min_confidence {
            return None;
        }
        non_empty(self.value.as_str().map(str::to_string))
    }

    pub(crate) fn list(&self, min_confidence: f64) -> Vec<String> {
        if !self.valid {
            return Vec::new();
        }
        let Some(arr) = self.value.as_array() else {
            return Vec::new();
        };
        match &self.confidences {
            Some(confs) => arr
                .iter()
                .zip(confs)
                .filter_map(|(item, &conf)| {
                    if conf >= min_confidence {
                        non_empty(item.as_str().map(str::to_string))
                    } else {
                        None
                    }
                })
                .collect(),
            None if self.confidence >= min_confidence => arr
                .iter()
                .filter_map(|item| non_empty(item.as_str().map(str::to_string)))
                .collect(),
            None => Vec::new(),
        }
    }
}

/// Parsed Clairic response envelope with per-field answers and input-token cost.
pub(crate) struct ClairicParsed {
    pub answers: BTreeMap<String, ClairicField>,
    pub input_tokens: Option<u64>,
    pub cost_usd: Option<f64>,
}

pub(crate) fn default_http_client(timeout: Duration) -> Result<reqwest::Client, ClairicErr> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|e| ClairicErr::msg(format!("client build failed: {}", sanitize_reqwest_err(&e))))
}

fn model_path(model: &str) -> Cow<'_, str> {
    let trimmed = model.trim_start_matches('/');
    if trimmed.starts_with("@cf/") {
        Cow::Borrowed(trimmed)
    } else {
        Cow::Owned(format!("@cf/cloudflare/{trimmed}"))
    }
}

async fn read_body_capped(
    mut resp: reqwest::Response,
    timeout: Duration,
) -> Result<Vec<u8>, ClairicErr> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(ClairicErr::msg(format!(
                "timeout after {}s",
                timeout.as_secs()
            )));
        }
        let chunk = tokio::time::timeout(remaining, resp.chunk())
            .await
            .map_err(|_| ClairicErr::msg(format!("timeout after {}s", timeout.as_secs())))?
            .map_err(|e| ClairicErr::msg(format!("read failed: {}", sanitize_reqwest_err(&e))))?;
        let Some(chunk) = chunk else {
            return Ok(buf);
        };
        if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(ClairicErr::msg("response exceeded 1 MiB limit"));
        }
        buf.extend_from_slice(&chunk);
    }
}

/// Posts `body` to Cloudflare Workers AI Clairic endpoint and parses per-field answers + usage cost.
pub(crate) async fn post_clairic(
    http: &reqwest::Client,
    base_url: &str,
    creds: &Credentials,
    model: &str,
    timeout: Duration,
    body: &Value,
) -> Result<ClairicParsed, ClairicErr> {
    if !endpoint_allowed(base_url) {
        return Err(ClairicErr::msg("disallowed endpoint"));
    }
    let url = format!(
        "{}/accounts/{}/ai/run/{}",
        base_url.trim_end_matches('/'),
        creds.account_id,
        model_path(model),
    );

    let resp = http
        .post(&url)
        .bearer_auth(&creds.api_token)
        .timeout(timeout)
        .json(body)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                ClairicErr::msg(format!("timeout after {}s", timeout.as_secs()))
            } else {
                ClairicErr::msg(format!("request failed: {}", sanitize_reqwest_err(&e)))
            }
        })?;

    let status = resp.status();
    if !status.is_success() {
        return Err(ClairicErr::msg(format!("HTTP {}", status.as_u16())));
    }

    let bytes = read_body_capped(resp, timeout).await?;
    parse_clairic_fields(&bytes, model)
}

/// Parses a raw Workers AI Clairic JSON response into per-field answers + token cost.
pub(crate) fn parse_clairic_fields(bytes: &[u8], model: &str) -> Result<ClairicParsed, ClairicErr> {
    let parsed: Value =
        serde_json::from_slice(bytes).map_err(|e| ClairicErr::msg(format!("invalid json: {e}")))?;

    let input_tokens = parsed
        .pointer("/result/usage/input_tokens")
        .and_then(Value::as_u64);
    let cost_usd = input_tokens.map(|t| compute_cost_usd(model, t));

    if parsed.get("success").and_then(Value::as_bool) != Some(true) {
        let msg = parsed
            .pointer("/errors/0/message")
            .and_then(Value::as_str)
            .unwrap_or("clairic returned success=false");
        return Err(ClairicErr {
            message: msg.to_string(),
            input_tokens,
            cost_usd,
        });
    }

    let answers_val = parsed
        .pointer("/result/answers")
        .ok_or_else(|| ClairicErr {
            message: "missing result.answers".to_string(),
            input_tokens,
            cost_usd,
        })?;
    if !answers_val.is_object() {
        return Err(ClairicErr {
            message: "missing result.answers".to_string(),
            input_tokens,
            cost_usd,
        });
    }
    let answers: BTreeMap<String, ClairicField> = serde_json::from_value(answers_val.clone())
        .map_err(|e| ClairicErr {
            message: format!("invalid result.answers: {e}"),
            input_tokens,
            cost_usd,
        })?;

    Ok(ClairicParsed {
        answers,
        input_tokens,
        cost_usd,
    })
}

#[allow(clippy::too_many_arguments)]
async fn call_clairic(
    http: &reqwest::Client,
    base_url: &str,
    creds: &Credentials,
    model: &str,
    timeout: Duration,
    min_confidence: f64,
    text: &str,
    checkpoints: &[Checkpoint],
) -> Result<ClairicOk, ClairicErr> {
    let body = build_request_body(text, checkpoints);
    let parsed = post_clairic(http, base_url, creds, model, timeout, &body).await?;
    parse_clairic_report(parsed, min_confidence, checkpoints)
}

fn sanitize_reqwest_err(e: &reqwest::Error) -> String {
    // Strip URLs just in case, though account_id is not the secret token.
    if e.is_connect() {
        "connection error".to_string()
    } else if e.is_timeout() {
        "timeout".to_string()
    } else {
        "http client error".to_string()
    }
}

/// Builds the Clairic `state` + `fields` JSON request payload.
pub fn build_request_body(text: &str, checkpoints: &[Checkpoint]) -> Value {
    let mut state = cap_state(text);
    if !checkpoints.is_empty() {
        state.push_str("\n\nDefinition of done checkpoints:");
        for cp in checkpoints {
            state.push_str(&format!("\n- {}: {}", cp.id, cp.text));
        }
    }

    let mut fields = Map::new();
    fields.insert(
        "status".into(),
        json!({
            "type": "enum",
            "enum": ["done", "blocked", "partial", "failed", "unknown"],
            "instructions": "Run outcome status"
        }),
    );
    fields.insert(
        "blockers".into(),
        json!({
            "type": "list",
            "items": "text",
            "instructions": "Blockers preventing completion, or empty if none"
        }),
    );
    fields.insert(
        "pr_url".into(),
        json!({
            "type": "text",
            "instructions": "Pull request URL if mentioned"
        }),
    );
    fields.insert(
        "tests_passed".into(),
        json!({
            "type": "number",
            "integer": true,
            "instructions": "Count of tests passed"
        }),
    );
    fields.insert(
        "tests_failed".into(),
        json!({
            "type": "number",
            "integer": true,
            "instructions": "Count of tests failed"
        }),
    );
    fields.insert(
        "changed_files".into(),
        json!({
            "type": "list",
            "items": "text",
            "instructions": "File paths modified or created"
        }),
    );
    fields.insert(
        "next".into(),
        json!({
            "type": "text",
            "instructions": "Recommended next step"
        }),
    );
    fields.insert(
        "notes".into(),
        json!({
            "type": "text",
            "instructions": "Brief summary of what was done or what failed"
        }),
    );

    for (i, cp) in checkpoints.iter().enumerate() {
        fields.insert(
            format!("cp_{i}_met"),
            json!({
                "type": "boolean",
                "instructions": format!("Whether checkpoint '{}' ({}) was met", cp.id, cp.text)
            }),
        );
        fields.insert(
            format!("cp_{i}_evidence"),
            json!({
                "type": "text",
                "instructions": format!("Evidence for checkpoint '{}'", cp.id)
            }),
        );
    }

    json!({
        "state": state,
        "fields": fields,
    })
}

fn cap_state(text: &str) -> String {
    let total_chars = text.chars().count();
    if total_chars <= MAX_STATE_CHARS {
        return text.to_string();
    }
    let head_end = text
        .char_indices()
        .nth(STATE_HEAD_CHARS)
        .map_or(text.len(), |(idx, _)| idx);
    let tail_start = text
        .char_indices()
        .nth(total_chars.saturating_sub(STATE_TAIL_CHARS))
        .map_or(0, |(idx, _)| idx);
    format!(
        "{}\n[... {} characters omitted ...]\n{}",
        &text[..head_end],
        total_chars - MAX_STATE_CHARS,
        &text[tail_start..]
    )
}

fn parse_clairic_report(
    parsed: ClairicParsed,
    min_confidence: f64,
    checkpoints: &[Checkpoint],
) -> Result<ClairicOk, ClairicErr> {
    let ClairicParsed {
        answers,
        input_tokens,
        cost_usd,
    } = parsed;

    let status_ans = answers.get("status").ok_or_else(|| ClairicErr {
        message: "missing status answer".to_string(),
        input_tokens,
        cost_usd,
    })?;

    if status_ans.confidence < min_confidence {
        return Err(ClairicErr {
            message: format!(
                "low confidence: {:.3} < {min_confidence:.3}",
                status_ans.confidence
            ),
            input_tokens,
            cost_usd,
        });
    }

    let status_str = status_ans.value.as_str().ok_or_else(|| ClairicErr {
        message: "missing status value".to_string(),
        input_tokens,
        cost_usd,
    })?;
    let status = parse_status(status_str).ok_or_else(|| ClairicErr {
        message: format!("invalid status value: {status_str}"),
        input_tokens,
        cost_usd,
    })?;

    let blockers = string_list(answers.get("blockers"));
    let pr_url = optional_text(answers.get("pr_url"));
    let changed_files = string_list(answers.get("changed_files"));
    let next = optional_text(answers.get("next"));
    let mut notes = optional_text(answers.get("notes"));
    if let Some(n) = &mut notes {
        truncate(n, 500);
    }

    let tests_passed = optional_u64(answers.get("tests_passed"));
    let tests_failed = optional_u64(answers.get("tests_failed"));
    let tests = match (tests_passed, tests_failed) {
        (None, None) => None,
        (p, f) => Some(TestCounts {
            passed: p.unwrap_or(0),
            failed: f.unwrap_or(0),
        }),
    };

    let cp_results = checkpoints
        .iter()
        .enumerate()
        .map(|(i, cp)| {
            let met = answers
                .get(&format!("cp_{i}_met"))
                .and_then(|a| a.value.as_bool())
                .unwrap_or(false);
            let mut evidence = answers
                .get(&format!("cp_{i}_evidence"))
                .and_then(|a| a.value.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            truncate(&mut evidence, 200);
            CheckpointResult {
                id: cp.id.clone(),
                met,
                evidence,
            }
        })
        .collect();

    Ok(ClairicOk {
        report: RunReport {
            status,
            checkpoints: cp_results,
            blockers,
            pr_url,
            tests,
            changed_files,
            next,
            notes,
            source: ReportSource::Clairic,
        },
        input_tokens,
        cost_usd,
    })
}

fn compute_cost_usd(model: &str, input_tokens: u64) -> f64 {
    let price = if model.contains("clairic-flash") {
        CLAIRIC_FLASH_PRICE_PER_1M_INPUT_TOKENS
    } else {
        CLAIRIC_PRICE_PER_1M_INPUT_TOKENS
    };
    (input_tokens as f64 / 1_000_000.0) * price
}

fn parse_status(s: &str) -> Option<ReportStatus> {
    match s.trim().to_ascii_lowercase().as_str() {
        "done" => Some(ReportStatus::Done),
        "blocked" => Some(ReportStatus::Blocked),
        "partial" => Some(ReportStatus::Partial),
        "failed" => Some(ReportStatus::Failed),
        "unknown" => Some(ReportStatus::Unknown),
        _ => None,
    }
}

fn string_list(answer: Option<&ClairicField>) -> Vec<String> {
    answer
        .and_then(|a| a.value.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn optional_text(answer: Option<&ClairicField>) -> Option<String> {
    answer
        .and_then(|a| a.value.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn optional_u64(answer: Option<&ClairicField>) -> Option<u64> {
    let v = &answer?.value;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= u64::MAX as f64 {
        Some(f as u64)
    } else {
        None
    }
}

fn truncate(text: &mut String, limit: usize) {
    let mut chars = text.char_indices().skip(limit - 1);
    if let Some((last, _)) = chars.next()
        && chars.next().is_some()
    {
        text.truncate(last);
        text.push('…');
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cap_state_under_limit_is_unchanged() {
        let s = "a".repeat(5_999);
        assert_eq!(cap_state(&s), s);
        assert_eq!(cap_state(""), "");
    }

    #[test]
    fn cap_state_at_limit_is_unchanged() {
        let s = "ệ".repeat(6_000);
        assert_eq!(s.chars().count(), 6_000);
        assert_eq!(cap_state(&s), s);
    }

    #[test]
    fn cap_state_just_over_limit_omits_one_char() {
        let s: String = (0..=6_000)
            .map(|i| if i % 2 == 0 { 'ạ' } else { 'b' })
            .collect();
        assert_eq!(s.chars().count(), 6_001);
        let out = cap_state(&s);
        let chars: Vec<char> = s.chars().collect();
        let head: String = chars[..1_500].iter().collect();
        let tail: String = chars[6_001 - 4_500..].iter().collect();
        assert_eq!(
            out,
            format!("{head}\n[... 1 characters omitted ...]\n{tail}")
        );
    }

    #[test]
    fn cap_state_over_limit_multibyte_respects_char_boundaries() {
        let s = format!(
            "{}{}{}",
            "Xin chào ".repeat(500), // 4500 chars, multi-byte
            "ở",
            "Việt Nam!".repeat(300) // 2700 chars, multi-byte
        );
        let total = s.chars().count();
        assert_eq!(total, 7_201);
        let out = cap_state(&s);
        let chars: Vec<char> = s.chars().collect();
        let head: String = chars[..1_500].iter().collect();
        let tail: String = chars[total - 4_500..].iter().collect();
        let omitted = total - 6_000;
        let expected = format!("{head}\n[... {omitted} characters omitted ...]\n{tail}");
        assert_eq!(out, expected);
        // Marker is a single line between head and tail
        assert_eq!(out.lines().count(), 3);
    }
}
