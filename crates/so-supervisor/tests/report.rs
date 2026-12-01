#![allow(clippy::unwrap_used)]

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use common::{Env, init_msg, result_msg, script};
use serde_json::{Value, json};
use so_core::config::{Report as ReportConfig, ReportExtract};
use so_core::duration::HumanDuration;
use so_core::proto::{METHOD_GET_RUN, METHOD_SPAWN_AGENT, RunView, SpawnResult};
use so_core::{Checkpoint, EventType, ReportSource, ReportStatus, RunState};
use so_supervisor::SupervisorClient;
use so_supervisor::services::clairic::{DEFAULT_BASE_URL, extract_report, load_credentials};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

const TEST_ACCOUNT: &str = "acct-test-0000";
const TEST_TOKEN: &str = "cf-secret-token-never-leak-98765";

fn write_creds(env: &mut Env) {
    let key_path = env.dir.path().join("cloudflare.env");
    std::fs::write(
        &key_path,
        format!("CLOUDFLARE_ACCOUNT_ID={TEST_ACCOUNT}\nCLOUDFLARE_API_TOKEN={TEST_TOKEN}\n"),
    )
    .unwrap();
    env.config.report.key_file = key_path.display().to_string();
}

struct MockServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    last_request: Arc<Mutex<Option<(String, String)>>>,
}

async fn spawn_mock_clairic(status_code: u16, body: String, delay: Duration) -> MockServer {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let last_request = Arc::new(Mutex::new(None));
    let last_bg = Arc::clone(&last_request);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let body = body.clone();
            let last_bg = Arc::clone(&last_bg);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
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
                    let hdr = String::from_utf8_lossy(&buf[..end]).to_string();
                    let req_body =
                        String::from_utf8_lossy(&buf[end..buf.len().min(end + content_len)])
                            .to_string();
                    *last_bg.lock().await = Some((hdr, req_body));
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let reason = if status_code == 200 { "OK" } else { "Error" };
                let resp = format!(
                    "HTTP/1.1 {status_code} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    MockServer {
        base_url: format!("http://{addr}"),
        hits,
        last_request,
    }
}

fn fixture(name: &str) -> String {
    let path = format!(
        "{}/tests/fixtures/clairic/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path).unwrap()
}

async fn get_view(c: &SupervisorClient, run_id: &str) -> RunView {
    c.call(METHOD_GET_RUN, json!({"run": run_id, "verbose": true}))
        .await
        .unwrap()
}

fn report_event(env: &Env, run_id: &str) -> so_core::Event {
    env.store()
        .list_events_by_run(run_id, 1000)
        .unwrap()
        .into_iter()
        .find(|e| e.event_type == EventType::ReportExtracted)
        .expect("report_extracted event")
}

fn assert_token_absent(env: &Env, run_id: &str, view: &RunView) {
    let serialized = serde_json::to_string(view).unwrap();
    assert!(
        !serialized.contains(TEST_TOKEN),
        "API token leaked into run view: {serialized}"
    );
    let events = env.store().list_events_by_run(run_id, 1000).unwrap();
    let ev_json = serde_json::to_string(&events).unwrap();
    assert!(
        !ev_json.contains(TEST_TOKEN),
        "API token leaked into events: {ev_json}"
    );
}

#[tokio::test]
async fn child_json_report_wins_without_http() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let child_json = json!({
        "status": "done",
        "checkpoints": [{"id": "lint", "met": true, "evidence": "clippy ok"}],
        "blockers": [],
        "changed_files": ["src/lib.rs"],
        "tests": {"passed": 5, "failed": 0},
        "notes": "all done"
    });
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": format!("```json\n{child_json}\n```")}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.source, ReportSource::Child);
    assert_eq!(report.status, ReportStatus::Done);
    assert_eq!(report.changed_files, ["src/lib.rs"]);

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "child");
    assert!(ev.data["ms"].as_u64().is_some());
    assert!(ev.data.get("model").is_none());
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn clairic_extraction_success_stores_report_and_logs_cost() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Implemented the Clairic client. 14 passed, 0 failed."}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    params["checkpoints"] = json!([
        {"id": "lint", "text": "Pass clippy with zero warnings"},
        {"id": "tests", "text": "Pass all unit tests"}
    ]);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);

    let (hdr, body) = mock.last_request.lock().await.clone().unwrap();
    assert!(hdr.contains(&format!(
        "/accounts/{TEST_ACCOUNT}/ai/run/@cf/cloudflare/clairic"
    )));
    assert!(hdr.contains(&format!("Bearer {TEST_TOKEN}")));
    let req_json: Value = serde_json::from_str(&body).unwrap();
    assert!(req_json["fields"]["cp_0_met"].is_object());
    assert!(req_json["fields"]["cp_1_evidence"].is_object());

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.source, ReportSource::Clairic);
    assert_eq!(report.status, ReportStatus::Done);
    assert_eq!(report.checkpoints.len(), 2);
    assert_eq!(report.checkpoints[0].id, "lint");
    assert_eq!(
        report.tests.as_ref().map(|t| (t.passed, t.failed)),
        Some((14, 0))
    );

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "clairic");
    assert_eq!(ev.data["model"], "@cf/cloudflare/clairic");
    assert_eq!(ev.data["input_tokens"], 6303);
    assert!(ev.data["cost_usd"].as_f64().unwrap() > 0.0);
    assert!(ev.data["ms"].as_u64().is_some());
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn clairic_low_confidence_fails_open_to_unknown() {
    let mock = spawn_mock_clairic(200, fixture("low_confidence.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Maybe done?"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.status, ReportStatus::Unknown);
    assert_eq!(report.source, ReportSource::None);
    assert_eq!(view.result, Some(Value::String("Maybe done?".into())));

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "none");
    assert!(
        ev.data["error"]
            .as_str()
            .unwrap()
            .contains("low confidence")
    );
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn clairic_http_500_fails_open_to_unknown() {
    let mock = spawn_mock_clairic(500, fixture("error_500.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Finished task"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.status, ReportStatus::Unknown);
    assert_eq!(report.source, ReportSource::None);

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "none");
    assert_eq!(ev.data["error"], "HTTP 500");
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn clairic_timeout_fails_open_to_unknown() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::from_secs(3)).await;
    let mut env = Env::new();
    write_creds(&mut env);
    env.config.report.timeout = HumanDuration::from_secs(1);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Finished task"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.status, ReportStatus::Unknown);
    assert_eq!(report.source, ReportSource::None);

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "none");
    assert!(ev.data["error"].as_str().unwrap().contains("timeout"));
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn missing_key_file_fails_open_without_http() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let env = Env::new();
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Finished task"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.status, ReportStatus::Unknown);
    assert_eq!(report.source, ReportSource::None);

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "none");
    assert_eq!(ev.data["error"], "missing credentials");
    h.shutdown().await;
}

