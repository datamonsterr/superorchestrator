//! Shared request, answer validation and transport for routing deciders.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use so_core::config::{
    COMPLEXITY_ANCHORS, DEFAULT_TASK_FAMILY_INSTRUCTION, Decider, Policy, TASK_FAMILY_CRITERIA,
    TaskFamily,
};
use so_core::proto::RouteUsage;

use crate::clef;
use crate::http::read_capped;

pub const MAX_RESPONSE: usize = 1_000_000;
const SUM_TOLERANCE: f64 = 0.02;
/// Largest gap between the reported score and the probability-weighted mean of the anchors.
const SCORE_TOLERANCE: f64 = 0.25;

/// Environment lookup, a plain function so tests never touch the process environment.
pub type EnvFn = fn(&str) -> Option<String>;

pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// `KEY=VALUE` lines; `export ` prefixes, quotes and `#` comments are handled.
pub fn parse_dotenv(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let mut v = v.trim();
        if let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'')
            && let Some(end) = v[1..].find(q)
        {
            v = &v[1..=end];
        } else if let Some(i) = v.find(" #") {
            v = v[..i].trim();
        }
        out.insert(k.trim().to_string(), v.to_string());
    }
    out
}

/// Reads a dotenv file after expanding the operator's home directory.
pub(crate) fn read_dotenv(path: &str) -> Option<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(so_core::expand_tilde(path).ok()?).ok()?;
    Some(parse_dotenv(&text))
}

/// Task text over this many characters keeps its first 6000 and last 2000 characters, with an
/// omission marker between.
pub const DECIDER_TASK_CHARS: usize = 8000;
const DECIDER_TASK_HEAD: usize = 6000;
const DECIDER_TASK_TAIL: usize = 2000;

/// The task text as the decider sees it: unchanged up to `DECIDER_TASK_CHARS` characters,
/// else the first 6000, an omission marker, and the last 2000 characters.
pub fn decider_task(task: &str) -> Cow<'_, str> {
    let total = task.chars().count();
    if total <= DECIDER_TASK_CHARS {
        return Cow::Borrowed(task);
    }
    let head_end = task
        .char_indices()
        .nth(DECIDER_TASK_HEAD)
        .map_or(task.len(), |(i, _)| i);
    let tail_start = task
        .char_indices()
        .nth(total - DECIDER_TASK_TAIL)
        .map_or(task.len(), |(i, _)| i);
    Cow::Owned(format!(
        "{}\n[... {} characters omitted ...]\n{}",
        &task[..head_end],
        total - DECIDER_TASK_CHARS,
        &task[tail_start..]
    ))
}

pub struct DeciderRequest<'a> {
    pub task: &'a str,
    pub routing_instruction: &'a str,
    /// Agent profile name the work is for (`worker` by default).
    pub agent: &'a str,
    /// Whether to send the `task_family` question (a level configures `families`).
    pub ask_task_family: bool,
}

/// An answer that passed validation.
#[derive(Debug, Clone, PartialEq)]
pub struct Validated {
    /// The probability-weighted anchor index, 0 to `anchors - 1`.
    pub score: f64,
    /// `score` mapped to 0 to 100, one decimal.
    pub complexity: f64,
    pub confidence: f64,
    /// Probability per anchor, keyed "0" to "n-1".
    pub probabilities: BTreeMap<String, f64>,
    /// Selected task family, if answered and valid.
    pub task_family: Option<TaskFamily>,
    /// Task family confidence, if answered.
    pub task_family_confidence: Option<f64>,
    /// Task family probabilities, keyed by family name.
    pub task_family_probabilities: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeciderDecision {
    pub validated: Validated,
    pub usage: RouteUsage,
    /// The model that answered: the response's model id, else the requested one.
    pub model: String,
    /// Why an earlier model in this decider's chain was passed over.
    pub fallback_reason: Option<String>,
    /// True when accepted below the confidence gate as the final step (not cached).
    pub below_gate: bool,
}

/// Why the decider did not decide. `reason` carries no secrets.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeciderFailure {
    pub reason: String,
    pub confidence: Option<f64>,
    pub probabilities: BTreeMap<String, f64>,
    pub usage: RouteUsage,
    /// The model that gave the rejected answer; `None` when no model answered.
    pub model: Option<String>,
    /// The decider could not be reached or refused the request (transport error, timeout,
    /// 429, 5xx, a missing model, or a rejected key), as opposed to an answer that validation
    /// or the gate rejected. `reason` then names the models, the cause and the next step.
    pub unreachable: bool,
}

impl DeciderFailure {
    pub(crate) fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            ..Self::default()
        }
    }
}

