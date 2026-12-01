//! Clef decider client for Cloudflare Workers AI.

use std::time::{Duration, Instant};

use serde_json::Value;
use so_core::config::{Clef, ClefModel, Decider, JevModels, Policy};

use crate::decider::{
    Attempt, DeciderClient, DeciderDecision, DeciderFailure, DeciderRequest, EnvFn, Failed, Perm,
    add_usage, classify_failure, endpoint_allowed, read_dotenv,
};

const ACCOUNT_ID: &str = "CLOUDFLARE_ACCOUNT_ID";
const API_TOKEN: &str = "CLOUDFLARE_API_TOKEN";

pub struct Credentials {
    account_id: String,
    token: String,
}

impl Credentials {
    pub(crate) fn endpoint(&self, config: &Clef, model: &str) -> String {
        config
            .endpoint
            .replace("{model}", model)
            .replace("{account_id}", &self.account_id)
    }
}

/// Environment variables override the corresponding dotenv values independently.
pub fn resolve_credentials(config: &Clef, env: EnvFn) -> Option<Credentials> {
    let from_env = |name| {
        env(name)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let (account_id, token) = match (from_env(ACCOUNT_ID), from_env(API_TOKEN)) {
        (Some(account_id), Some(token)) => (account_id, token),
        (account_id, token) => {
            let mut file = read_dotenv(&config.key_file)?;
            let mut from_file = |name| file.remove(name).filter(|value| !value.trim().is_empty());
            (
                account_id.or_else(|| from_file(ACCOUNT_ID))?,
                token.or_else(|| from_file(API_TOKEN))?,
            )
        }
    };
    Some(Credentials { account_id, token })
}

pub(crate) async fn decide(
    http: &reqwest::Client,
    config: &Clef,
    models: &JevModels,
    policy: &Policy,
    credentials: &Credentials,
    request: &DeciderRequest<'_>,
    accept_below_gate: bool,
) -> Result<DeciderDecision, DeciderFailure> {
    let primary = &models.primary;
    let first = match attempt(http, config, primary, policy, credentials, request).await {
        Ok(decision) => return Ok(decision),
        Err(failure) => failure,
    };
    let can_escalate = matches!(first, Failed::Gated(..) | Failed::Model(_));
    let Some(model) = models.fallback.as_deref().filter(|_| can_escalate) else {
        if models.fallback.is_none()
            && accept_below_gate
            && let Failed::Gated(boxed) = first
        {
            let (mut failure, mut decision) = *boxed;
            gated_reason(&mut failure, primary, policy);
            decision.fallback_reason = Some(format!(
                "{}; accepted as final step (no Jev key)",
                failure.reason.trim_end_matches('.'),
            ));
            decision.below_gate = true;
            return Ok(decision);
        }
        return Err(describe_failure(first, primary, policy));
    };
    let first = describe_failure(first, primary, policy);
    let escalation = format!(
        "{}; escalated to {model}",
        first.reason.trim_end_matches('.')
    );
    match attempt(http, config, model, policy, credentials, request).await {
        Ok(mut decision) => {
            add_usage(&mut decision.usage, &first.usage);
            decision.fallback_reason = Some(escalation);
            Ok(decision)
        }
        Err(Failed::Gated(boxed)) if accept_below_gate => {
            let (mut failure, mut decision) = *boxed;
            gated_reason(&mut failure, model, policy);
            add_usage(&mut decision.usage, &first.usage);
            decision.fallback_reason = Some(format!(
                "{escalation}; {}; accepted as final step (no Jev key)",
                failure.reason.trim_end_matches('.'),
            ));
            decision.below_gate = true;
            Ok(decision)
        }
        Err(failure) => {
            let mut failure = describe_failure(failure, model, policy);
            add_usage(&mut failure.usage, &first.usage);
            failure.reason = format!("{escalation}; {}", failure.reason);
            Err(failure)
        }
    }
}

async fn attempt(
    http: &reqwest::Client,
    config: &Clef,
    model: &str,
    policy: &Policy,
    credentials: &Credentials,
    request: &DeciderRequest<'_>,
) -> Result<DeciderDecision, Failed> {
    let endpoint = credentials.endpoint(config, model);
    if !endpoint_allowed(&endpoint) {
        return Err(Failed::Final(DeciderFailure::new(
            "Clef endpoint must use https (http is allowed only for loopback)",
        )));
    }
    let client = DeciderClient {
        backend: Decider::Clef,
        http,
        endpoint: &endpoint,
        key: &credentials.token,
        policy,
        input_price_per_million: Some(if model == ClefModel::Clef.as_str() {
            0.24
        } else {
            0.038
        }),
    };
    client
        .decide_model(
            model,
            request,
            Instant::now() + config.timeout.as_duration(),
        )
        .await
}

fn gated_reason(failure: &mut DeciderFailure, model: &str, policy: &Policy) {
    if let Some(confidence) = failure.confidence {
        failure.reason = format!(
            "{model} confidence {confidence:.2} below {:.2}",
            policy.min_confidence
        );
    }
}

fn describe_failure(failure: Failed, model: &str, policy: &Policy) -> DeciderFailure {
    let mut failure = match failure {
        Failed::Gated(boxed) => {
            let mut failure = boxed.0;
            gated_reason(&mut failure, model, policy);
            return failure;
        }
        Failed::Model(mut failure) => {
            failure.unreachable = true;
            failure.reason = format!("decider unreachable: {model}: {}", failure.reason);
            return failure;
        }
        Failed::Unusable(mut failure) => {
            failure.unreachable = true;
            failure
        }
        Failed::Final(failure) => failure,
    };
    failure.reason = if failure.unreachable {
        format!(
            "decider unreachable: Clef model `{model}`: {}. Check CLOUDFLARE_ACCOUNT_ID, CLOUDFLARE_API_TOKEN, router.clef.key_file and the network.",
            failure.reason,
        )
    } else {
        format!("{model}: {}", failure.reason)
    };
    failure
}

/// Workers AI wraps the decision payload. Compatible endpoints may return it directly.
/// Use only numeric error codes in diagnostics because provider messages can contain request data.
pub(crate) fn unwrap_response(mut data: Value, wait: Duration) -> Attempt {
    match data.get("success") {
        Some(Value::Bool(true)) => {
            if let Some(result) = data.get_mut("result").filter(|value| value.is_object()) {
                return Attempt::Done(result.take());
            }
        }
        Some(Value::Bool(false)) => {
            let code = data
                .get("errors")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|error| error.get("code").and_then(Value::as_u64))
                // A refused key is permanent even when the envelope also has another error.
                .min_by_key(|&code| !matches!(workers_ai_status(code), 401 | 403));
            return match code {
                Some(code) => classify_failure(
                    Decider::Clef,
                    workers_ai_status(code),
                    &format!("Cloudflare error {code}"),
                    wait,
                ),
                None => Attempt::Permanent(
                    "Clef request failed (Cloudflare reported failure)".into(),
                    Perm::Other,
                ),
            };
        }
        None if data.get("result").is_none()
            && data.get("answers").is_some_and(Value::is_object) =>
        {
            return Attempt::Done(data);
        }
        _ => {}
    }
    Attempt::Permanent("Clef returned an invalid response".into(), Perm::Other)
}