#[tokio::test]
async fn extract_off_fails_open_without_http() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    env.config.report.extract = ReportExtract::Off;
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Finished task"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Succeeded);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 0);

    let view = get_view(&c, &res.run_id).await;
    let report = view.report.as_ref().unwrap();
    assert_eq!(report.status, ReportStatus::Unknown);
    assert_eq!(report.source, ReportSource::None);

    let ev = report_event(&env, &res.run_id);
    assert_eq!(ev.data["source"], "none");
    assert_eq!(ev.data["error"], "extraction disabled");
    h.shutdown().await;
}

#[tokio::test]
async fn failed_run_extracts_from_error_text() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": json!({"type": "result", "subtype": "error", "is_error": true, "result": "compilation failed in main.rs"})}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    let res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(res.state, RunState::Failed);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);

    let (_hdr, body) = mock.last_request.lock().await.clone().unwrap();
    let req_json: Value = serde_json::from_str(&body).unwrap();
    assert!(
        req_json["state"]
            .as_str()
            .unwrap()
            .contains("compilation failed in main.rs")
    );

    let view = get_view(&c, &res.run_id).await;
    assert!(view.report.is_some());
    assert_token_absent(&env, &res.run_id, &view);
    h.shutdown().await;
}

#[tokio::test]
async fn pending_review_builds_report_and_gate_sets_blocked_on_check_failures() {
    let mock = spawn_mock_clairic(200, fixture("success.json"), Duration::ZERO).await;
    let mut env = Env::new();
    write_creds(&mut env);
    let steps = vec![
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "Done with work"}))}),
        json!({"stdout": result_msg(json!({"result": "Tried again"}))}),
    ];
    env.account("claude-acc1", 2, &script(&steps));
    let h = env.start().await;
    h.state().runs.set_clairic_base_url(&mock.base_url);
    let c = env.client(&h).await;

    // 1. Checks pass -> pending_review with clairic report
    let mut params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    params["wait"] = json!(true);
    params["review"] = json!(true);
    params["checks"] = json!(["cmd:true"]);
    let ok_res: SpawnResult = c.call(METHOD_SPAWN_AGENT, params).await.unwrap();
    assert_eq!(ok_res.state, RunState::PendingReview);
    let ok_view = get_view(&c, &ok_res.run_id).await;
    assert_eq!(
        ok_view.report.as_ref().unwrap().source,
        ReportSource::Clairic
    );

    // 2. Checks keep failing past check_attempts -> pending_review with gate blocked report
    let mut fail_params = serde_json::to_value(env.spawn_params("claude-acc1")).unwrap();
    fail_params["wait"] = json!(true);
    fail_params["review"] = json!(true);
    fail_params["checks"] = json!(["cmd:false"]);
    fail_params["check_attempts"] = json!(1);
    let fail_res: SpawnResult = c.call(METHOD_SPAWN_AGENT, fail_params).await.unwrap();
    assert_eq!(fail_res.state, RunState::PendingReview);
    let fail_view = get_view(&c, &fail_res.run_id).await;
    let gate_report = fail_view.report.as_ref().unwrap();
    assert_eq!(gate_report.source, ReportSource::Gate);
    assert_eq!(gate_report.status, ReportStatus::Blocked);
    assert_eq!(gate_report.blockers.len(), 1);
    assert!(gate_report.blockers[0].starts_with("cmd:false:"));

    let state_ev = env
        .store()
        .list_events_by_run(&fail_res.run_id, 1000)
        .unwrap()
        .into_iter()
        .rfind(|e| e.event_type == EventType::StateChanged && e.data["to"] == "pending_review")
        .expect("pending_review state_changed event");
    assert_eq!(
        state_ev.data["blocked"],
        serde_json::to_value(gate_report).unwrap()
    );

    h.shutdown().await;
}

