//! Jev decider client (SPEC 8.3): OpenRouter `POST /api/alpha/decisions`.
//! The API key is never logged, printed or placed in an error message.

use std::time::Instant;

use so_core::config::{Decider, Jev, JevModels, Policy};

pub use crate::decider::{
    DECIDER_TASK_CHARS, DeciderDecision as JevDecision, DeciderFailure as JevFailure,
    DeciderRequest as JevRequest, EnvFn, MAX_RESPONSE, Validated, build_payload, complexity_of,
    decider_task, endpoint_allowed, gate, parse_dotenv, process_env, validate,
};
use crate::decider::{DeciderClient, Failed, read_dotenv};

#[cfg(test)]
use {
    serde_json::{Value, json},
    so_core::config::{
        COMPLEXITY_ANCHORS, DEFAULT_TASK_FAMILY_INSTRUCTION, TASK_FAMILY_CRITERIA, TaskFamily,
    },
    std::borrow::Cow,
};

/// The key from `key_env`, else from the dotenv `key_file`. `None` when neither has one.
pub fn resolve_key(cfg: &Jev, env: EnvFn) -> Option<String> {
    if let Some(k) = env(&cfg.key_env).filter(|k| !k.trim().is_empty()) {
        return Some(k.trim().to_string());
    }
    read_dotenv(cfg.key_file.as_deref()?)?
        .remove(&cfg.key_env)
        .filter(|k| !k.is_empty())
}

/// Share of `router.jev.timeout` the primary model may use when a fallback is configured; the
/// rest is left for the fallback, so the whole call stays within the timeout.
const PRIMARY_SHARE: (u32, u32) = (3, 5);

const NEXT_STEP: &str = "Check the model id (it may not exist), the OpenRouter key and the network, or choose another model with router.jev.model (or SUPERORCHESTRATOR_ROUTER_MODEL).";

/// The error text for a decider that could not be reached. Names every model tried and the
/// cause; never the key.
fn unreachable_reason(key_env: &str, tried: &[(&str, &str, bool)]) -> String {
    let parts: Vec<String> = tried
        .iter()
        .enumerate()
        .map(|(i, (model, cause, _))| {
            let who = if i == 0 { "model" } else { "fallback model" };
            format!("{who} `{model}`: {cause}")
        })
        .collect();
    let auth = tried.iter().any(|t| t.2);
    let next = if auth {
        format!("Check {key_env} or router.jev.key_file.")
    } else {
        NEXT_STEP.to_string()
    };
    format!("decider unreachable: {}. {next}", parts.join("; "))
}