fn workers_ai_status(code: u64) -> u16 {
    match code {
        10000 => 401,
        3023 | 3041 | 5016 | 5018 | 5035 => 403,
        3003 | 3039 | 5004 | 5007 => 400,
        3042 => 404,
        3007 | 3008 => 408,
        3036 | 3040 => 429,
        400..=599 => code as u16,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_can_mix_environment_and_dotenv() {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("cloudflare.env");
        std::fs::write(
            &key,
            "CLOUDFLARE_ACCOUNT_ID=file-account\nexport CLOUDFLARE_API_TOKEN='file-token'\n",
        )
        .unwrap();
        let config = Clef {
            key_file: key.to_string_lossy().into_owned(),
            ..Clef::default()
        };
        let credentials = resolve_credentials(&config, |name| {
            (name == ACCOUNT_ID).then(|| " env-account ".into())
        })
        .unwrap();
        assert_eq!(credentials.account_id, "env-account");
        assert!(credentials.token == "file-token");
        let credentials = resolve_credentials(&config, |name| {
            (name == API_TOKEN).then(|| "env-token".into())
        })
        .unwrap();
        assert_eq!(credentials.account_id, "file-account");
        assert!(credentials.token == "env-token");
    }

    #[test]
    fn response_envelope_distinguishes_success_retry_auth_and_invalid_data() {
        let wait = Duration::from_secs(2);
        let result = json!({"answers": {}});
        assert!(matches!(
            unwrap_response(json!({"success": true, "result": result}), wait),
            Attempt::Done(value) if value == result
        ));
        let error = |code| {
            json!({
                "success": false,
                "errors": [{"code": code, "message": "opaque-service-message"}],
            })
        };
        assert!(matches!(
            unwrap_response(error(3040), wait),
            Attempt::Transient(reason, delay) if reason.contains("3040") && delay == wait
        ));
        for code in [401, 403, 10000, 5035] {
            assert!(matches!(
                unwrap_response(error(code), wait),
                Attempt::Permanent(reason, Perm::Auth)
                    if reason.contains(&code.to_string()) && !reason.contains("opaque-service-message")
            ));
        }
        assert!(matches!(
            unwrap_response(error(5007), wait),
            Attempt::Permanent(_, Perm::Model)
        ));
        for invalid in [
            json!({"success": true}),
            json!({"result": result}),
            error(9999),
        ] {
            assert!(matches!(
                unwrap_response(invalid, wait),
                Attempt::Permanent(_, Perm::Other)
            ));
        }
    }

    #[test]
    fn compatible_clef_endpoints_can_return_an_unwrapped_decision() {
        let body = json!({
            "model": "clef-flash",
            "answers": {"complexity": {"type": "score", "score": 1.0}},
            "usage": {"input_tokens": 189, "output_tokens": 0}
        });
        assert!(matches!(
            unwrap_response(body.clone(), Duration::ZERO),
            Attempt::Done(value) if value == body
        ));
    }
}
