//! Fail-open Cloudflare Workers AI ("Clairic") client for CI failure extraction.
//! Credentials and raw CI log text are never logged.

#![allow(dead_code)] // Wired into review_gate in T3.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use so_core::config::{Clairic, endpoint_allowed};
use so_core::expand_tilde;
use so_router::jev::{parse_dotenv, process_env};

const ENV_ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";
const ENV_API_TOKEN: &str = "CLOUDFLARE_API_TOKEN";
const MAX_RESPONSE_BYTES: usize = 1_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ClairicAnswer {
    pub first_error: Option<String>,
    pub location: Option<String>,
    pub failing_tests: Vec<String>,
    pub step: Option<String>,
}

struct Creds {
    account_id: String,
    api_token: String,
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

fn resolve_creds(cfg: &Clairic, env: impl Fn(&str) -> Option<String>) -> Option<Creds> {
    let mut account_id = non_empty(env(ENV_ACCOUNT_ID));
    let mut api_token = non_empty(env(ENV_API_TOKEN));

    if account_id.is_none() || api_token.is_none() {
        let dotenv: BTreeMap<String, String> = expand_tilde(&cfg.key_file)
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

    Some(Creds {
        account_id: account_id?,
        api_token: api_token?,
    })
}

/// Returns the trailing slice of `log` at most `max_bytes` long, aligned to a UTF-8 char boundary.
fn tail_log(log: &str, max_bytes: usize) -> &str {
    if log.len() <= max_bytes {
        return log;
    }
    let mut start = log.len() - max_bytes;
    while !log.is_char_boundary(start) {
        start += 1;
    }
    &log[start..]
}

#[derive(Deserialize)]
struct ApiResponse {
    #[serde(default)]
    success: bool,
    result: Option<ApiResult>,
}

#[derive(Deserialize)]
struct ApiResult {
    answers: Option<ApiAnswers>,
}

#[derive(Deserialize)]
struct ApiAnswers {
    first_error: Option<TextAnswer>,
    location: Option<TextAnswer>,
    failing_tests: Option<ListAnswer>,
    job_step: Option<TextAnswer>,
}

#[derive(Deserialize)]
struct TextAnswer {
    value: Option<String>,
    #[serde(default)]
    valid: bool,
    #[serde(default)]
    confidence: f64,
}

#[derive(Deserialize)]
struct ListAnswer {
    #[serde(default)]
    value: Vec<String>,
    confidences: Option<Vec<f64>>,
    #[serde(default)]
    confidence: f64,
    #[serde(default)]
    valid: bool,
}

fn filter_text(ans: Option<TextAnswer>, min_confidence: f64) -> Option<String> {
    let ans = ans?;
    if !ans.valid || ans.confidence < min_confidence {
        return None;
    }
    non_empty(ans.value)
}

fn filter_list(ans: Option<ListAnswer>, min_confidence: f64) -> Vec<String> {
    let Some(ans) = ans else {
        return Vec::new();
    };
    if !ans.valid {
        return Vec::new();
    }
    match ans.confidences {
        Some(confs) => ans
            .value
            .into_iter()
            .zip(confs)
            .filter_map(|(item, conf)| {
                if conf >= min_confidence {
                    non_empty(Some(item))
                } else {
                    None
                }
            })
            .collect(),
        None if ans.confidence >= min_confidence => ans
            .value
            .into_iter()
            .filter_map(|item| non_empty(Some(item)))
            .collect(),
        None => Vec::new(),
    }
}

fn parse_response(bytes: &[u8], min_confidence: f64) -> Option<ClairicAnswer> {
    let parsed: ApiResponse = match serde_json::from_slice(bytes) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(error = %err, "clairic response parse failed");
            return None;
        }
    };
    if !parsed.success {
        tracing::warn!("clairic response reported success=false");
        return None;
    }
    let answers = parsed.result.and_then(|r| r.answers)?;
    let out = ClairicAnswer {
        first_error: filter_text(answers.first_error, min_confidence),
        location: filter_text(answers.location, min_confidence),
        failing_tests: filter_list(answers.failing_tests, min_confidence),
        step: filter_text(answers.job_step, min_confidence),
    };
    if out.first_error.is_none()
        && out.location.is_none()
        && out.failing_tests.is_empty()
        && out.step.is_none()
    {
        tracing::debug!("clairic produced no answers above confidence threshold");
        return None;
    }
    Some(out)
}

async fn read_body_capped(mut resp: reqwest::Response) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    while let Some(chunk) = match resp.chunk().await {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "clairic response read failed");
            return None;
        }
    } {
        if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
            tracing::warn!("clairic response exceeded size cap");
            return None;
        }
        buf.extend_from_slice(&chunk);
    }
    Some(buf)
}

pub(crate) async fn extract(cfg: &Clairic, log: &str) -> Option<ClairicAnswer> {
    extract_with_env(cfg, log, process_env).await
}