pub(crate) fn add_usage(total: &mut RouteUsage, earlier: &RouteUsage) {
    total.input_tokens = total.input_tokens.saturating_add(earlier.input_tokens);
    total.output_tokens = total.output_tokens.saturating_add(earlier.output_tokens);
    total.cost += earlier.cost;
}

fn unit(v: &Value) -> Option<f64> {
    v.as_f64()
        .filter(|x| x.is_finite() && (0.0..=1.0).contains(x))
}

/// Maps an anchor index in `[0, anchors - 1]` to complexity 0 to 100, one decimal.
pub fn complexity_of(score: f64, anchors: usize) -> f64 {
    let top = (anchors - 1) as f64;
    (score / top * 100.0 * 10.0).round() / 10.0
}

/// Validation of a response body against the anchor list.
pub fn validate(data: &Value) -> Result<Validated, String> {
    let bad = |m: &str| Err(m.to_string());
    let n = COMPLEXITY_ANCHORS.len();
    let Some(answer) = data.pointer("/answers/complexity") else {
        return bad("response has no complexity answer");
    };
    if answer.get("type").and_then(Value::as_str) != Some("score") {
        return bad("answer type is not score");
    }
    let Some(score) = answer
        .get("score")
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite() && (0.0..=(n - 1) as f64).contains(x))
    else {
        return bad("score is not a finite number within the anchor range");
    };
    let Some(confidence) = answer.get("confidence").and_then(unit) else {
        return bad("confidence is not a finite number in [0, 1]");
    };
    let Some(map) = answer.get("probabilities").and_then(Value::as_object) else {
        return bad("probabilities missing");
    };
    let expected: Vec<String> = (0..n).map(|i| i.to_string()).collect();
    if map.len() != n || !expected.iter().all(|k| map.contains_key(k)) {
        return bad("probabilities do not cover exactly the anchors");
    }
    let mut probabilities = BTreeMap::new();
    for (k, v) in map {
        let Some(p) = unit(v) else {
            return bad("a probability is not a finite number in [0, 1]");
        };
        probabilities.insert(k.clone(), p);
    }
    if (probabilities.values().sum::<f64>() - 1.0).abs() > SUM_TOLERANCE {
        return bad("probabilities do not sum to 1");
    }
    let expected_score: f64 = probabilities
        .iter()
        .filter_map(|(k, p)| k.parse::<f64>().ok().map(|i| i * p))
        .sum();
    if (score - expected_score).abs() > SCORE_TOLERANCE {
        return bad("score disagrees with probabilities");
    }

    // Optional task_family answer: if present and a valid choice, extract it;
    // on missing or unknown data, gracefully fall back to None.
    let mut task_family = None;
    let mut task_family_confidence = None;
    let mut task_family_probabilities = BTreeMap::new();
    if let Some(tf_answer) = data.pointer("/answers/task_family")
        && tf_answer.get("type").and_then(Value::as_str) == Some("choice")
        && let Some(choice_str) = tf_answer.get("choice").and_then(Value::as_str)
        && let Ok(fam) = choice_str.parse::<TaskFamily>()
    {
        task_family = Some(fam);
        if let Some(map) = tf_answer.get("probabilities").and_then(Value::as_object) {
            for (k, v) in map {
                if let Some(p) = unit(v) {
                    task_family_probabilities.insert(k.clone(), p);
                }
            }
        }
        task_family_confidence = tf_answer
            .get("confidence")
            .and_then(unit)
            .or_else(|| task_family_probabilities.get(choice_str).copied());
    }

    Ok(Validated {
        score,
        complexity: complexity_of(score, n),
        confidence,
        probabilities,
        task_family,
        task_family_confidence,
        task_family_probabilities,
    })
}

/// Policy gate: checks complexity confidence, and applies the confidence threshold
/// to optional task_family independently of valid complexity.
pub fn gate(v: &mut Validated, policy: &Policy) -> Result<(), String> {
    if v.confidence < policy.min_confidence {
        return Err("confidence below the configured threshold".into());
    }
    gate_task_family(v, policy);
    Ok(())
}

pub(crate) fn gate_task_family(v: &mut Validated, policy: &Policy) {
    // Optional task_family requires confidence >= min_confidence and > 0.0.
    // If missing, zero, invalid, or below the policy threshold, drop it so ordinary
    // level ordering is preserved without rejecting valid complexity.
    if !v
        .task_family_confidence
        .is_some_and(|c| c >= policy.min_confidence && c > 0.0)
    {
        v.task_family = None;
        v.task_family_confidence = None;
        v.task_family_probabilities.clear();
    }
}

fn parse_usage(data: &Value) -> RouteUsage {
    let num = |k: &str| {
        data.pointer(&format!("/usage/{k}"))
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x >= 0.0)
    };
    RouteUsage {
        input_tokens: num("input_tokens").map_or(0, |x| x as u64),
        output_tokens: num("output_tokens").map_or(0, |x| x as u64),
        cost: num("cost").unwrap_or(0.0),
    }
}