/// Asks the decider. A transient failure (5xx, 429, 408, a refused connection) is retried once
/// while time remains; a timeout is not retried, as it uses up the time left for that model.
/// When the primary model is unusable (transport error, timeout, 429, 5xx, or 400/404 for a
/// missing model) the fallback model is tried; a rejection by validation or the gate is final
/// and never reaches the fallback, and a refused key (401/403) does not either, since the
/// fallback would be refused too. The whole call stays within `router.jev.timeout`.
/// Failures where no model could be reached carry `unreachable`. Rejections keep the usage
/// the call cost.
pub async fn decide(
    http: &reqwest::Client,
    cfg: &Jev,
    models: &JevModels,
    policy: &Policy,
    key: &str,
    req: &JevRequest<'_>,
) -> Result<JevDecision, JevFailure> {
    if !endpoint_allowed(&cfg.endpoint) {
        return Err(JevFailure::new(
            "Jev endpoint must use https (http is allowed only for loopback)",
        ));
    }
    let client = DeciderClient {
        backend: Decider::Jev,
        http,
        endpoint: &cfg.endpoint,
        key,
        policy,
        input_price_per_million: None,
    };
    let start = Instant::now();
    let total = cfg.timeout.as_duration();
    let fallback = models.fallback.as_deref();
    let primary_end = match fallback {
        Some(_) => start + total * PRIMARY_SHARE.0 / PRIMARY_SHARE.1,
        None => start + total,
    };
    let primary = models.primary.as_str();
    let first = match client.decide_model(primary, req, primary_end).await {
        Ok(d) => return Ok(d),
        Err(Failed::Final(mut f)) => {
            if f.unreachable {
                f.reason = unreachable_reason(&cfg.key_env, &[(primary, &f.reason, true)]);
            }
            return Err(f);
        }
        Err(Failed::Gated(boxed)) => {
            let mut f = boxed.0;
            if f.unreachable {
                f.reason = unreachable_reason(&cfg.key_env, &[(primary, &f.reason, true)]);
            }
            return Err(f);
        }
        Err(Failed::Unusable(f) | Failed::Model(f)) => f,
    };
    let unreachable = |reason: String| JevFailure {
        reason,
        unreachable: true,
        ..JevFailure::default()
    };
    let Some(fb) = fallback else {
        return Err(unreachable(unreachable_reason(
            &cfg.key_env,
            &[(primary, &first.reason, false)],
        )));
    };
    match client.decide_model(fb, req, start + total).await {
        Ok(d) => Ok(d),
        Err(Failed::Final(mut f)) => {
            if f.unreachable {
                f.reason = unreachable_reason(
                    &cfg.key_env,
                    &[(primary, &first.reason, false), (fb, &f.reason, true)],
                );
            }
            Err(f)
        }
        Err(Failed::Gated(boxed)) => {
            let mut f = boxed.0;
            if f.unreachable {
                f.reason = unreachable_reason(
                    &cfg.key_env,
                    &[(primary, &first.reason, false), (fb, &f.reason, true)],
                );
            }
            Err(f)
        }
        Err(Failed::Unusable(f) | Failed::Model(f)) => Err(unreachable(unreachable_reason(
            &cfg.key_env,
            &[(primary, &first.reason, false), (fb, &f.reason, false)],
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(score: Value, conf: Value, probs: Value) -> Value {
        json!({"answers": {"complexity": {"type": "score", "score": score,
            "confidence": conf, "probabilities": probs, "legend": {}}}})
    }

    fn probs() -> Value {
        json!({"0": 0.0, "1": 0.1, "2": 0.6, "3": 0.3, "4": 0.0})
    }

    fn ok_body() -> Value {
        body(json!(2.2), json!(0.9), probs())
    }

    #[test]
    fn accepts_a_valid_answer_and_maps_the_score() {
        let v = validate(&ok_body()).unwrap();
        assert_eq!(v.score, 2.2);
        assert_eq!(v.complexity, 55.0);
        assert_eq!(v.probabilities.len(), 5);
    }

    #[test]
    fn rejects_a_score_that_disagrees_with_the_probabilities() {
        // Mean of probs() is 2.2.
        assert!(validate(&body(json!(2.4), json!(0.9), probs())).is_ok());
        assert!(validate(&body(json!(2.0), json!(0.9), probs())).is_ok());
        let e = validate(&body(json!(2.6), json!(0.9), probs())).unwrap_err();
        assert!(e.contains("disagrees"), "{e}");
        assert!(validate(&body(json!(1.9), json!(0.9), probs())).is_err());
    }

    #[test]
    fn complexity_mapping_is_linear_and_rounded_to_one_decimal() {
        assert_eq!(complexity_of(0.0, 5), 0.0);
        assert_eq!(complexity_of(1.0, 5), 25.0);
        assert_eq!(complexity_of(4.0, 5), 100.0);
        assert_eq!(complexity_of(1.0 / 3.0, 5), 8.3);
        assert_eq!(complexity_of(2.999, 5), 75.0);
    }

    #[test]
    fn rejects_each_bad_case() {
        let mut wrong_type = ok_body();
        wrong_type["answers"]["complexity"]["type"] = json!("choice");
        let mut other_question = ok_body();
        other_question["answers"] = json!({"route": other_question["answers"]["complexity"]});
        let cases = [
            ("wrong type", wrong_type),
            ("wrong question", other_question),
            ("score above range", body(json!(4.5), json!(0.9), probs())),
            ("score negative", body(json!(-0.1), json!(0.9), probs())),
            ("score string", body(json!("2"), json!(0.9), probs())),
            ("score null (NaN)", body(Value::Null, json!(0.9), probs())),
            ("conf > 1", body(json!(2.0), json!(1.5), probs())),
            ("conf negative", body(json!(2.0), json!(-0.1), probs())),
            ("conf string", body(json!(2.0), json!("0.9"), probs())),
            ("conf null (NaN)", body(json!(2.0), Value::Null, probs())),
            (
                "missing key",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.2, "1": 0.2, "2": 0.3, "3": 0.3}),
                ),
            ),
            (
                "extra key",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.1, "2": 0.6, "3": 0.2, "4": 0.1, "5": 0.0}),
                ),
            ),
            (
                "wrong key names",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.1, "2": 0.6, "3": 0.3, "five": 0.0}),
                ),
            ),
            (
                "sum low",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.1, "2": 0.5, "3": 0.3, "4": 0.0}),
                ),
            ),
            (
                "sum high",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.1, "2": 0.7, "3": 0.4, "4": 0.0}),
                ),
            ),
            (
                "prob > 1",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.0, "2": 1.2, "3": -0.2, "4": 0.0}),
                ),
            ),
            (
                "prob string",
                body(
                    json!(2.0),
                    json!(0.9),
                    json!({"0": 0.0, "1": 0.1, "2": "0.6", "3": 0.3, "4": 0.0}),
                ),
            ),
            ("probabilities missing", {
                let mut b = ok_body();
                b["answers"]["complexity"]
                    .as_object_mut()
                    .unwrap()
                    .remove("probabilities");
                b
            }),
            ("no answer", json!({})),
        ];
        for (name, data) in cases {
            assert!(validate(&data).is_err(), "{name}");
        }
    }

    #[test]
    fn score_bounds_are_inclusive() {
        let at = |i: &str| {
            let mut m = json!({"0": 0.0, "1": 0.0, "2": 0.0, "3": 0.0, "4": 0.0});
            m[i] = json!(1.0);
            m
        };
        assert!(validate(&body(json!(0), json!(0.9), at("0"))).is_ok());
        assert!(validate(&body(json!(4), json!(0.9), at("4"))).is_ok());
    }

    #[test]
    fn sum_tolerance_is_two_percent() {
        let p = |s: f64| json!({"0": 0.0, "1": 0.1, "2": s, "3": 0.3, "4": 0.0});
        assert!(validate(&body(json!(2.0), json!(0.9), p(0.61))).is_ok());
        assert!(validate(&body(json!(2.0), json!(0.9), p(0.65))).is_err());
    }

    #[test]
    fn gate_checks_confidence_only() {
        let mut v = validate(&ok_body()).unwrap();
        let p = |c, m| Policy {
            min_confidence: c,
            min_margin: m,
        };
        assert!(gate(&mut v, &p(0.6, 0.1)).is_ok());
        assert!(gate(&mut v, &p(0.95, 0.1)).is_err());
        // The deprecated margin is ignored.
        assert!(gate(&mut v, &p(0.6, 0.99)).is_ok());
    }

    #[test]
    fn gate_filters_optional_task_family_by_confidence_independently() {
        let p = |c| Policy {
            min_confidence: c,
            min_margin: 0.1,
        };
        let mut ok = ok_body();
        ok["answers"]["task_family"] = json!({
            "type": "choice",
            "choice": "code_review",
            "confidence": 0.88,
            "probabilities": {"code_review": 0.88}
        });
        // High family confidence (0.88 >= 0.6) keeps task_family
        let mut v = validate(&ok).unwrap();
        assert!(gate(&mut v, &p(0.6)).is_ok());
        assert_eq!(v.task_family, Some(TaskFamily::CodeReview));
        assert_eq!(v.task_family_confidence, Some(0.88));

        // Low family confidence (0.4 < 0.6) drops task_family without rejecting complexity
        ok["answers"]["task_family"]["confidence"] = json!(0.4);
        ok["answers"]["task_family"]["probabilities"]["code_review"] = json!(0.4);
        let mut v_low = validate(&ok).unwrap();
        assert!(gate(&mut v_low, &p(0.6)).is_ok());
        assert_eq!(v_low.task_family, None);
        assert_eq!(v_low.task_family_confidence, None);
        assert!(v_low.task_family_probabilities.is_empty());

        // Zero family confidence drops task_family even with min_confidence 0.0
        ok["answers"]["task_family"]["confidence"] = json!(0.0);
        ok["answers"]["task_family"]["probabilities"]["code_review"] = json!(0.0);
        let mut v_zero = validate(&ok).unwrap();
        assert!(gate(&mut v_zero, &p(0.0)).is_ok());
        assert_eq!(v_zero.task_family, None);

        // Missing confidence field falls back to choice probability
        ok["answers"]["task_family"] = json!({
            "type": "choice",
            "choice": "code_review",
            "probabilities": {"code_review": 0.85}
        });
        let mut v_prob = validate(&ok).unwrap();
        assert_eq!(v_prob.task_family_confidence, Some(0.85));
        assert!(gate(&mut v_prob, &p(0.6)).is_ok());
        assert_eq!(v_prob.task_family, Some(TaskFamily::CodeReview));

        // Missing confidence and missing probability drops task_family
        ok["answers"]["task_family"] = json!({
            "type": "choice",
            "choice": "code_review"
        });
        let mut v_missing = validate(&ok).unwrap();
        assert_eq!(v_missing.task_family_confidence, None);
        assert!(gate(&mut v_missing, &p(0.6)).is_ok());
        assert_eq!(v_missing.task_family, None);
    }

    #[test]
    fn payload_asks_complexity_and_task_family_and_sends_no_account_context() {
        let req = JevRequest {
            task: "t",
            routing_instruction: "rate it",
            agent: "worker",
            ask_task_family: true,
        };
        let b = build_payload("m", &req);
        let q = &b["questions"]["complexity"];
        assert_eq!(q["type"], "score");
        assert_eq!(q["instructions"], "rate it");
        assert_eq!(q["criteria"].as_array().unwrap().len(), 5);
        assert_eq!(q["criteria"][0], COMPLEXITY_ANCHORS[0]);

        let tf = &b["questions"]["task_family"];
        assert_eq!(tf["type"], "choice");
        assert_eq!(tf["instructions"], DEFAULT_TASK_FAMILY_INSTRUCTION);
        let tf_criteria = tf["criteria"].as_object().unwrap();
        assert_eq!(tf_criteria.len(), 8);
        assert_eq!(
            tf_criteria["code_implementation"],
            TASK_FAMILY_CRITERIA[0].1
        );
        for &(k, _) in &TASK_FAMILY_CRITERIA {
            assert!(tf_criteria.contains_key(k), "missing criterion key {k}");
        }
        assert_eq!(b["questions"].as_object().unwrap().len(), 2);
        assert!(b["state"].get("context").is_none());
        assert_eq!(b["state"]["task_content"], "t");
    }

    #[test]
    fn state_has_only_task_content_and_agent() {
        let req = JevRequest {
            task: "t",
            routing_instruction: "rate it",
            agent: "worker",
            ask_task_family: false,
        };
        let b = build_payload("m", &req);
        let mut keys: Vec<&str> = b["state"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort();
        assert_eq!(keys, ["agent", "task_content"]);
        assert_eq!(b["questions"]["complexity"]["instructions"], "rate it");
    }

    #[test]
    fn task_family_question_only_when_asked() {
        let mut req = JevRequest {
            task: "t",
            routing_instruction: "rate it",
            agent: "worker",
            ask_task_family: false,
        };
        let b = build_payload("m", &req);
        assert!(b["questions"].get("task_family").is_none());
        assert_eq!(b["questions"].as_object().unwrap().len(), 1);
        req.ask_task_family = true;
        let b = build_payload("m", &req);
        assert!(b["questions"].get("task_family").is_some());
    }

    #[test]
    fn decider_task_is_unchanged_at_the_cap() {
        let t = "ệ".repeat(DECIDER_TASK_CHARS);
        assert!(matches!(decider_task(&t), Cow::Borrowed(_)));
        assert_eq!(decider_task(&t), t);
    }

    #[test]
    fn decider_task_just_over_the_cap_omits_one_char() {
        let t: String = (0..=DECIDER_TASK_CHARS)
            .map(|i| if i % 2 == 0 { 'ạ' } else { 'b' })
            .collect();
        assert_eq!(t.chars().count(), 8001);
        let out = decider_task(&t);
        assert!(matches!(out, Cow::Owned(_)));
        let chars: Vec<char> = t.chars().collect();
        let head: String = chars[..6000].iter().collect();
        let tail: String = chars[8001 - 2000..].iter().collect();
        assert_eq!(
            out,
            format!("{head}\n[... 1 characters omitted ...]\n{tail}")
        );
    }

    #[test]
    fn decider_task_keeps_head_and_tail_by_chars() {
        let t = format!(
            "{}{}{}",
            "Xin chào ".repeat(1000), // 9000 chars, multi-byte
            "ở",
            "Việt Nam!".repeat(100) // 900 chars
        );
        let total = t.chars().count();
        assert_eq!(total, 9901);
        let chars: Vec<char> = t.chars().collect();
        let head: String = chars[..6000].iter().collect();
        let tail: String = chars[total - 2000..].iter().collect();
        let expected = format!("{head}\n[... 1901 characters omitted ...]\n{tail}");
        assert_eq!(decider_task(&t), expected);
    }

    #[test]
    fn validate_parses_valid_task_family_and_gracefully_ignores_unknown_or_missing() {
        let mut ok = ok_body();
        // Missing task_family: validates with None
        let v = validate(&ok).unwrap();
        assert_eq!(v.task_family, None);
        assert!(v.task_family_probabilities.is_empty());

        // Valid task_family: parses TaskFamily and probabilities
        ok["answers"]["task_family"] = json!({
            "type": "choice",
            "choice": "code_review",
            "confidence": 0.88,
            "probabilities": {
                "code_review": 0.88,
                "debugging": 0.12
            }
        });
        let v2 = validate(&ok).unwrap();
        assert_eq!(v2.task_family, Some(TaskFamily::CodeReview));
        assert_eq!(v2.task_family_confidence, Some(0.88));
        assert_eq!(v2.task_family_probabilities.get("code_review"), Some(&0.88));

        // Unknown choice: falls back to None, does not fail complexity validation
        ok["answers"]["task_family"]["choice"] = json!("astrology");
        let v3 = validate(&ok).unwrap();
        assert_eq!(v3.task_family, None);

        // Malformed task_family: falls back to None, does not fail complexity validation
        ok["answers"]["task_family"] = json!({"type": "invalid"});
        let v4 = validate(&ok).unwrap();
        assert_eq!(v4.task_family, None);
    }

    #[test]
    fn endpoint_policy() {
        assert!(endpoint_allowed(
            "https://openrouter.ai/api/alpha/decisions"
        ));
        assert!(endpoint_allowed("http://127.0.0.1:9/x"));
        assert!(endpoint_allowed("http://localhost/x"));
        assert!(endpoint_allowed("http://[::1]:1/x"));
        assert!(!endpoint_allowed("http://openrouter.ai/x"));
        assert!(!endpoint_allowed("ftp://127.0.0.1/x"));
        assert!(!endpoint_allowed("not a url"));
    }

    #[test]
    fn dotenv_parsing() {
        let m = parse_dotenv(
            "# c\nA=1\nexport B=\"two words\"\nC='x' # note\n\nD=plain # tail\nbad line\n",
        );
        assert_eq!(m["A"], "1");
        assert_eq!(m["B"], "two words");
        assert_eq!(m["C"], "x");
        assert_eq!(m["D"], "plain");
        assert!(!m.contains_key("bad line"));
    }

    #[test]
    fn key_from_env_or_dotenv_file() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join(".env");
        std::fs::write(&f, "SO_TEST_KEY=from-file\n").unwrap();
        let cfg = Jev {
            key_env: "SO_TEST_KEY".into(),
            key_file: Some(f.to_string_lossy().into_owned()),
            ..Jev::default()
        };
        assert_eq!(resolve_key(&cfg, |_| None).as_deref(), Some("from-file"));
        assert_eq!(
            resolve_key(&cfg, |_| Some("from-env".into())).as_deref(),
            Some("from-env")
        );
        let none = Jev {
            key_file: None,
            ..cfg
        };
        assert_eq!(resolve_key(&none, |_| None), None);
        assert_eq!(resolve_key(&none, |_| Some("  ".into())), None);
    }
}