async fn extract_with_env(
    cfg: &Clairic,
    log: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<ClairicAnswer> {
    if !cfg.enabled {
        tracing::debug!("clairic disabled");
        return None;
    }
    if !endpoint_allowed(&cfg.endpoint) {
        tracing::warn!("clairic endpoint disallowed");
        return None;
    }
    let Some(creds) = resolve_creds(cfg, env) else {
        tracing::debug!("clairic credentials missing");
        return None;
    };

    let timeout = Duration::from_millis(cfg.timeout_ms.max(1));
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
    {
        Ok(c) => c,
        Err(err) => {
            tracing::warn!(error = %err, "clairic client build failed");
            return None;
        }
    };

    let url = format!(
        "{}/accounts/{}/ai/run/@cf/cloudflare/{}",
        cfg.endpoint.trim_end_matches('/'),
        creds.account_id,
        cfg.model
    );
    let body = json!({
        "model": cfg.model,
        "state": tail_log(log, cfg.max_log_bytes),
        "fields": {
            "first_error": {
                "type": "text",
                "instructions": "The first error message line"
            },
            "location": {
                "type": "text",
                "instructions": "file:line of the first error"
            },
            "failing_tests": {
                "type": "list",
                "instructions": "Names of failing tests",
                "items": "text"
            },
            "job_step": {
                "type": "text",
                "instructions": "The failing step or command"
            }
        }
    });

    let resp = match client
        .post(url)
        .bearer_auth(creds.api_token)
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!(error = %err, "clairic request failed");
            return None;
        }
    };

    if !resp.status().is_success() {
        tracing::warn!(status = %resp.status(), "clairic returned non-success status");
        return None;
    }

    let bytes = read_body_capped(resp).await?;
    parse_response(&bytes, cfg.min_confidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const RESPONSE_FIXTURE: &str = include_str!("../../tests/fixtures/clairic/response.json");

    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let map: BTreeMap<&str, &str> = pairs.iter().copied().collect();
        move |k| map.get(k).map(|v| (*v).to_string())
    }

    fn write_key_file(dir: &tempfile::TempDir, content: &str) -> String {
        let path = dir.path().join("cloudflare.env");
        std::fs::write(&path, content).unwrap();
        path.to_string_lossy().into_owned()
    }

    async fn spawn_mock_server(
        status: &str,
        body: String,
        delay: Duration,
    ) -> (
        String,
        tokio::sync::oneshot::Receiver<(String, BTreeMap<String, String>, serde_json::Value)>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let status = status.to_string();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                let Ok(n) = stream.read(&mut chunk).await else {
                    return;
                };
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let headers_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in headers_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_len = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_len
                {
                    break;
                }
            }
            if let Some(end) = header_end {
                let head = String::from_utf8_lossy(&buf[..end - 4]);
                let mut lines = head.lines();
                let req_line = lines.next().unwrap_or_default().to_string();
                let mut headers = BTreeMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let json_body: serde_json::Value =
                    serde_json::from_slice(&buf[end..end + content_len]).unwrap_or_default();
                let _ = tx.send((req_line, headers, json_body));
            }
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
        });
        (format!("http://{addr}"), rx)
    }

    #[test]
    fn parses_recorded_response_fixture() {
        let ans = parse_response(RESPONSE_FIXTURE.as_bytes(), 0.7).unwrap();
        assert_eq!(
            ans.first_error.as_deref(),
            Some("error[E0308]: mismatched types")
        );
        assert_eq!(ans.location.as_deref(), Some("crates/foo/src/lib.rs:42:9"));
        assert_eq!(ans.failing_tests, vec!["tests::adds_two"]);
        assert_eq!(ans.step, None);
    }

    #[test]
    fn drops_low_confidence_and_invalid_answers() {
        let payload = serde_json::json!({
            "success": true,
            "result": {
                "answers": {
                    "first_error": { "type": "text", "value": "err", "valid": false, "confidence": 0.99 },
                    "location": { "type": "text", "value": "a.rs:1", "valid": true, "confidence": 0.5 },
                    "job_step": { "type": "text", "value": "cargo test", "valid": true, "confidence": 0.8 },
                    "failing_tests": {
                        "type": "list",
                        "value": ["t1", "t2"],
                        "confidences": [0.4, 0.85],
                        "confidence": 0.4,
                        "valid": true
                    }
                }
            }
        });
        let ans = parse_response(payload.to_string().as_bytes(), 0.7).unwrap();
        assert_eq!(ans.first_error, None);
        assert_eq!(ans.location, None);
        assert_eq!(ans.step.as_deref(), Some("cargo test"));
        assert_eq!(ans.failing_tests, vec!["t2"]);

        // When nothing passes the bar, returns None.
        assert!(parse_response(payload.to_string().as_bytes(), 0.95).is_none());
    }

    #[test]
    fn tail_log_is_char_boundary_safe() {
        let s = "abcéé";
        assert_eq!(tail_log(s, 100), "abcéé");
        // 'é' is 2 bytes; last 3 bytes lands in the middle of the first 'é'
        assert_eq!(tail_log(s, 3), "é");
        assert_eq!(tail_log(s, 0), "");
    }

    #[tokio::test]
    async fn mock_server_sends_expected_request_and_parses_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = write_key_file(
            &dir,
            "CLOUDFLARE_ACCOUNT_ID=acct-123\nCLOUDFLARE_API_TOKEN=tok-secret\n",
        );
        let (endpoint, rx) =
            spawn_mock_server("200 OK", RESPONSE_FIXTURE.to_string(), Duration::ZERO).await;
        let cfg = Clairic {
            enabled: true,
            key_file,
            endpoint,
            model: "clairic-flash".into(),
            timeout_ms: 2000,
            min_confidence: 0.7,
            max_log_bytes: 24000,
        };
        let ans = extract_with_env(&cfg, "some log tail", env_from(&[]))
            .await
            .unwrap();
        assert_eq!(
            ans.first_error.as_deref(),
            Some("error[E0308]: mismatched types")
        );

        let (req_line, headers, body) = rx.await.unwrap();
        assert!(
            req_line.starts_with("POST /accounts/acct-123/ai/run/@cf/cloudflare/clairic-flash "),
            "unexpected request line: {req_line}"
        );
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer tok-secret")
        );
        assert_eq!(body["model"], "clairic-flash");
        assert_eq!(body["state"], "some log tail");
        assert_eq!(body["fields"]["first_error"]["type"], "text");
        assert_eq!(body["fields"]["location"]["type"], "text");
        assert_eq!(body["fields"]["job_step"]["type"], "text");
        assert_eq!(body["fields"]["failing_tests"]["type"], "list");
        assert_eq!(body["fields"]["failing_tests"]["items"], "text");
    }

    #[tokio::test]
    async fn env_vars_override_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = write_key_file(
            &dir,
            "CLOUDFLARE_ACCOUNT_ID=file-acct\nCLOUDFLARE_API_TOKEN=file-tok\n",
        );
        let (endpoint, rx) =
            spawn_mock_server("200 OK", RESPONSE_FIXTURE.to_string(), Duration::ZERO).await;
        let cfg = Clairic {
            key_file,
            endpoint,
            ..Clairic::default()
        };
        let ans = extract_with_env(
            &cfg,
            "log",
            env_from(&[
                ("CLOUDFLARE_ACCOUNT_ID", "env-acct"),
                ("CLOUDFLARE_API_TOKEN", "env-tok"),
            ]),
        )
        .await;
        assert!(ans.is_some());
        let (req_line, headers, _) = rx.await.unwrap();
        assert!(req_line.contains("/accounts/env-acct/"));
        assert_eq!(
            headers.get("authorization").map(String::as_str),
            Some("Bearer env-tok")
        );
    }

    #[tokio::test]
    async fn fail_open_on_500_timeout_missing_key_disabled_and_success_false() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = write_key_file(
            &dir,
            "CLOUDFLARE_ACCOUNT_ID=acct\nCLOUDFLARE_API_TOKEN=tok\n",
        );

        // 500
        let (endpoint, _) =
            spawn_mock_server("500 Internal Server Error", "oops".into(), Duration::ZERO).await;
        let cfg = Clairic {
            key_file: key_file.clone(),
            endpoint,
            ..Clairic::default()
        };
        assert!(extract_with_env(&cfg, "log", env_from(&[])).await.is_none());

        // timeout
        let (endpoint, _) = spawn_mock_server(
            "200 OK",
            RESPONSE_FIXTURE.to_string(),
            Duration::from_millis(250),
        )
        .await;
        let cfg = Clairic {
            key_file: key_file.clone(),
            endpoint,
            timeout_ms: 50,
            ..Clairic::default()
        };
        assert!(extract_with_env(&cfg, "log", env_from(&[])).await.is_none());

        // success: false
        let (endpoint, _) = spawn_mock_server(
            "200 OK",
            r#"{"success":false,"result":null,"errors":["bad"]}"#.into(),
            Duration::ZERO,
        )
        .await;
        let cfg = Clairic {
            key_file: key_file.clone(),
            endpoint,
            ..Clairic::default()
        };
        assert!(extract_with_env(&cfg, "log", env_from(&[])).await.is_none());

        // missing key
        let cfg = Clairic {
            key_file: dir
                .path()
                .join("missing.env")
                .to_string_lossy()
                .into_owned(),
            ..Clairic::default()
        };
        assert!(extract_with_env(&cfg, "log", env_from(&[])).await.is_none());

        // disabled
        let cfg = Clairic {
            enabled: false,
            key_file,
            ..Clairic::default()
        };
        assert!(extract_with_env(&cfg, "log", env_from(&[])).await.is_none());
    }

    #[tokio::test]
    #[ignore]
    async fn clairic_live() {
        let cfg = Clairic::default();
        if resolve_creds(&cfg, process_env).is_none() {
            return;
        }
        let req: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/clairic/request.json"))
                .unwrap();
        let state = req["state"].as_str().unwrap();
        let ans = extract(&cfg, state).await.expect("live clairic answer");
        assert!(ans.first_error.is_some());
    }
}