pub fn build_payload(model: &str, req: &DeciderRequest<'_>) -> Value {
    let mut questions = json!({
        "complexity": {
            "type": "score",
            "instructions": req.routing_instruction,
            "criteria": COMPLEXITY_ANCHORS,
        },
    });
    if req.ask_task_family {
        let mut criteria_map = serde_json::Map::new();
        for (k, v) in TASK_FAMILY_CRITERIA {
            criteria_map.insert(k.to_string(), json!(v));
        }
        questions["task_family"] = json!({
            "type": "choice",
            "instructions": DEFAULT_TASK_FAMILY_INSTRUCTION,
            "criteria": criteria_map,
        });
    }
    json!({
        "model": model,
        "state": {
            "task_content": decider_task(req.task),
            "agent": req.agent,
        },
        "questions": questions,
    })
}

/// Longest wait honoured from `Retry-After`.
const MAX_RETRY_WAIT: Duration = Duration::from_secs(3);
/// Pause before retrying a failure that gave no `Retry-After`.
const BACKOFF: Duration = Duration::from_millis(150);

pub(crate) enum Attempt {
    Done(Value),
    /// Worth one retry after the given pause.
    Transient(String, Duration),
    /// Not retried.
    Permanent(String, Perm),
}

/// Why a failure is permanent.
#[derive(Clone, Copy)]
pub(crate) enum Perm {
    /// The endpoint reported a model error (HTTP 400/404 or a corresponding provider code).
    Model,
    Transport,
    /// The key was refused (HTTP 401/403): another model would be refused too.
    Auth,
    /// Anything else, such as an unreadable or oversized response.
    Other,
}

fn retry_after(resp: &reqwest::Response) -> Duration {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(BACKOFF, |s| Duration::from_secs(s).min(MAX_RETRY_WAIT))
}

/// Whether a decider endpoint uses an allowed transport: https, or plain http to a loopback host
/// (tests and local proxies). The bearer key must not travel in clear text.
pub fn endpoint_allowed(endpoint: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(endpoint) else {
        return false;
    };
    match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(|h| {
            h == "localhost"
                || h.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        }),
        _ => false,
    }
}

/// Shared classification for HTTP statuses and provider codes mapped to HTTP statuses.
pub(crate) fn classify_failure(
    backend: Decider,
    status: u16,
    detail: &str,
    wait: Duration,
) -> Attempt {
    let name = backend.name();
    let message = format!("{name} request failed ({detail})");
    match status {
        408 | 429 | 500..=599 => Attempt::Transient(message, wait),
        400 | 404 => Attempt::Permanent(
            format!(
                "{name} request failed ({detail}: the model id may not exist or the request was refused)"
            ),
            Perm::Model,
        ),
        401 | 403 => Attempt::Permanent(
            format!("{name} request failed ({detail}; the key was refused)"),
            Perm::Auth,
        ),
        _ => Attempt::Permanent(message, Perm::Other),
    }
}

/// Why one model gave no usable answer.
pub(crate) enum Failed {
    /// The endpoint reported a model error.
    Model(DeciderFailure),
    /// The request failed or the deadline elapsed.
    Unusable(DeciderFailure),
    /// A valid answer arrived but the gate rejected it.
    Gated(Box<(DeciderFailure, DeciderDecision)>),
    /// The answer failed validation, the key was refused, or another permanent error occurred.
    Final(DeciderFailure),
}

pub(crate) struct DeciderClient<'a> {
    pub backend: Decider,
    pub http: &'a reqwest::Client,
    pub endpoint: &'a str,
    pub key: &'a str,
    pub policy: &'a Policy,
    pub input_price_per_million: Option<f64>,
}