#[tokio::test]
async fn live_clairic_contract() {
    let cfg = ReportConfig::default();
    if load_credentials(&cfg.key_file).is_none() {
        println!("skipped: no credentials");
        return;
    }
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let checkpoints = vec![
        Checkpoint {
            id: "lint".into(),
            text: "Pass clippy with zero warnings".into(),
        },
        Checkpoint {
            id: "tests".into(),
            text: "Pass all unit tests".into(),
        },
    ];
    let sample = "Implemented the Clairic client in crates/so-supervisor/src/services/clairic.rs. Ran cargo clippy (0 warnings) and cargo test: 14 passed, 0 failed. Opened PR https://github.com/org/repo/pull/42. Next: merge.";
    let res = extract_report(
        &http,
        &cfg,
        DEFAULT_BASE_URL,
        Some(&serde_json::to_string(sample).unwrap()),
        None,
        &checkpoints,
    )
    .await;

    assert_eq!(
        res.report.source,
        ReportSource::Clairic,
        "event: {}",
        res.event_data
    );
    assert_eq!(res.report.status, ReportStatus::Done);
    assert_eq!(res.report.checkpoints.len(), 2);
    println!(
        "live_clairic_contract: status={:?} input_tokens={} cost_usd={} ms={}",
        res.report.status,
        res.event_data["input_tokens"],
        res.event_data["cost_usd"],
        res.event_data["ms"]
    );
}

#[tokio::test]
async fn prose_result_controls_system_addendum() {
    let mut env = Env::new();
    env.config.report.extract = ReportExtract::Off;
    let reply = script(&[
        json!({"expect_stdin_contains": common::PROMPT}),
        json!({"stdout": init_msg()}),
        json!({"stdout": result_msg(json!({"result": "all good"}))}),
    ]);
    env.account("claude-acc1", 2, &reply);
    let h = env.start().await;
    let c = env.client(&h).await;

    let default_res = common::spawn(&c, env.spawn_params("claude-acc1")).await;
    let w1 = common::wait_for(&c, &default_res.run_id).await;
    assert_eq!(w1.finished, vec![default_res.run_id]);

    let mut prose_params = env.spawn_params("claude-acc1");
    prose_params.prose_result = true;
    let prose_res = common::spawn(&c, prose_params).await;
    let w2 = common::wait_for(&c, &prose_res.run_id).await;
    assert_eq!(w2.finished, vec![prose_res.run_id]);

    let log_text = std::fs::read_to_string(env.launch_log("claude-acc1")).unwrap();
    let argvs: Vec<Vec<String>> = log_text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| serde_json::from_value(v.get("argv")?.clone()).ok())
        .collect();
    assert_eq!(argvs.len(), 2, "expected 2 launches, got: {log_text}");

    let addendum = |argv: &[String]| -> String {
        let idx = argv
            .iter()
            .position(|a| a == "--append-system-prompt-file")
            .expect("--append-system-prompt-file flag");
        std::fs::read_to_string(&argv[idx + 1]).unwrap()
    };

    let first = addendum(&argvs[0]);
    assert!(
        first.contains("parsed by a program, not read by a person"),
        "default launch should have terse addendum: {first}"
    );
    assert!(
        !first.contains("Finish with a final result."),
        "default launch should not have prose line: {first}"
    );

    let second = addendum(&argvs[1]);
    assert!(
        second.contains("- Finish with a final result."),
        "prose_result=true launch should have prose line: {second}"
    );
    assert!(
        !second.contains("parsed by a program"),
        "prose_result=true launch should not have terse addendum: {second}"
    );

    h.shutdown().await;
}