impl DeciderClient<'_> {
    async fn attempt(&self, payload: &Value, timeout: Duration) -> Attempt {
        let name = self.backend.name();
        let sent = self
            .http
            .post(self.endpoint)
            .timeout(timeout)
            .bearer_auth(self.key)
            .json(payload)
            .send()
            .await;
        let resp = match sent {
            Ok(r) => r,
            Err(e) => {
                let mut chain = String::new();
                let mut cur: Option<&dyn std::error::Error> = Some(&e);
                while let Some(err) = cur {
                    if !chain.is_empty() {
                        chain.push_str(": ");
                    }
                    chain.push_str(&err.to_string());
                    cur = err.source();
                }
                let lower = chain.to_ascii_lowercase();
                let cause = if lower.contains("proxy") {
                    "proxy config invalid"
                } else if lower.contains("tls")
                    || lower.contains("ssl")
                    || lower.contains("certificate")
                    || lower.contains("rustls")
                {
                    "tls"
                } else if lower.contains("dns")
                    || lower.contains("resolve")
                    || lower.contains("name or service not known")
                    || lower.contains("failed to lookup address")
                {
                    "dns"
                } else if e.is_timeout() {
                    "timeout"
                } else if e.is_connect() {
                    "connect"
                } else {
                    "request"
                };
                tracing::debug!(backend = name, cause, "decider request transport error");
                if e.is_timeout() || e.is_connect() {
                    return Attempt::Transient(
                        format!("{name} request timed out or could not connect ({cause})"),
                        BACKOFF,
                    );
                }
                return Attempt::Permanent(
                    format!("{name} request failed ({cause})"),
                    Perm::Transport,
                );
            }
        };
        let status = resp.status();
        let wait = retry_after(&resp);
        if !status.is_success() {
            let code = status.as_u16();
            return classify_failure(self.backend, code, &format!("HTTP {code}"), wait);
        }
        match read_capped(resp, MAX_RESPONSE).await {
            Ok(body) => match serde_json::from_slice(&body) {
                Ok(v) => match self.backend {
                    Decider::Clef => clef::unwrap_response(v, wait),
                    Decider::Jev => Attempt::Done(v),
                },
                Err(_) => {
                    Attempt::Permanent(format!("{name} returned an invalid response"), Perm::Other)
                }
            },
            Err(e) if e.contains("size limit") => Attempt::Permanent(
                format!("{name} response exceeds the size limit"),
                Perm::Other,
            ),
            Err(_) => Attempt::Transient(format!("{name} response could not be read"), BACKOFF),
        }
    }

    pub(crate) async fn decide_model(
        &self,
        model: &str,
        req: &DeciderRequest<'_>,
        deadline: Instant,
    ) -> Result<DeciderDecision, Failed> {
        let name = self.backend.name();
        let payload = build_payload(model, req);
        let mut last = String::new();
        for n in 0..2 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Failed::Unusable(DeciderFailure::new(if last.is_empty() {
                    format!("{name} request timed out")
                } else {
                    last
                })));
            }
            match self.attempt(&payload, left).await {
                Attempt::Done(data) => {
                    let mut usage = parse_usage(&data);
                    if let Some(price) = self.input_price_per_million {
                        usage.cost = usage.input_tokens as f64 * price / 1_000_000.0;
                    }
                    let answered = data
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|m| match self.backend {
                            Decider::Clef => m.parse::<so_core::config::ClefModel>().is_ok(),
                            Decider::Jev => !m.is_empty() && m.len() <= 200,
                        })
                        .unwrap_or(model)
                        .to_string();
                    let mut validated = validate(&data).map_err(|e| {
                        Failed::Final(DeciderFailure {
                            usage: usage.clone(),
                            model: Some(answered.clone()),
                            ..DeciderFailure::new(format!(
                                "{name} returned an invalid response ({e})"
                            ))
                        })
                    })?;
                    if self.backend == Decider::Clef {
                        validated
                            .task_family_probabilities
                            .retain(|key, _| key.parse::<TaskFamily>().is_ok());
                    }
                    return match gate(&mut validated, self.policy) {
                        Ok(()) => Ok(DeciderDecision {
                            validated,
                            usage,
                            model: answered,
                            fallback_reason: None,
                            below_gate: false,
                        }),
                        Err(e) => {
                            gate_task_family(&mut validated, self.policy);
                            let failure = DeciderFailure {
                                reason: format!("{name} decision rejected: {e}"),
                                confidence: Some(validated.confidence),
                                probabilities: validated.probabilities.clone(),
                                usage: usage.clone(),
                                model: Some(answered.clone()),
                                unreachable: false,
                            };
                            let decision = DeciderDecision {
                                validated,
                                usage,
                                model: answered,
                                fallback_reason: None,
                                below_gate: false,
                            };
                            Err(Failed::Gated(Box::new((failure, decision))))
                        }
                    };
                }
                Attempt::Permanent(r, why) => {
                    let mut f = DeciderFailure::new(r);
                    return Err(match why {
                        Perm::Model => Failed::Model(f),
                        Perm::Transport => Failed::Unusable(f),
                        Perm::Auth => {
                            f.unreachable = true;
                            Failed::Final(f)
                        }
                        Perm::Other => Failed::Final(f),
                    });
                }
                Attempt::Transient(r, wait) => {
                    last = r;
                    if n == 0 {
                        let pause = wait.min(deadline.saturating_duration_since(Instant::now()));
                        tokio::time::sleep(pause).await;
                    }
                }
            }
        }
        Err(Failed::Unusable(DeciderFailure::new(last)))
    }
}
