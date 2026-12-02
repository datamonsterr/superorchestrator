#![allow(clippy::unwrap_used)]
//! Contract tests: the router driven with `oneshot` against a real in-process supervisor
//! (temp dirs, real store). No sockets are opened except the supervisor's own.

use std::path::PathBuf;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use chrono::{Duration as Chrono, Utc};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use so_accounts::HostEnv;
use so_core::proto::RouteResult;
use so_core::{
    Config, Event, EventType, Harness, Isolation, Paths, Platform, RunState, SessionKind, new_id,
};
use so_store::{LedgerEntry, RunRow, SessionRow};
use so_supervisor::{Supervisor, SupervisorHandle, SupervisorOptions, default_handlers};
use so_web::{WebOptions, router};
use tempfile::TempDir;
use tower::ServiceExt;

const TEST_TOKEN: &str = "fixture-token";
const SECRET: &str = "sk-abcdef1234567890";

struct Fx {
    dir: TempDir,
    handle: SupervisorHandle,
    app: Router,
    session: String,
    run: String,
}

fn run_row(session: &str, state: RunState) -> RunRow {
    RunRow {
        id: new_id(),
        session_id: session.into(),
        parent_run_id: None,
        depth: 0,
        name: Some("refactor".into()),
        agent: None,
        choice_id: None,
        harness: Harness::Claude,
        account: Some("claude-acc1".into()),
        model: Some("m".into()),
        effort: None,
        cwd: Some("/tmp".into()),
        worktree_path: None,
        branch: None,
        native_session_id: Some("native-1".into()),
        state,
        review: false,
        output_schema: None,
        result_json: Some(format!("{{\"note\":\"{SECRET}\"}}")),
        checkpoints_json: None,
        report_json: None,
        error_kind: None,
        prompt: Some("do it".into()),
        isolation: Isolation::None,
        max_turns: None,
        worktree_base: None,
        worktree_repo: None,
        timeout_ms: None,
        created_at: Utc::now(),
        started_at: None,
        finished_at: None,
    }
}

fn event(session: &str, run: Option<&str>, t: EventType, data: Value, age_s: i64) -> Event {
    Event {
        id: new_id(),
        session_id: session.into(),
        run_id: run.map(Into::into),
        ts: Utc::now() - Chrono::seconds(age_s),
        event_type: t,
        data,
    }
}

async fn fx_with(token: Option<&str>) -> Fx {
    fx_cfg(token, Config::default()).await
}

async fn fx_cfg(token: Option<&str>, config: Config) -> Fx {
    let dir = tempfile::Builder::new()
        .prefix("sow-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = dir.path().join("cfg");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let paths = Paths::from_dir(cfg);
    let host = HostEnv {
        home: home.clone(),
        path_var: Some(home.join("bin").to_string_lossy().into_owned()),
        platform: Platform::Linux,
    };
    let opts = SupervisorOptions::new(paths.clone(), config, dir.path().join("run/s.sock"))
        .with_host(host)
        .with_setup(default_handlers);
    let handle = Supervisor::start(opts).await.unwrap();
    let state = handle.state().clone();

    let store = state.store.clone();
    let session = new_id();
    store
        .insert_session(&SessionRow {
            id: session.clone(),
            kind: SessionKind::Orchestrator,
            client: "claude-code".into(),
            cwd: Some("/work/project".into()),
            account: None,
            pid: None,
            started_at: Utc::now() - Chrono::seconds(100),
            ended_at: None,
            status: "active".into(),
        })
        .unwrap();
    let run = run_row(&session, RunState::Running);
    store.insert_run(&run).unwrap();
    for (i, d) in [
        json!({"text": format!("leaked {SECRET}")}),
        json!({"text": "two"}),
        json!({"text": "three"}),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .append_event(&event(
                &session,
                Some(&run.id),
                EventType::AssistantMessage,
                d,
                50 - i as i64,
            ))
            .unwrap();
    }
    let route = RouteResult {
        choice_id: "c1".into(),
        harness: Harness::Claude,
        account: "claude-acc1".into(),
        model: "m".into(),
        effort: None,
        source: so_core::proto::RouteSource::Heuristic,
        rationale: "because".into(),
        confidence: None,
        probabilities: Default::default(),
        complexity: None,
        level: None,
        task_family: None,
        task_family_probabilities: Default::default(),
        usage: Default::default(),
        alternatives: vec![],
        config_fingerprint: "f".into(),
        decider_model: None,
        decider_models: None,
        ranked_accounts: Default::default(),
        decider_cached: false,
    };
    store
        .append_event(&event(
            &session,
            Some(&run.id),
            EventType::RouteDecision,
            json!({"result": route}),
            10,
        ))
        .unwrap();
    store
        .insert_ledger(&LedgerEntry {
            account: "claude-acc1".into(),
            pool: "default".into(),
            run_id: Some(run.id.clone()),
            ts: Utc::now(),
            input_tokens: 10,
            output_tokens: 5,
            cost: 0.25,
        })
        .unwrap();
    let rd = paths.run_dir(&run.id);
    std::fs::create_dir_all(&rd).unwrap();
    let t = |e: Value| {
        format!(
            "{}\n",
            json!({"ts": "2026-01-01T00:00:00Z", "dir": "in", "channel": "stdout", "raw": format!("{{\"k\":\"{SECRET}\"}}"), "event": e})
        )
    };
    std::fs::write(
        rd.join("transcript.jsonl"),
        [
            t(json!({"type": "assistant_message", "text": format!("hi {SECRET}")})),
            t(json!({"type": "tool_call_finished", "name": "bash", "ok": true})),
        ]
        .concat(),
    )
    .unwrap();

    let app = router(
        state,
        WebOptions {
            token: token.map(Into::into),
            ..WebOptions::default()
        },
    )
    .unwrap();
    Fx {
        session,
        run: run.id,
        dir,
        handle,
        app,
    }
}

async fn fx() -> Fx {
    fx_with(Some(TEST_TOKEN)).await
}

fn request(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut request = anonymous_request(method, uri, body);
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {TEST_TOKEN}").parse().unwrap(),
    );
    request
}

fn anonymous_request(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "localhost:7878");
    let body = match body {
        Some(v) => {
            b = b.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    b.body(body).unwrap()
}

async fn send(app: &Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let (parts, body) = res.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    let v = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
    (parts.status, parts.headers, v)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    let (s, _, v) = send(app, request("GET", uri, None)).await;
    (s, v)
}

async fn post(app: &Router, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (s, _, v) = send(app, request("POST", uri, body)).await;
    (s, v)
}

impl Fx {
    fn path(&self, p: &str) -> PathBuf {
        self.dir.path().join(p)
    }
}

// ------------------------------------------------------------------ read endpoints

#[tokio::test]
async fn system_endpoints_have_the_documented_shape() {
    let f = fx().await;
    let (s, v) = get(&f.app, "/api/v1/status").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["pid"].is_u64() && v["caps"]["global"].is_u64() && v["version"].is_string());

    let (s, v) = get(&f.app, "/api/v1/dashboard").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["live_runs"].as_array().unwrap().len(), 1);
    assert!(v["daily"].as_array().unwrap().len() == 1);
    assert!(v["accounts"].is_array() && v["escalations"].is_array());

    let (s, v) = get(&f.app, "/api/v1/usage/daily?days=7").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v[0]["by_account"]["claude-acc1"], 0.25);
    assert_eq!(v[0]["input_tokens"], 10);

    let (s, v) = get(&f.app, "/api/v1/doctor").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["checks"].is_array() && v["ok"].is_boolean());

    let (s, v) = get(&f.app, "/api/v1/harnesses").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["accounts"].is_array());
    let choices = v["choices"].as_array().expect("choices is an array");
    assert!(
        choices
            .iter()
            .all(|c| c.as_str().is_some_and(|r| r.contains('/'))),
        "choices are model ref strings: {choices:?}"
    );
}

#[tokio::test]
async fn sessions_list_filters_and_pages_with_a_cursor() {
    let f = fx().await;
    let store = f.handle.state().store.clone();
    for i in 0..3 {
        store
            .insert_session(&SessionRow {
                id: new_id(),
                kind: SessionKind::Interactive,
                client: format!("codex-{i}"),
                cwd: None,
                account: None,
                pid: None,
                started_at: Utc::now() - Chrono::seconds(10 + i),
                ended_at: Some(Utc::now()),
                status: "done".into(),
            })
            .unwrap();
    }
    let (s, v) = get(&f.app, "/api/v1/sessions?limit=2").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    let cursor = v["next_cursor"].as_str().unwrap().to_string();
    let (_, v2) = get(&f.app, &format!("/api/v1/sessions?limit=2&cursor={cursor}")).await;
    let items = v2["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(v2["next_cursor"].is_null());
    let first: Vec<_> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].clone())
        .collect();
    assert!(items.iter().all(|i| !first.contains(&i["id"])));

    let (_, v) = get(&f.app, "/api/v1/sessions?status=active").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["run_count"], 1);
    let (_, v) = get(&f.app, "/api/v1/sessions?q=refactor").await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    let (_, v) = get(&f.app, "/api/v1/sessions?q=nomatch").await;
    assert!(v["items"].as_array().unwrap().is_empty());
    let (s, v) = get(&f.app, "/api/v1/sessions?status=bogus").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(v["error"]["code"], -32602);
    let (s, _) = get(&f.app, "/api/v1/sessions?limit=999999").await;
    assert_eq!(s, StatusCode::OK, "limit is clamped, not rejected");
    let (s, _) = get(&f.app, "/api/v1/sessions?cursor=zz").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn session_detail_and_event_paging() {
    let f = fx().await;
    let (s, v) = get(&f.app, &format!("/api/v1/sessions/{}", f.session)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["id"], f.session.as_str());
    assert_eq!(v["runs"][0]["run_id"], f.run.as_str());
    let (s, v) = get(&f.app, "/api/v1/sessions/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["error"]["code"], -32003);

    let uri = format!("/api/v1/sessions/{}/events?limit=3", f.session);
    let (_, p1) = get(&f.app, &uri).await;
    assert_eq!(p1["items"].as_array().unwrap().len(), 3);
    let cur = p1["next_cursor"].as_str().unwrap();
    let (_, p2) = get(&f.app, &format!("{uri}&after={cur}")).await;
    assert_eq!(p2["items"].as_array().unwrap().len(), 1);
    assert!(p2["next_cursor"].is_null());
    assert_eq!(p2["items"][0]["type"], "route_decision");
    let ids: Vec<_> = p1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(p2["items"].as_array().unwrap())
        .map(|e| e["id"].clone())
        .collect();
    assert_eq!(ids.len(), 4);

    let (_, v) = get(
        &f.app,
        &format!("/api/v1/runs/{}/events?type=route_decision", f.run),
    )
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    let (s, _) = get(&f.app, &format!("/api/v1/runs/{}/events?type=bogus", f.run)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn run_view_public_has_no_join_fields_and_no_secrets() {
    let f = fx().await;
    let (s, v) = get(&f.app, &format!("/api/v1/runs/{}", f.run)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["session_id"], f.session.as_str());
    let text = v.to_string();
    for k in ["join_command", "join_cwd", "join_env"] {
        assert!(!text.contains(k), "{k} leaked");
    }
    assert!(
        !text.contains(SECRET),
        "a secret reached the response: {text}"
    );
    // The id prefix resolves too.
    let (s, _) = get(&f.app, &format!("/api/v1/runs/{}", &f.run[..12])).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = get(&f.app, "/api/v1/runs/zzzz").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, d) = get(&f.app, &format!("/api/v1/sessions/{}", f.session)).await;
    assert!(!d.to_string().contains(SECRET));
    let (_, d) = get(&f.app, &format!("/api/v1/sessions/{}/events", f.session)).await;
    assert!(!d.to_string().contains(SECRET));
}

#[tokio::test]
async fn run_view_public_returns_stored_report_and_checkpoints() {
    let f = fx().await;
    let mut row = run_row(&f.session, RunState::Succeeded);
    let checkpoints = vec![so_core::report::Checkpoint {
        id: "cp1".into(),
        text: "Tests pass".into(),
    }];
    let report = so_core::report::RunReport {
        status: so_core::report::ReportStatus::Done,
        checkpoints: vec![so_core::report::CheckpointResult {
            id: "cp1".into(),
            met: true,
            evidence: "cargo test ok".into(),
        }],
        blockers: vec![],
        pr_url: None,
        tests: Some(so_core::report::TestCounts {
            passed: 5,
            failed: 0,
        }),
        changed_files: vec!["src/lib.rs".into()],
        next: None,
        notes: None,
        source: so_core::report::ReportSource::Child,
    };
    row.checkpoints_json = Some(serde_json::to_string(&checkpoints).unwrap());
    row.report_json = Some(serde_json::to_string(&report).unwrap());
    f.handle.state().store.insert_run(&row).unwrap();

    let (s, v) = get(&f.app, &format!("/api/v1/runs/{}", row.id)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["checkpoints"][0]["id"], "cp1");
    assert_eq!(v["checkpoints"][0]["text"], "Tests pass");
    assert_eq!(v["report"]["status"], "done");
    assert_eq!(v["report"]["source"], "child");
    assert_eq!(v["report"]["tests"]["passed"], 5);
    assert!(v["report"]["pr_url"].is_null());

    let (s, list) = get(&f.app, "/api/v1/runs").await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let item = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["run_id"] == row.id.as_str())
        .expect("run present in /api/v1/runs");
    assert_eq!(item["report"]["status"], "done");
    assert_eq!(item["checkpoints"][0]["id"], "cp1");
}

#[tokio::test]
async fn join_returns_masked_argv_and_audits() {
    let f = fx().await;
    let (s, v) = post(&f.app, &format!("/api/v1/runs/{}/join", f.run), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(v["argv"].is_array() && v["cwd"].is_string() && v["env_names"].is_array());
    assert!(v.get("env").is_none());
    let (_, ev) = get(
        &f.app,
        &format!("/api/v1/runs/{}/events?type=join_command_issued", f.run),
    )
    .await;
    assert_eq!(ev["items"].as_array().unwrap().len(), 1);
    let (s, _) = post(&f.app, "/api/v1/runs/zzzz/join", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn transcript_serves_normalised_redacted_lines_only() {
    let f = fx().await;
    let uri = format!("/api/v1/runs/{}/transcript", f.run);
    let (s, v) = get(&f.app, &uri).await;
    assert_eq!(s, StatusCode::OK);
    let lines = v["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["role"], "assistant");
    assert_eq!(lines[0]["text"], "hi [REDACTED]");
    assert_eq!(lines[1]["tool"]["name"], "bash");
    assert!(!v.to_string().contains("sk-"));
    assert!(!v.to_string().contains("raw"));
    let next = lines[1]["offset"].as_u64().unwrap();
    let (_, v2) = get(&f.app, &format!("{uri}?offset={next}&limit=1")).await;
    assert_eq!(v2["lines"].as_array().unwrap().len(), 1);
    assert_eq!(v2["lines"][0]["offset"], next);
    let end = v2["next_offset"].as_u64().unwrap();
    let (_, v3) = get(&f.app, &format!("{uri}?offset={end}")).await;
    assert!(v3["lines"].as_array().unwrap().is_empty());
    assert_eq!(v3["total_bytes"], v3["next_offset"]);
}

#[tokio::test]
async fn route_decision_and_route_log() {
    let f = fx().await;
    let (s, v) = get(&f.app, &format!("/api/v1/runs/{}/route", f.run)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["choice_id"], "c1");
    let (s, v) = get(&f.app, "/api/v1/routing/records").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["items"][0]["prompt_excerpt"], "do it");
    assert_eq!(v["items"][0]["result"]["account"], "claude-acc1");
    let other = run_row(&f.session, RunState::Running);
    f.handle.state().store.insert_run(&other).unwrap();
    let (s, _) = get(&f.app, &format!("/api/v1/runs/{}/route", other.id)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn route_log_uses_redacted_truncated_run_prompt() {
    let f = fx().await;
    let mut run = run_row(&f.session, RunState::Running);
    run.prompt = Some(format!("  hello\n{SECRET} {}", "é".repeat(180)));
    f.handle.state().store.insert_run(&run).unwrap();
    let query = so_store::EventQuery {
        event_type: Some(EventType::RouteDecision),
        limit: 10,
        ..Default::default()
    };
    let mut route = f
        .handle
        .state()
        .store
        .query_events(&query)
        .unwrap()
        .remove(0);
    route.id = new_id();
    route.run_id = Some(run.id);
    route.ts = Utc::now();
    f.handle.state().store.append_event(&route).unwrap();
    let (status, body) = get(&f.app, "/api/v1/routing/records").await;
    assert_eq!(status, StatusCode::OK);
    let excerpt = body["items"][0]["prompt_excerpt"].as_str().unwrap();
    assert_eq!(excerpt, format!("hello [REDACTED] {}…", "é".repeat(142)));
    assert_eq!(excerpt.chars().count(), 160);
}

#[tokio::test]
async fn route_log_falls_back_when_run_prompt_is_unavailable() {
    let f = fx().await;
    let store = &f.handle.state().store;
    let mut run = run_row(&f.session, RunState::Running);
    run.prompt = None;
    store.insert_run(&run).unwrap();
    let query = so_store::EventQuery {
        event_type: Some(EventType::RouteDecision),
        limit: 10,
        ..Default::default()
    };
    let mut route = store.query_events(&query).unwrap().remove(0);
    route.data["prompt_excerpt"] = json!(format!("fallback {SECRET}"));
    route.ts = Utc::now();
    route.id = new_id();
    route.run_id = Some(run.id);
    store.append_event(&route).unwrap();
    route.id = new_id();
    route.run_id = None;
    store.append_event(&route).unwrap();
    let (status, body) = get(&f.app, "/api/v1/routing/records").await;
    assert_eq!(status, StatusCode::OK);
    let items = body["items"].as_array().unwrap();
    let fallbacks: Vec<_> = items
        .iter()
        .filter(|item| item["prompt_excerpt"] == "fallback [REDACTED]")
        .collect();
    assert_eq!(fallbacks.len(), 2);
}

#[tokio::test]
async fn cancel_a_queued_run() {
    let f = fx().await;
    let queued = run_row(&f.session, RunState::Queued);
    f.handle.state().store.insert_run(&queued).unwrap();
    let (s, v) = post(&f.app, &format!("/api/v1/runs/{}/cancel", queued.id), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({"ok": true}));
    let (_, r) = get(&f.app, &format!("/api/v1/runs/{}", queued.id)).await;
    assert_eq!(r["state"], "cancelled");
    let (s, _) = post(&f.app, "/api/v1/runs/zzzz/cancel", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn unknown_api_routes_are_json_404s() {
    let f = fx().await;
    let (s, v) = get(&f.app, "/api/v1/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["error"]["code"], "not_found");
}

// --------------------------------------------------------------------- accounts

#[tokio::test]
async fn reserved_account_is_marked_in_accounts_api() {
    let mut config = Config::default();
    config.orchestrator.reserved_accounts = vec!["codex-acc1".into()];
    let f = fx_cfg(Some(TEST_TOKEN), config).await;
    let (status, created) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["reserved"], true);
    let (_, list) = get(&f.app, "/api/v1/accounts").await;
    assert_eq!(list[0]["reserved"], true);
}

#[tokio::test]
async fn unreserved_account_omits_reserved_in_accounts_api() {
    let f = fx_cfg(Some(TEST_TOKEN), Config::default()).await;
    let (status, created) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc2"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(created.get("reserved").is_none());
    let (_, list) = get(&f.app, "/api/v1/accounts").await;
    assert!(list[0].get("reserved").is_none());
}

#[tokio::test]
async fn reserved_accounts_config_round_trips() {
    let f = fx().await;
    let (status, value) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"orchestrator": {"reserved_accounts": ["codex-acc1", "agy-acc1"]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let (_, value) = get(&f.app, "/api/v1/config").await;
    assert_eq!(
        value["config"]["orchestrator"]["reserved_accounts"],
        json!(["codex-acc1", "agy-acc1"])
    );
    let (status, value) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"orchestrator": {"reserved_accounts": []}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["config"]["orchestrator"]["reserved_accounts"],
        json!([])
    );
}

#[tokio::test]
async fn account_lifecycle() {
    let f = fx().await;
    let (s, v) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["name"], "codex-acc1");
    assert_eq!(v["signed_in"], "signed_out");
    assert_eq!(v["priority"], 0);
    assert_eq!(v["pools"], json!(["default"]));
    assert_eq!(v["flags"], json!([]));
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "Bad Name"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "nope", "name": "x1"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (_, list) = get(&f.app, "/api/v1/accounts").await;
    assert_eq!(list.as_array().unwrap().len(), 1);

    let (s, v) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/accounts/codex-acc1",
        json!({"cap": 3, "priority": 2, "enabled": false}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        (
            v["cap"].clone(),
            v["priority"].clone(),
            v["enabled"].clone()
        ),
        (json!(3), json!(2), json!(false))
    );
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/accounts/codex-acc1",
        json!({"cap": 0}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/accounts/missing",
        json!({"cap": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, v) = post(
        &f.app,
        "/api/v1/accounts/codex-acc1/flag",
        Some(json!({"hours": 2, "reason": "quota"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["flags"][0]["pool"], "default");
    assert_eq!(v["flags"][0]["reason"], "quota");
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts/codex-acc1/flag",
        Some(json!({"pool": "zzz", "hours": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(&f.app, "/api/v1/accounts/codex-acc1/flag", Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, v) = post(
        &f.app,
        "/api/v1/accounts/codex-acc1/flag",
        Some(json!({"clear": true})),
    )
    .await;
    assert_eq!(v["flags"], json!([]));

    let (s, v) = post(&f.app, "/api/v1/accounts/codex-acc1/login", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["mode"], "manual");
    assert!(v["command"].as_str().unwrap().contains("login"));
    let (s, v) = get(&f.app, "/api/v1/accounts/codex-acc1/login").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (v["state"].clone(), v["signed_in"].clone()),
        (json!("pending"), json!("signed_out"))
    );
    let (s, _) = get(&f.app, "/api/v1/accounts/missing/login").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let (s, v) = get(&f.app, "/api/v1/accounts/scan").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v.is_array());

    let (s, v) = send_json_empty(&f.app, "DELETE", "/api/v1/accounts/codex-acc1").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, _) = send_json_empty(&f.app, "DELETE", "/api/v1/accounts/codex-acc1").await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let home = f.path("home/.codex-import");
    std::fs::create_dir_all(&home).unwrap();
    let (s, v) = post(
        &f.app,
        "/api/v1/accounts/import",
        Some(json!({"name": "codex-imp", "harness": "codex", "home": home.to_string_lossy()})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts/import",
        Some(json!({"name": "codex-imp2", "harness": "codex", "home": "/nonexistent/x"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

async fn send_json(app: &Router, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let (s, _, v) = send(app, request(method, uri, Some(body))).await;
    (s, v)
}

async fn send_json_empty(app: &Router, method: &str, uri: &str) -> (StatusCode, Value) {
    let (s, _, v) = send(app, request(method, uri, None)).await;
    (s, v)
}

// ------------------------------------------------------------------ config etc.

#[tokio::test]
async fn levels_config_and_worktrees() {
    let f = fx().await;
    let (s, v) = get(&f.app, "/api/v1/levels").await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["routing_instruction"].is_string());
    let names: Vec<&str> = v["levels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["low", "mid", "high"], "the default levels: {v}");
    assert_eq!(v["levels"][0]["tier"], "fast");

    let body = json!({
        "levels": [
            {"name": "easy", "min": 0, "max": 49, "models": ["codex/gpt-6.1-sol/low", "opencode/opencode/muse-spark-1.3"]},
            {"name": "hard", "min": 50, "max": 100, "tier": "high"},
        ],
        "routing_instruction": "be cheap",
    });
    let config_toml = f.path("cfg/config.toml");
    let (s, v) = send_json(&f.app, "PUT", "/api/v1/levels", body.clone()).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["levels"], body["levels"]);
    assert_eq!(v["routing_instruction"], "be cheap");
    assert_eq!(v["restart_required"], true);
    let text = std::fs::read_to_string(&config_toml).unwrap();
    assert!(
        text.contains(r#"models = ["codex/gpt-6.1-sol/low", "opencode/opencode/muse-spark-1.3"]"#),
        "{text}"
    );
    let (_, v) = get(&f.app, "/api/v1/levels").await;
    assert_eq!(v["levels"], body["levels"]);

    let before = std::fs::read_to_string(&config_toml).unwrap();
    let overlap = json!({
        "levels": [
            {"name": "a", "min": 0, "max": 60, "tier": "fast"},
            {"name": "b", "min": 50, "max": 100, "tier": "high"},
        ],
        "routing_instruction": "x",
    });
    let (s, v) = send_json(&f.app, "PUT", "/api/v1/levels", overlap).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("overlaps") && message.contains("`b`"),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(&config_toml).unwrap(), before);
    let empty = json!({"levels": [], "routing_instruction": "x"});
    let (s, v) = send_json(&f.app, "PUT", "/api/v1/levels", empty).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("at least one level"),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(&config_toml).unwrap(), before);
    let bad_ref = json!({
        "levels": [{"name": "a", "min": 0, "max": 100, "models": ["agy/claude-sonnet-4-6/high"]}],
        "routing_instruction": "x",
    });
    let (s, v) = send_json(&f.app, "PUT", "/api/v1/levels", bad_ref).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let message = v["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("agy/claude-sonnet-4-6/high") || message.contains("effort"),
        "{v}"
    );
    assert_eq!(std::fs::read_to_string(&config_toml).unwrap(), before);

    let (s, v) = get(&f.app, "/api/v1/config").await;
    assert_eq!(s, StatusCode::OK);
    // Mirrors the server's mapping in `api/system.rs` (`Platform::current`).
    let platform = if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    assert_eq!(v["platform"], platform);
    assert!(v["config"]["ui"].get("token").is_none() || v["config"]["ui"]["token"].is_null());
    assert_eq!(v["ui_token"]["source"], "unset");
    let (s, v) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"limits": {"global_cap": 4}, "runs": {"stall_ms": 1000}}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["config"]["limits"]["global_cap"], 4);
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"limits": {"nope": 1}}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"ui": {"token": "x"}}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/config",
        json!({"limits": {"global_cap": 0}}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    let (s, v) = get(&f.app, "/api/v1/worktrees").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!([]));
    let (s, v) = post(
        &f.app,
        "/api/v1/worktrees/prune",
        Some(json!({"dry_run": true})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"removed": [], "skipped": []}));
    let (s, _) = post(&f.app, "/api/v1/worktrees/prune", None).await;
    assert_eq!(s, StatusCode::OK);
    // Confirmed ids that are no longer prunable are skipped, not an error, and nothing else goes.
    let (s, v) = post(
        &f.app,
        "/api/v1/worktrees/prune",
        Some(json!({"ids": ["gone-1", "gone-2"]})),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"removed": [], "skipped": ["gone-1", "gone-2"]}));
}

// --------------------------------------------------------------------- security

fn browser_login_url(server: &so_web::WebServer) -> String {
    server.login_url().unwrap()
}

async fn exchange_login_code(server: &so_web::WebServer, code: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let body = json!({"token": code}).to_string();
    let mut socket = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
    socket.write_all(format!("POST /api/v1/token HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", server.addr(), body.len()).as_bytes()).await.unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).await.unwrap();
    response
}

async fn code_server(f: &Fx) -> so_web::WebServer {
    so_web::start(
        f.handle.state().clone(),
        WebOptions {
            port: 0,
            token: Some(TEST_TOKEN.into()),
            ..WebOptions::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn login_code_works_once_and_replays_count_as_failures() {
    let f = fx().await;
    let server = code_server(&f).await;
    let url = browser_login_url(&server);
    let code = url.split("#token=").nth(1).unwrap();
    let first = exchange_login_code(&server, code).await;
    assert!(first.starts_with("HTTP/1.1 204"), "{first}");
    assert!(
        first.contains(&format!(
            "so_token={}",
            so_web::security::cookie_value(TEST_TOKEN)
        )),
        "code sets the existing token cookie"
    );
    for _ in 0..5 {
        let replay = exchange_login_code(&server, code).await;
        assert!(replay.starts_with("HTTP/1.1 401"), "{replay}");
    }
    assert!(
        exchange_login_code(&server, code)
            .await
            .starts_with("HTTP/1.1 429")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn login_code_expires_at_sixty_seconds_and_counts_as_a_failure() {
    let f = fx().await;
    let server = code_server(&f).await;
    let url = browser_login_url(&server);
    let code = url.split("#token=").nth(1).unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::time::resume();
    let expired = exchange_login_code(&server, code).await;
    assert!(expired.starts_with("HTTP/1.1 401"), "{expired}");
    for _ in 0..4 {
        assert!(
            exchange_login_code(&server, "wrong")
                .await
                .starts_with("HTTP/1.1 401")
        );
    }
    assert!(
        exchange_login_code(&server, "wrong")
            .await
            .starts_with("HTTP/1.1 429")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn login_code_store_is_bounded_and_urls_never_carry_the_token() {
    let f = fx().await;
    let server = code_server(&f).await;
    let urls: Vec<_> = (0..65).map(|_| browser_login_url(&server)).collect();
    for url in &urls {
        assert!(!url.contains(TEST_TOKEN), "long-lived token leaked in URL");
        let code = url.split("#token=").nth(1).unwrap();
        assert_eq!(code.len(), 64);
        assert!(code.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    let code = |i: usize| urls[i].split("#token=").nth(1).unwrap();
    assert!(
        exchange_login_code(&server, code(0))
            .await
            .starts_with("HTTP/1.1 401"),
        "oldest code must be evicted at capacity"
    );
    assert!(
        exchange_login_code(&server, code(1))
            .await
            .starts_with("HTTP/1.1 204")
    );
    assert!(
        exchange_login_code(&server, code(64))
            .await
            .starts_with("HTTP/1.1 204")
    );
    server.shutdown().await;
}

#[tokio::test]
async fn generated_token_protects_loopback_and_survives_restart() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = fx().await;
    let state = f.handle.state().clone();
    let opts = WebOptions {
        port: 0,
        ..WebOptions::default()
    };
    let server = so_web::start(state.clone(), opts.clone()).await.unwrap();
    let mut socket = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
    socket
        .write_all(
            format!(
                "GET /api/v1/status HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                server.addr()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).await.unwrap();
    assert!(
        response.starts_with("HTTP/1.1 401"),
        "unauthenticated loopback must be rejected: {response}"
    );
    let token = std::fs::read_to_string(f.path("cfg/ui-token")).unwrap();
    assert_eq!(token.len(), 64);
    assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(!browser_login_url(&server).contains(&token));
    let mut socket = tokio::net::TcpStream::connect(server.addr()).await.unwrap();
    socket.write_all(format!("GET /api/v1/status HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n", server.addr()).as_bytes()).await.unwrap();
    response.clear();
    socket.read_to_string(&mut response).await.unwrap();
    assert!(
        response.starts_with("HTTP/1.1 200"),
        "authenticated request: {response}"
    );
    server.shutdown().await;
    let restarted = so_web::start(state, opts).await.unwrap();
    assert_eq!(
        std::fs::read_to_string(f.path("cfg/ui-token")).unwrap(),
        token
    );
    assert!(!browser_login_url(&restarted).contains(&token));
    restarted.shutdown().await;
}

#[tokio::test]
async fn invalid_or_exposed_generated_token_files_fail_closed() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let f = fx().await;
    let token_file = f.path("cfg/ui-token");
    let opts = WebOptions {
        port: 0,
        ..WebOptions::default()
    };
    std::fs::write(&token_file, "not-a-valid-generated-token").unwrap();
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let err = so_web::start(f.handle.state().clone(), opts.clone())
        .await
        .err()
        .expect("malformed token must fail")
        .to_string();
    assert!(err.contains("64 hex characters"), "{err}");
    assert!(
        err.contains(&format!("remove {} to regenerate it", token_file.display())),
        "{err}"
    );
    std::fs::write(&token_file, "a".repeat(64)).unwrap();
    std::fs::set_permissions(&token_file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let err = so_web::start(f.handle.state().clone(), opts.clone())
        .await
        .err()
        .expect("0644 token must fail")
        .to_string();
    assert!(err.contains("0600"), "{err}");
    assert!(err.contains("to regenerate it"), "{err}");
    std::fs::remove_file(&token_file).unwrap();
    let target = f.path("outside-token");
    std::fs::write(&target, "b".repeat(64)).unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&target, &token_file).unwrap();
    let err = so_web::start(f.handle.state().clone(), opts)
        .await
        .err()
        .expect("symlinked token must fail")
        .to_string();
    assert!(err.contains("symlink"), "{err}");
    assert!(err.contains("to regenerate it"), "{err}");
}

#[tokio::test]
async fn generated_token_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = fx().await;
    let server = so_web::start(
        f.handle.state().clone(),
        WebOptions {
            port: 0,
            ..WebOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::metadata(f.path("cfg/ui-token"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    server.shutdown().await;
}

#[tokio::test]
async fn generated_router_token_rejects_unauthenticated_requests() {
    let f = fx_with(None).await;
    assert_eq!(
        send(&f.app, anonymous_request("GET", "/api/v1/status", None))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn sign_in_command_quotes_hostile_credential_home() {
    use so_core::AccountFile;
    use std::os::unix::fs::PermissionsExt;
    let f = fx().await;
    let (status, body) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let paths = &f.handle.state().paths;
    let mut account = AccountFile::load(&paths.account_file("codex-acc1")).unwrap();
    let home = f.path("home/a $(touch INJECTED) ' \" ; touch INJECTED; #");
    account.home = home.to_string_lossy().into_owned();
    account.save(paths).unwrap();
    let bin = f.path("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let harness = bin.join("codex");
    std::fs::write(
        &harness,
        "#!/bin/sh\nprintf '%s\\n' \"$CODEX_HOME\" \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&harness, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (status, body) = post(&f.app, "/api/v1/accounts/codex-acc1/login", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(body["command"].as_str().unwrap())
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .current_dir(f.dir.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{}\nlogin\n--device-auth\n", home.display())
    );
    assert!(!f.path("INJECTED").exists());
}

#[tokio::test]
async fn host_and_origin_are_checked_everywhere() {
    let f = fx().await;
    let with = |host: &str, origin: Option<&str>, uri: &str, method: &str| {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, host)
            .header(header::AUTHORIZATION, format!("Bearer {TEST_TOKEN}"));
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::empty()).unwrap()
    };
    for uri in ["/api/v1/status", "/api/v1/stream", "/", "/sessions/x"] {
        let (s, _, _) = send(&f.app, with("evil.example:7878", None, uri, "GET")).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "host on {uri}");
    }
    let (s, _, _) = send(
        &f.app,
        Request::builder()
            .uri("/api/v1/status")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN, "no Host");
    for uri in ["/api/v1/status", "/api/v1/stream"] {
        let (s, _, v) = send(
            &f.app,
            with("localhost:7878", Some("http://evil.example"), uri, "GET"),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "origin on {uri}");
        assert_eq!(v["error"]["code"], "forbidden");
    }
    let (s, _, _) = send(
        &f.app,
        with(
            "localhost:7878",
            Some("http://localhost:7878"),
            "/api/v1/status",
            "GET",
        ),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = send(&f.app, with("[::1]:7878", None, "/api/v1/status", "GET")).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = send(
        &f.app,
        with("localhost:7878", Some("null"), "/api/v1/status", "GET"),
    )
    .await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // State-changing request with a cross-site fetch hint.
    let mut r = with("localhost:7878", None, "/api/v1/worktrees/prune", "POST");
    r.headers_mut()
        .insert("sec-fetch-site", "cross-site".parse().unwrap());
    let (s, _, _) = send(&f.app, r).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn request_bodies_must_be_json() {
    let f = fx().await;
    let r = Request::builder()
        .method("POST")
        .uri("/api/v1/worktrees/prune")
        .header(header::HOST, "localhost:7878")
        .header(header::CONTENT_TYPE, "text/plain")
        .header(header::CONTENT_LENGTH, "2")
        .body(Body::from("{}"))
        .unwrap();
    let (s, _, _) = send(&f.app, r).await;
    assert_eq!(s, StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn token_flow_cookie_and_rate_limit() {
    let f = fx_with(Some("s3cret-token")).await;
    let (s, _, v) = send(&f.app, anonymous_request("GET", "/api/v1/status", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(v["error"]["code"], "unauthorized");
    // The SPA itself loads without a token (it shows the token prompt).
    let (s, _, _) = send(&f.app, request("GET", "/", None)).await;
    assert_eq!(s, StatusCode::OK);

    let (s, headers, _) = send(
        &f.app,
        request(
            "POST",
            "/api/v1/token",
            Some(json!({"token": "s3cret-token"})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let set = headers
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    for want in ["HttpOnly", "SameSite=Strict", "Path=/", "Max-Age=604800"] {
        assert!(set.contains(want), "{set}");
    }
    assert!(!set.contains("s3cret-token") && !set.contains("Secure"));
    let cookie = set.split(';').next().unwrap().to_string();
    let mut authed = request("GET", "/api/v1/status", None);
    authed
        .headers_mut()
        .insert(header::COOKIE, cookie.parse().unwrap());
    let (s, _, _) = send(&f.app, authed).await;
    assert_eq!(s, StatusCode::OK);
    let mut bearer = request("GET", "/api/v1/status", None);
    bearer.headers_mut().insert(
        header::AUTHORIZATION,
        "Bearer s3cret-token".parse().unwrap(),
    );
    assert_eq!(send(&f.app, bearer).await.0, StatusCode::OK);
    let mut bad = request("GET", "/api/v1/status", None);
    bad.headers_mut()
        .insert(header::COOKIE, "so_token=nope".parse().unwrap());
    assert_eq!(send(&f.app, bad).await.0, StatusCode::UNAUTHORIZED);

    let f = fx_with(Some("s3cret-token")).await;
    for _ in 0..5 {
        let (s, _, _) = send(
            &f.app,
            request("POST", "/api/v1/token", Some(json!({"token": "wrong"}))),
        )
        .await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
    }
    let (s, h, _) = send(
        &f.app,
        request("POST", "/api/v1/token", Some(json!({"token": "wrong"}))),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert!(h.contains_key(header::RETRY_AFTER));
    // Even the right token is refused while limited.
    let (s, _, _) = send(
        &f.app,
        request(
            "POST",
            "/api/v1/token",
            Some(json!({"token": "s3cret-token"})),
        ),
    )
    .await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn every_bind_gets_a_token_when_none_is_configured() {
    let f = fx().await;
    for bind in ["0.0.0.0", "127.0.0.1"] {
        for token in [None, Some(String::new())] {
            let server = so_web::start(
                f.handle.state().clone(),
                WebOptions {
                    bind: bind.into(),
                    port: 0,
                    token,
                    ..WebOptions::default()
                },
            )
            .await
            .unwrap();
            let token = std::fs::read_to_string(f.path("cfg/ui-token")).unwrap();
            assert!(!browser_login_url(&server).contains(&token));
            server.shutdown().await;
        }
    }
}

#[tokio::test]
async fn spa_fallback_headers_and_no_file_serving() {
    let f = fx().await;
    for uri in ["/", "/sessions/abc", "/dashboard"] {
        let (s, h, v) = send(&f.app, request("GET", uri, None)).await;
        assert_eq!(s, StatusCode::OK, "{uri}");
        assert!(
            h[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
        assert!(
            h[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("default-src 'self'")
        );
        assert_eq!(h[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(
            v.as_str()
                .unwrap()
                .to_lowercase()
                .contains("<!doctype html")
        );
    }
    let (s, _, _) = send(&f.app, request("GET", "/assets/missing-abc123.js", None)).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = send(&f.app, request("GET", "/../Cargo.toml", None)).await;
    assert_ne!(s, StatusCode::OK);
    let (_, h, _) = send(&f.app, request("GET", "/api/v1/status", None)).await;
    assert_eq!(h[header::CACHE_CONTROL], "no-store");
    assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
}

// -------------------------------------------------------------------------- SSE

async fn read_until(body: &mut Body, needle: &str) -> String {
    let mut acc = String::new();
    let fut = async {
        while !acc.contains(needle) {
            let frame = body.frame().await.expect("stream ended").unwrap();
            if let Ok(data) = frame.into_data() {
                acc.push_str(&String::from_utf8_lossy(&data));
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), fut)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {needle:?}; got {acc:?}"));
    acc
}

fn stream_request(last_id: Option<&str>) -> Request<Body> {
    let mut r = request("GET", "/api/v1/stream", None);
    if let Some(id) = last_id {
        r.headers_mut().insert("last-event-id", id.parse().unwrap());
    }
    r
}

#[tokio::test]
async fn sse_hello_event_delivery_replay_and_resync() {
    let f = fx().await;
    let state = f.handle.state().clone();
    assert!(!state.busy());
    let res = f.app.clone().oneshot(stream_request(None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut body = res.into_body();
    let first = read_until(&mut body, "\n\n").await;
    assert!(first.starts_with("event: hello"), "{first}");
    assert!(first.contains("boot_id") && first.contains("\"seq\":0"));
    let boot = first
        .split("\"boot_id\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap()
        .to_string();
    assert!(state.busy(), "an open stream counts as activity");

    state
        .runs
        .emit(
            &f.session,
            Some(&f.run),
            EventType::Progress,
            json!({"step": 1, "text": SECRET}),
        )
        .await;
    let got = read_until(&mut body, "event: event").await;
    let block = got
        .split("\n\n")
        .find(|b| b.contains("event: event"))
        .unwrap();
    assert!(block.contains(&format!("id: {boot}:1\n")), "{block}");
    assert!(block.contains("\"seq\":1"), "per-session seq: {block}");
    assert!(block.contains("\"type\":\"progress\""));
    assert!(!block.contains(SECRET), "events are redacted");

    // A second event, then a reconnect that has seen only the first message.
    state
        .runs
        .emit(
            &f.session,
            Some(&f.run),
            EventType::Progress,
            json!({"step": 2}),
        )
        .await;
    let _ = read_until(&mut body, "\"step\":2").await;
    drop(body);
    assert!(
        !state.busy(),
        "closing the stream releases the activity guard"
    );

    let res = f
        .app
        .clone()
        .oneshot(stream_request(Some(&format!("{boot}:1"))))
        .await
        .unwrap();
    let mut body = res.into_body();
    let replay = read_until(&mut body, "\"step\":2").await;
    assert!(replay.contains("event: hello"));
    assert!(!replay.contains("\"step\":1"), "already seen: {replay}");
    assert!(replay.contains(&format!("id: {boot}:2\n")));

    // An id from before a restart (ahead of the counter) asks for a full resync.
    let res = f
        .app
        .clone()
        .oneshot(stream_request(Some(&format!("{boot}:999999"))))
        .await
        .unwrap();
    let mut body = res.into_body();
    let r = read_until(&mut body, "event: resync").await;
    assert!(r.contains("event: hello"));

    // An id from another boot, or one that does not parse, also resyncs.
    for bad in ["other-boot:1", "1", "garbage"] {
        let res = f
            .app
            .clone()
            .oneshot(stream_request(Some(bad)))
            .await
            .unwrap();
        let mut body = res.into_body();
        read_until(&mut body, "event: resync").await;
    }

    // The session filter hides other sessions' events.
    let mut req = request("GET", "/api/v1/stream?session=other", None);
    req.headers_mut()
        .insert("last-event-id", "0".parse().unwrap());
    let res = f.app.clone().oneshot(req).await.unwrap();
    let mut body = res.into_body();
    let r = read_until(&mut body, "event: hello").await;
    state
        .runs
        .emit(
            &f.session,
            Some(&f.run),
            EventType::Progress,
            json!({"step": 3}),
        )
        .await;
    let more = tokio::time::timeout(
        Duration::from_millis(300),
        read_until(&mut body, "\"step\":3"),
    )
    .await;
    assert!(more.is_err(), "filtered event arrived: {r}");
}

#[tokio::test]
async fn sse_derives_run_and_session_messages_and_account_pushes() {
    let f = fx().await;
    let state = f.handle.state().clone();
    let res = f.app.clone().oneshot(stream_request(None)).await.unwrap();
    let mut body = res.into_body();
    read_until(&mut body, "event: hello").await;
    state
        .runs
        .emit(
            &f.session,
            Some(&f.run),
            EventType::StateChanged,
            json!({"from": "running", "to": "waiting"}),
        )
        .await;
    let got = read_until(&mut body, "event: run").await;
    assert!(got.contains("event: event"));
    assert!(
        !got.contains("recent_events"),
        "run messages carry no events"
    );
    // Creating an account pushes an `account` message.
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc9"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let got = read_until(&mut body, "event: account").await;
    assert!(got.contains("codex-acc9"));
}

#[tokio::test]
async fn non_loopback_stream_requires_an_origin() {
    let f = fx().await;
    let opts = WebOptions {
        bind: "192.168.1.5".into(),
        port: 7878,
        token: Some("tok".into()),
        ..WebOptions::default()
    };
    let app = router(f.handle.state().clone(), opts).unwrap();
    let build = |origin: Option<&str>| {
        let mut b = Request::builder()
            .uri("/api/v1/stream")
            .header(header::HOST, "192.168.1.5:7878")
            .header(header::AUTHORIZATION, "Bearer tok");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        b.body(Body::empty()).unwrap()
    };
    let res = app.clone().oneshot(build(None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = app
        .clone()
        .oneshot(build(Some("http://192.168.1.5:7878")))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    // Plain reads without an Origin stay allowed.
    let mut r = request("GET", "/api/v1/status", None);
    *r.headers_mut().get_mut(header::HOST).unwrap() = "192.168.1.5:7878".parse().unwrap();
    r.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer tok".parse().unwrap());
    assert_eq!(app.oneshot(r).await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn wrong_credentials_count_toward_the_rate_limit() {
    let f = fx_with(Some("good-token")).await;
    let bad = || {
        let mut r = request("GET", "/api/v1/status", None);
        r.headers_mut()
            .insert(header::AUTHORIZATION, "Bearer wrong".parse().unwrap());
        r
    };
    for _ in 0..5 {
        assert_eq!(send(&f.app, bad()).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(send(&f.app, bad()).await.0, StatusCode::TOO_MANY_REQUESTS);
    // Valid credentials are never refused, whatever the limiter says.
    let mut good = request("GET", "/api/v1/status", None);
    good.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer good-token".parse().unwrap());
    assert_eq!(send(&f.app, good).await.0, StatusCode::OK);
}

#[tokio::test]
async fn html_style_nonces_are_unique_and_match_the_policy() {
    let f = fx().await;
    let mut previous = String::new();
    for path in ["/", "/token", "/dashboard"] {
        let (s, headers, body) = send(&f.app, request("GET", path, None)).await;
        assert_eq!(s, StatusCode::OK);
        let html = body.as_str().unwrap();
        let nonce = html
            .split("<meta name=\"so-style-nonce\" content=\"")
            .nth(1)
            .and_then(|v| v.split('"').next())
            .expect("HTML must carry a per-response style nonce");
        assert_eq!(nonce.len(), 64);
        assert_ne!(nonce, previous);
        let csp = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(csp.contains(&format!("'nonce-{nonce}'")), "{csp}");
        assert!(!csp.contains("style-src 'self' 'unsafe-inline'"));
        assert!(!csp.contains("style-src-elem 'self' 'unsafe-inline'"));
        previous = nonce.into();
    }
}

#[tokio::test]
async fn html_responses_forbid_framing() {
    let f = fx().await;
    let (_, h, _) = send(&f.app, request("GET", "/", None)).await;
    let csp = h[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    for want in [
        "frame-ancestors 'none'",
        "base-uri 'none'",
        "form-action 'self'",
        "style-src 'self';",
        "style-src-attr 'unsafe-inline'",
    ] {
        assert!(csp.contains(want), "{csp}");
    }
    assert_eq!(h["x-frame-options"], "DENY");
}

#[tokio::test]
async fn account_names_are_validated_before_touching_the_filesystem() {
    let f = fx().await;
    std::fs::write(f.path("cfg/config.toml"), "not = [valid toml\n").unwrap();
    for (m, uri) in [
        ("GET", "/api/v1/accounts/..%2Fconfig/login"),
        ("POST", "/api/v1/accounts/..%2Fconfig/login"),
        ("DELETE", "/api/v1/accounts/..%2Fconfig"),
        ("POST", "/api/v1/accounts/..%2Fconfig/flag"),
    ] {
        let body = (m == "POST" && uri.ends_with("flag")).then(|| json!({"hours": 1}));
        let (s, _, v) = send(&f.app, request(m, uri, body)).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{m} {uri}: {v}");
    }
    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/accounts/..%2Fconfig",
        json!({"cap": 1}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "../x"})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn parse_errors_do_not_echo_file_contents() {
    let f = fx().await;
    post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    std::fs::write(
        f.path("cfg/accounts/codex-acc1.toml"),
        "token = \"hunter2-secret\" = oops\n",
    )
    .unwrap();
    let (s, _, v) = send(
        &f.app,
        request("GET", "/api/v1/accounts/codex-acc1/login", None),
    )
    .await;
    let _ = s;
    assert!(!v.to_string().contains("hunter2"), "{v}");
}

#[tokio::test]
async fn stream_without_origin_needs_same_origin_fetch_metadata_off_loopback() {
    let f = fx().await;
    let opts = WebOptions {
        bind: "192.168.1.5".into(),
        port: 7878,
        token: Some("tok".into()),
        ..WebOptions::default()
    };
    let app = router(f.handle.state().clone(), opts).unwrap();
    let build = |site: Option<&str>| {
        let mut b = Request::builder()
            .uri("/api/v1/stream")
            .header(header::HOST, "192.168.1.5:7878")
            .header(header::AUTHORIZATION, "Bearer tok");
        if let Some(v) = site {
            b = b.header("sec-fetch-site", v);
        }
        b.body(Body::empty()).unwrap()
    };
    assert_eq!(
        app.clone()
            .oneshot(build(Some("same-origin")))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        app.clone()
            .oneshot(build(Some("cross-site")))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.clone().oneshot(build(None)).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn shutdown_ends_open_streams() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let f = fx().await;
    let opts = WebOptions {
        port: 0,
        ..WebOptions::default()
    };
    let server = so_web::start(f.handle.state().clone(), opts).await.unwrap();
    let addr = server.addr();
    let token = std::fs::read_to_string(f.path("cfg/ui-token")).unwrap();
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = format!(
        "GET /api/v1/stream HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {token}\r\nConnection: keep-alive\r\n\r\n",
        addr.port()
    );
    sock.write_all(req.as_bytes()).await.unwrap();
    let mut buf = vec![0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&buf[..n]).contains("200"));
    tokio::time::timeout(Duration::from_secs(5), server.shutdown())
        .await
        .expect("shutdown must not wait for open streams");
}

#[tokio::test]
async fn oversized_transcript_entries_are_skipped_not_loaded() {
    let f = fx().await;
    let path = f.path(&format!("cfg/runs/{}/transcript.jsonl", f.run));
    let mut text = std::fs::read_to_string(&path).unwrap();
    let big = json!({"ts": "t", "event": {"type": "assistant_message", "text": "x".repeat(2 * 1024 * 1024)}});
    text = format!("{big}\n{text}");
    std::fs::write(&path, text).unwrap();
    let (s, v) = get(&f.app, &format!("/api/v1/runs/{}/transcript", f.run)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        v["lines"].as_array().unwrap().len(),
        2,
        "the two normal lines survive"
    );
    assert_eq!(v["next_offset"], v["total_bytes"]);
}

#[tokio::test]
async fn wrong_cookies_are_cleared_and_count_toward_rate_limit() {
    let f = fx_with(Some("good-token")).await;
    for _ in 0..5 {
        let mut r = anonymous_request("GET", "/api/v1/status", None);
        r.headers_mut()
            .insert(header::COOKIE, "so_token=stale".parse().unwrap());
        let (s, h, _) = send(&f.app, r).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);
        let set = h.get(header::SET_COOKIE).unwrap().to_str().unwrap();
        assert!(
            set.starts_with("so_token=;") && set.contains("Max-Age=0"),
            "{set}"
        );
    }
    let mut bad = anonymous_request("GET", "/api/v1/status", None);
    bad.headers_mut()
        .insert(header::COOKIE, "so_token=wrong-again".parse().unwrap());
    assert_eq!(send(&f.app, bad).await.0, StatusCode::TOO_MANY_REQUESTS);
    let mut good = anonymous_request("GET", "/api/v1/status", None);
    good.headers_mut()
        .insert(header::AUTHORIZATION, "Bearer good-token".parse().unwrap());
    assert_eq!(send(&f.app, good).await.0, StatusCode::OK);
    let (s, _, _) = send(
        &f.app,
        anonymous_request(
            "POST",
            "/api/v1/token",
            Some(json!({"token": "good-token"})),
        ),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::TOO_MANY_REQUESTS,
        "cookie guesses also limit the token exchange"
    );
    // No credentials at all: plain 401, no cookie to clear.
    let (s, h, _) = send(&f.app, anonymous_request("GET", "/api/v1/status", None)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert!(h.get(header::SET_COOKIE).is_none());
}

// ------------------------------------------- messages, review, fork, route, agents

#[tokio::test]
async fn messages_are_listed_sent_and_redacted() {
    let f = fx().await;
    let uri = format!("/api/v1/runs/{}/messages", f.run);
    let (s, v) = get(&f.app, &uri).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!([]));
    let (s, v) = post(
        &f.app,
        &uri,
        Some(json!({"text": format!("use {SECRET} please")})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, json!({"ok": true}));
    let (_, v) = get(&f.app, &uri).await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["body"], "use [REDACTED] please");
    assert_eq!(v[0]["kind"], "message");
    let (_, r) = get(&f.app, &format!("/api/v1/runs/{}", f.run)).await;
    assert_eq!(r["messages"][0]["body"], "use [REDACTED] please");
    let (s, _) = post(&f.app, &uri, Some(json!({"text": "  "}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(&f.app, &uri, Some(json!({"text": "x", "kind": "bogus"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(
        &f.app,
        "/api/v1/runs/zzzz/messages",
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let cancelled = run_row(&f.session, RunState::Cancelled);
    f.handle.state().store.insert_run(&cancelled).unwrap();
    let (s, _) = post(
        &f.app,
        &format!("/api/v1/runs/{}/messages", cancelled.id),
        Some(json!({"text": "x"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
}

#[tokio::test]
async fn accept_and_reject_follow_the_review_gate() {
    let f = fx().await;
    let (s, v) = post(&f.app, &format!("/api/v1/runs/{}/accept", f.run), None).await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "a running run is not at the gate: {v}"
    );
    let (s, _) = post(
        &f.app,
        &format!("/api/v1/runs/{}/reject", f.run),
        Some(json!({"feedback": "no"})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = post(
        &f.app,
        &format!("/api/v1/runs/{}/reject", f.run),
        Some(json!({"feedback": " "})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = post(&f.app, "/api/v1/runs/zzzz/accept", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);

    let review = run_row(&f.session, RunState::PendingReview);
    f.handle.state().store.insert_run(&review).unwrap();
    let (s, v) = post(&f.app, &format!("/api/v1/runs/{}/accept", review.id), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, r) = get(&f.app, &format!("/api/v1/runs/{}", review.id)).await;
    assert_eq!(r["state"], "succeeded");
    let (_, ev) = get(
        &f.app,
        &format!("/api/v1/runs/{}/events?type=review_accepted", review.id),
    )
    .await;
    assert_eq!(ev["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn fork_maps_state_and_harness_errors() {
    let f = fx().await;
    let (s, v) = post(
        &f.app,
        &format!("/api/v1/runs/{}/fork", f.run),
        Some(json!({"prompt": "again"})),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::CONFLICT,
        "only a finished run can be forked: {v}"
    );
    let mut agy = run_row(&f.session, RunState::Succeeded);
    agy.harness = Harness::Agy;
    f.handle.state().store.insert_run(&agy).unwrap();
    let (s, v) = post(&f.app, &format!("/api/v1/runs/{}/fork", agy.id), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        v["error"]["message"].as_str().unwrap().contains("agy"),
        "{v}"
    );
    let (s, _) = post(&f.app, "/api/v1/runs/zzzz/fork", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn route_previews_without_recording_anything() {
    let mut cfg = Config::default();
    cfg.router.levels = vec![so_core::config::Level {
        name: "all".into(),
        min: 0,
        max: 100,
        tier: None,
        models: vec![so_core::Choice {
            harness: Harness::Codex,
            model: "gpt-5.5".into(),
            effort: Some("high".into()),
        }],
        families: std::collections::BTreeMap::new(),
    }];
    let f = fx_cfg(Some(TEST_TOKEN), cfg).await;
    let (s, v) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let home = f.path("home/.codex-acc1");
    std::fs::write(home.join("auth.json"), "{}").unwrap();
    let before = f
        .handle
        .state()
        .store
        .query_events(&so_store::EventQuery {
            limit: 1000,
            ..Default::default()
        })
        .unwrap()
        .len();
    let (s, v) = post(
        &f.app,
        "/api/v1/route",
        Some(json!({"prompt": "refactor the parser"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["choice_id"], "codex/gpt-5.5/high");
    assert_eq!(v["account"], "codex-acc1");
    let after = f
        .handle
        .state()
        .store
        .query_events(&so_store::EventQuery {
            limit: 1000,
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(before, after, "a preview records no event");
    let (s, _) = post(&f.app, "/api/v1/route", Some(json!({"nope": 1}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, v) = post(
        &f.app,
        "/api/v1/route",
        Some(json!({"prompt": "x", "agent": "no-such-agent"})),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "an agent profile name is accepted: {v}");
    let (s, v) = post(
        &f.app,
        "/api/v1/route",
        Some(json!({"prompt": "x", "model": "agy/claude-sonnet-4-6/high"})),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a bad model ref is rejected: {v}"
    );
}

#[tokio::test]
async fn model_catalog_lists_models() {
    let f = fx().await;
    let (s, v) = get(&f.app, "/api/v1/models").await;
    assert_eq!(s, StatusCode::OK);
    let models = v["models"].as_array().unwrap();
    assert!(!models.is_empty());
    assert!(models[0]["harness"].is_string() && models[0]["id"].is_string());
    assert!(models[0]["tier"].is_string() && models[0]["cost"].is_string());
    assert!(v["refreshed_at"].is_null(), "never refreshed");
}

const AGENT: &str =
    "---\nname: reviewer\ndescription: Reviews diffs\nharness: claude\n---\nBe careful.\n";

#[tokio::test]
async fn agents_crud() {
    let f = fx().await;
    let (s, v) = get(&f.app, "/api/v1/agents").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["agents"], json!([]));
    let (s, v) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "reviewer", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["ok"], true);
    assert!(v["warnings"].is_array());
    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "reviewer", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);

    let (_, v) = get(&f.app, "/api/v1/agents").await;
    assert_eq!(v["agents"][0]["name"], "reviewer");
    assert_eq!(v["agents"][0]["description"], "Reviews diffs");
    assert_eq!(v["agents"][0]["source"], "user");
    assert_eq!(v["agents"][0]["harness"], "claude");
    let (s, v) = get(&f.app, "/api/v1/agents/reviewer").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["source"], AGENT);
    assert_eq!(v["read_only"], false);

    let edited = AGENT.replace("Be careful.", "Be very careful.");
    let (s, v) = send_json(
        &f.app,
        "PUT",
        "/api/v1/agents/reviewer",
        json!({"source": edited}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, v) = get(&f.app, "/api/v1/agents/reviewer").await;
    assert!(v["source"].as_str().unwrap().contains("very careful"));

    let bad = "---\nname: reviewer\ndescription: [unclosed hunter2-secret\n---\nbody\n";
    let (s, v) = send_json(
        &f.app,
        "PUT",
        "/api/v1/agents/reviewer",
        json!({"source": bad}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!v.to_string().contains("hunter2"), "{v}");
    assert!(!v["error"]["message"].as_str().unwrap().contains('\n'));
    let (s, _) = send_json(
        &f.app,
        "PUT",
        "/api/v1/agents/reviewer",
        json!({"source": AGENT.replace("reviewer", "other")}),
    )
    .await;
    assert_eq!(
        s,
        StatusCode::UNPROCESSABLE_ENTITY,
        "frontmatter name must match"
    );
    let (_, v) = get(&f.app, "/api/v1/agents/reviewer").await;
    assert!(
        v["source"].as_str().unwrap().contains("very careful"),
        "failed edits change nothing"
    );

    for uri in ["/api/v1/agents/..%2Fcfg", "/api/v1/agents/.hidden"] {
        assert_eq!(
            get(&f.app, uri).await.0,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{uri}"
        );
        assert_eq!(
            send_json_empty(&f.app, "DELETE", uri).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "../evil", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        get(&f.app, "/api/v1/agents/missing").await.0,
        StatusCode::NOT_FOUND
    );

    let (s, v) = send_json_empty(&f.app, "DELETE", "/api/v1/agents/reviewer").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(
        get(&f.app, "/api/v1/agents/reviewer").await.0,
        StatusCode::NOT_FOUND
    );
    assert!(!f.path("cfg/agents/reviewer").exists());
}

#[tokio::test]
async fn saved_workflows_are_listed() {
    let f = fx().await;
    assert_eq!(get(&f.app, "/api/v1/workflows").await.1, json!([]));
    std::fs::create_dir_all(f.path("cfg/workflows")).unwrap();
    std::fs::write(f.path("cfg/workflows/demo.js"), "export default () => 1").unwrap();
    let (s, v) = get(&f.app, "/api/v1/workflows").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v[0]["name"], "demo");
    assert_eq!(v[0]["source"], "config");
}

fn app_in(f: &Fx, project: &std::path::Path) -> Router {
    router(
        f.handle.state().clone(),
        WebOptions {
            project_dir: Some(project.to_path_buf()),
            token: Some(TEST_TOKEN.into()),
            ..WebOptions::default()
        },
    )
    .unwrap()
}

#[tokio::test]
async fn agent_writes_are_exclusive_atomic_bounded_and_symlink_safe() {
    let f = fx().await;
    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "reviewer", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "reviewer", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let leftovers: Vec<_> = std::fs::read_dir(f.path("cfg/agents/reviewer"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, ["AGENT.md"], "no temp files stay behind");

    // Oversize input is refused before anything is written.
    let big = format!("{AGENT}{}", "x".repeat(600 * 1024));
    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "big", "source": big})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!f.path("cfg/agents/big").exists());
    let (s, _) = send_json(
        &f.app,
        "PUT",
        "/api/v1/agents/reviewer",
        json!({"source": big}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);

    // A symlinked agent folder (pointing outside) is neither listed, read, edited nor removed.
    let outside = f.path("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(
        outside.join("AGENT.md"),
        AGENT.replace("reviewer", "linked"),
    )
    .unwrap();
    std::os::unix::fs::symlink(&outside, f.path("cfg/agents/linked")).unwrap();
    let (_, list) = get(&f.app, "/api/v1/agents").await;
    assert!(
        list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["name"] != "linked")
    );
    assert_eq!(
        get(&f.app, "/api/v1/agents/linked").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (s, _) = send_json(
        &f.app,
        "PUT",
        "/api/v1/agents/linked",
        json!({"source": AGENT.replace("reviewer", "linked")}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        send_json_empty(&f.app, "DELETE", "/api/v1/agents/linked")
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(
        outside.join("AGENT.md").is_file(),
        "the target is untouched"
    );
}

#[tokio::test]
async fn read_only_imports_broken_agents_and_redaction() {
    let f = fx().await;
    let proj = f.path("project");
    std::fs::create_dir_all(proj.join(".claude/agents")).unwrap();
    std::fs::write(
        proj.join(".claude/agents/ro.md"),
        AGENT.replace("reviewer", "ro"),
    )
    .unwrap();
    let app = app_in(&f, &proj);
    let (s, v) = get(&app, "/api/v1/agents/ro").await;
    assert_eq!(
        (s, &v["read_only"], &v["origin"]),
        (StatusCode::OK, &json!(true), &json!("claude"))
    );
    let (s, _) = send_json(
        &app,
        "PUT",
        "/api/v1/agents/ro",
        json!({"source": AGENT.replace("reviewer", "ro")}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        send_json_empty(&app, "DELETE", "/api/v1/agents/ro").await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(proj.join(".claude/agents/ro.md").is_file());

    // An agent that no longer parses can still be read, fixed and removed.
    std::fs::create_dir_all(f.path("cfg/agents/broken")).unwrap();
    std::fs::write(
        f.path("cfg/agents/broken/AGENT.md"),
        format!("not frontmatter {SECRET}\n"),
    )
    .unwrap();
    let (s, v) = get(&app, "/api/v1/agents/broken").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["description"], "");
    assert!(
        !v["source"].as_str().unwrap().contains(SECRET),
        "agent source is redacted"
    );
    assert_eq!(v["redacted"], true);
    let src = v["source"].as_str().unwrap().to_string();
    let (s, e) = send_json(&app, "PUT", "/api/v1/agents/broken", json!({"source": src})).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .contains("redacted values"),
        "{e}"
    );
    let (s, e) = post(&app, "/api/v1/agents", Some(json!({"name": "fresh", "source": AGENT.replace("Be careful.", "key [REDACTED]").replace("reviewer", "fresh")}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{e}");
    let (_, c) = get(&app, "/api/v1/agents/ro").await;
    assert_eq!(c["redacted"], false);
    let (s, v) = send_json(
        &app,
        "PUT",
        "/api/v1/agents/broken",
        json!({"source": AGENT.replace("reviewer", "broken")}),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, list) = get(&app, "/api/v1/agents").await;
    assert!(
        list["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["name"] == "broken")
    );

    std::fs::create_dir_all(f.path("cfg/agents/broken2")).unwrap();
    std::fs::write(f.path("cfg/agents/broken2/AGENT.md"), "nope").unwrap();
    assert_eq!(
        send_json_empty(&app, "DELETE", "/api/v1/agents/broken2")
            .await
            .0,
        StatusCode::OK
    );
    assert!(!f.path("cfg/agents/broken2").exists());
}

#[tokio::test]
async fn project_workflows_resolve_from_the_configured_project_dir() {
    let f = fx().await;
    let proj = f.path("project");
    std::fs::create_dir_all(proj.join(".superorchestrator/workflows")).unwrap();
    std::fs::write(proj.join(".superorchestrator/workflows/p.js"), "1").unwrap();
    let (_, v) = get(&app_in(&f, &proj), "/api/v1/workflows").await;
    assert_eq!(
        (&v[0]["name"], &v[0]["source"]),
        (&json!("p"), &json!("project"))
    );
}

// --------------------------------------------------------------------------- workflows

fn workflow_row(id: &str, name: &str, age_s: i64, state: &str) -> so_store::WorkflowRunRow {
    so_store::WorkflowRunRow {
        id: id.into(),
        name: name.into(),
        session_id: None,
        state: state.into(),
        args_json: "null".into(),
        started_at: Utc::now() - Chrono::seconds(age_s),
        finished_at: None,
        result_json: None,
        error: None,
    }
}

#[tokio::test]
async fn workflow_runs_list_is_paged_newest_first() {
    let f = fx().await;
    let store = f.handle.state().store.clone();
    for (i, name) in ["old", "mid", "new"].into_iter().enumerate() {
        store
            .insert_workflow_run(&workflow_row(
                &format!("wf-{i}"),
                name,
                300 - i as i64 * 100,
                "succeeded",
            ))
            .unwrap();
    }
    let (s, v) = get(&f.app, "/api/v1/workflows/runs?limit=2").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let names: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["new", "mid"]);
    let item = &v["items"][0];
    assert!(
        item["id"].is_string() && item["state"] == "succeeded" && item["started_at"].is_string()
    );
    let cursor = v["next_cursor"].as_str().unwrap();
    let (_, v) = get(
        &f.app,
        &format!("/api/v1/workflows/runs?limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1);
    assert_eq!(v["items"][0]["name"], "old");
    assert!(v["next_cursor"].is_null());
    let (s, _) = get(&f.app, "/api/v1/workflows/runs?cursor=zz").await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn workflow_run_detail_has_steps_result_and_redaction() {
    let f = fx().await;
    let store = f.handle.state().store.clone();
    store
        .insert_workflow_run(&workflow_row("wf-detail-1", "build", 10, "running"))
        .unwrap();
    store
        .insert_workflow_step(&so_store::WorkflowStepRow {
            workflow_run_id: "wf-detail-1".into(),
            step_index: 0,
            phase: Some("plan".into()),
            prompt_hash: "h".into(),
            run_id: Some(f.run.clone()),
            state: "succeeded".into(),
            started_at: Utc::now(),
            finished_at: Some(Utc::now()),
        })
        .unwrap();
    store
        .finish_workflow_run(
            "wf-detail-1",
            "failed",
            Utc::now(),
            None,
            Some(&format!("it broke {SECRET}")),
        )
        .unwrap();
    let (s, v) = get(&f.app, "/api/v1/workflows/runs/wf-detail").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["id"], "wf-detail-1");
    assert_eq!(v["name"], "build");
    assert_eq!(v["state"], "failed");
    assert_eq!(v["steps"][0]["name"], "plan");
    assert_eq!(v["steps"][0]["state"], "succeeded");
    assert_eq!(v["steps"][0]["run_id"], f.run.as_str());
    assert!(!v.to_string().contains(SECRET), "errors are redacted");
    let (s, v) = get(&f.app, "/api/v1/workflows/runs/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["error"]["code"], -32003);
}

#[tokio::test]
async fn running_a_saved_workflow_returns_at_once_and_streams_its_state() {
    let f = fx().await;
    let project = f.path("project");
    let wf_dir = project.join(".superorchestrator/workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(wf_dir.join("echo.js"), "log('hi'); return {got: args};").unwrap();
    let app = router(
        f.handle.state().clone(),
        WebOptions {
            project_dir: Some(project),
            token: Some(TEST_TOKEN.into()),
            ..WebOptions::default()
        },
    )
    .unwrap();
    let res = app.clone().oneshot(stream_request(None)).await.unwrap();
    let mut stream = res.into_body();
    let _ = read_until(&mut stream, "event: hello").await;

    let (s, v) = post(
        &app,
        "/api/v1/workflows/echo/run",
        Some(json!({"args": {"n": 1}})),
    )
    .await;
    assert_eq!(s, StatusCode::ACCEPTED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert!(v["session_id"].is_string());
    assert_eq!(v["state"], "running");

    // It finishes on its own; the result is in the detail.
    let mut detail = Value::Null;
    for _ in 0..200 {
        let (_, d) = get(&app, &format!("/api/v1/workflows/runs/{id}")).await;
        if d["state"] != "running" {
            detail = d;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(detail["state"], "succeeded", "{detail}");
    assert_eq!(detail["result"], json!({"got": {"n": 1}}));
    assert_eq!(detail["name"], "echo");

    // The stream carried the `workflow` message for the run's states.
    let got = read_until(&mut stream, "\"state\":\"succeeded\"").await;
    let blocks: Vec<&str> = got
        .split("\n\n")
        .filter(|b| b.contains("event: workflow"))
        .collect();
    assert!(!blocks.is_empty(), "{got}");
    assert!(
        blocks
            .iter()
            .any(|b| b.contains(&id) && b.contains("\"name\":\"echo\"")),
        "{got}"
    );

    // The session the workflow used is closed again.
    let (_, sess) = get(
        &app,
        &format!(
            "/api/v1/sessions/{}",
            detail["session_id"].as_str().unwrap()
        ),
    )
    .await;
    assert_eq!(sess["status"], "done", "{sess}");

    // Unknown workflows and unknown body fields are rejected.
    let (s, v) = post(&app, "/api/v1/workflows/nope/run", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
    let (s, _) = post(
        &app,
        "/api/v1/workflows/echo/run",
        Some(json!({"bogus": 1})),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn workflow_names_are_validated_and_cancel_needs_a_running_workflow() {
    let f = fx().await;
    // A name that is a path never reaches the filesystem.
    for bad in ["..%2Fetc%2Fpasswd", "a%5Cb", ".hidden"] {
        let (s, v) = post(&f.app, &format!("/api/v1/workflows/{bad}/run"), None).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}: {v}");
    }
    let (s, _) = post(&f.app, "/api/v1/workflows/runs/nope/cancel", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A run that is not running cannot be cancelled.
    let store = f.handle.state().store.clone();
    store
        .insert_workflow_run(&workflow_row("wf-done-1", "w", 5, "succeeded"))
        .unwrap();
    let (s, v) = post(&f.app, "/api/v1/workflows/runs/wf-done-1/cancel", None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
}

// ----------------------------------------------------------------- skill refresh

#[tokio::test]
async fn mutations_refresh_an_installed_skill_and_only_an_installed_one() {
    let f = fx().await;
    let home = f.dir.path().join("home");
    let files = so_agents::skill::skill_files(&home);
    // Not installed: nothing is created.
    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc1"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(!home.join(".claude").exists());

    for p in &files {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, format!("stale\n{}\n", so_agents::skill::MARKER)).unwrap();
    }
    let skill = || std::fs::read_to_string(&files[0]).unwrap();

    let (s, _) = post(
        &f.app,
        "/api/v1/accounts",
        Some(json!({"harness": "codex", "name": "codex-acc2"})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(skill().contains("`codex-acc2`"));

    let (s, _) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/accounts/codex-acc2",
        json!({"enabled": false}),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(skill().contains("`codex-acc2`: codex, cap 2 (disabled)"));

    let (s, _) = send_json_empty(&f.app, "DELETE", "/api/v1/accounts/codex-acc2").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!skill().contains("`codex-acc2`"));
    assert!(skill().contains("`codex-acc1`"));

    let (s, _) = post(
        &f.app,
        "/api/v1/agents",
        Some(json!({"name": "reviewer", "source": AGENT})),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED);
    assert!(skill().contains("- `reviewer` (claude): Reviews diffs"));
    let (s, _) = send_json_empty(&f.app, "DELETE", "/api/v1/agents/reviewer").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!skill().contains("`reviewer`"));

    let body = json!({
        "levels": [{"name": "all", "min": 0, "max": 100, "models": ["codex/gpt/high"]}],
        "routing_instruction": "be cheap",
    });
    let (s, _) = send_json(&f.app, "PUT", "/api/v1/levels", body).await;
    assert_eq!(s, StatusCode::OK);
    assert!(
        skill().contains("- all (0-100): `codex/gpt/high`"),
        "{}",
        skill()
    );
    // Both files follow.
    assert_eq!(skill(), std::fs::read_to_string(&files[1]).unwrap());
}

#[tokio::test]
async fn decider_api_paste_and_config_never_return_secret() {
    let f = fx().await;
    let secret = "sk-or-api-test-secret-1234";
    let (status, v) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/decider",
        json!({"key":{"paste":secret}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(!v.to_string().contains(secret));
    for path in ["/api/v1/decider", "/api/v1/config"] {
        let (status, v) = get(&f.app, path).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(!v.to_string().contains(secret));
    }
    let events = f
        .handle
        .state()
        .store
        .query_events(&so_store::EventQuery {
            limit: 1000,
            ..Default::default()
        })
        .unwrap();
    assert!(!serde_json::to_string(&events).unwrap().contains(secret));
    f.handle.shutdown().await;
}

#[tokio::test]
async fn decider_test_http_uses_disk_settings() {
    let f = fx().await;
    let (status, body) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/decider",
        json!({"key":{"env":"SO_E5_WEB_KEY_UNSET"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = post(
        &f.app,
        "/api/v1/decider/test",
        Some(json!({"prompt":"small task"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false);
    assert!(body["error"].as_str().unwrap().contains("key"));
    f.handle.shutdown().await;
}

#[tokio::test]
async fn decider_patch_errors_never_echo_submitted_values() {
    let f = fx().await;
    let secret = "SECRETVALUE";
    for body in [
        json!({"key": secret}),
        json!({"key": {"paste": 123}}),
        json!({"key": {"paste": secret, "env": secret}}),
        json!({"model": 7, "key": {"paste": secret}}),
        json!({ secret: 1 }),
        json!(secret),
    ] {
        let (status, v) = send_json(&f.app, "PATCH", "/api/v1/decider", body).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert!(!v.to_string().contains(secret), "{v}");
    }
    let mut req = anonymous_request("PATCH", "/api/v1/decider", None);
    *req.body_mut() = Body::from(format!("not json {secret}"));
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {TEST_TOKEN}").parse().unwrap(),
    );
    let (status, _, v) = send(&f.app, req).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    assert!(!v.to_string().contains(secret), "{v}");
    // Validation failures are caller errors; a broken config file is a server error.
    let (status, v) = send_json(&f.app, "PATCH", "/api/v1/decider", json!({"model": "a b"})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    std::fs::write(f.dir.path().join("cfg/config.toml"), "not [valid toml").unwrap();
    let (status, v) = get(&f.app, "/api/v1/decider").await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    let (status, v) = send_json(&f.app, "PATCH", "/api/v1/decider", json!({"model": "a/b"})).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
    f.handle.shutdown().await;
}

#[derive(Clone)]
struct TraceBuffer(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for TraceBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn pasted_decider_key_leaks_nowhere() {
    let buffer = TraceBuffer(std::sync::Arc::default());
    let writer = buffer.clone();
    // Global, because the handlers run on blocking and spawned threads.
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish(),
    )
    .unwrap();
    let f = fx().await;
    // Isolate from any OPENROUTER_API_KEY in the test runner's shell; an env var
    // takes precedence over a pasted key file when reporting key.source/masked.
    let (status, init) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/decider",
        json!({"key": {"env": "SO_TEST_DECIDER_KEY_UNSET"}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{init}");
    let secret = "sk-or-LEAKTEST-abcdef-7391";
    let (status, patched) = send_json(
        &f.app,
        "PATCH",
        "/api/v1/decider",
        json!({"key": {"paste": secret}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{patched}");
    let (status, decider) = get(&f.app, "/api/v1/decider").await;
    assert_eq!(status, StatusCode::OK, "{decider}");
    let (status, config) = get(&f.app, "/api/v1/config").await;
    assert_eq!(status, StatusCode::OK, "{config}");
    let events = f
        .handle
        .state()
        .store
        .query_events(&so_store::EventQuery {
            limit: 10_000,
            ..Default::default()
        })
        .unwrap();
    f.handle.shutdown().await;
    for (what, text) in [
        ("patch response", patched.to_string()),
        ("decider response", decider.to_string()),
        ("config response", config.to_string()),
        ("events", serde_json::to_string(&events).unwrap()),
        (
            "tracing output",
            String::from_utf8_lossy(&buffer.0.lock().unwrap()).into_owned(),
        ),
    ] {
        assert!(!text.contains(secret), "secret leaked in {what}");
    }
    assert!(
        !buffer.0.lock().unwrap().is_empty(),
        "tracing captured nothing"
    );
    assert_eq!(decider["key"]["source"], "file");
    assert_eq!(decider["key"]["masked"], "…7391");
}

#[tokio::test]
async fn routing_insights_are_authenticated_and_redacted() {
    let f = fx().await;
    let mut run = run_row(&f.session, RunState::Failed);
    run.prompt = Some(format!("task {SECRET}"));
    f.handle.state().store.insert_run(&run).unwrap();
    f.handle
        .state()
        .store
        .append_event(&event(
            &f.session,
            Some(&run.id),
            EventType::RouteDecision,
            json!({"complexity": 30}),
            0,
        ))
        .unwrap();
    let (status, body) = get(&f.app, "/api/v1/routing/insights").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["levels"].is_array() && body["suggestions"].is_array());
    assert!(body.to_string().contains("[REDACTED]") && !body.to_string().contains(SECRET));
    let (status, _, _) = send(
        &f.app,
        anonymous_request("GET", "/api/v1/routing/insights", None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn runs_list_newest_first_includes_old_active_clamps_limit_and_carries_level() {
    let f = fx().await;
    let store = &f.handle.state().store;

    // Anonymous request is rejected.
    let (status, _, _) = send(&f.app, anonymous_request("GET", "/api/v1/runs", None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // An old active run (older than the newest window).
    let mut old_active = run_row(&f.session, RunState::Running);
    old_active.created_at = Utc::now() - Chrono::seconds(600);
    old_active.parent_run_id = Some(f.run.clone());
    old_active.cwd = Some("/work/old-active".into());
    store.insert_run(&old_active).unwrap();
    store
        .append_event(&event(
            &f.session,
            Some(&old_active.id),
            EventType::RouteDecision,
            json!({"result": {"complexity": 50, "level": "mid"}}),
            0,
        ))
        .unwrap();

    // Two newer finished runs without routes.
    let mut mid_done = run_row(&f.session, RunState::Succeeded);
    mid_done.created_at = Utc::now() - Chrono::seconds(10);
    mid_done.finished_at = Some(Utc::now() - Chrono::seconds(5));
    store.insert_run(&mid_done).unwrap();

    let mut newest_done = run_row(&f.session, RunState::Succeeded);
    newest_done.created_at = Utc::now() + Chrono::seconds(10);
    newest_done.finished_at = Some(Utc::now() + Chrono::seconds(15));
    store.insert_run(&newest_done).unwrap();

    // With limit=1, the newest run is returned AND the old active run is still included.
    let (status, body) = get(&f.app, "/api/v1/runs?limit=1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["next_cursor"].is_null());
    let items = body["items"].as_array().unwrap();
    let ids: Vec<&str> = items
        .iter()
        .map(|i| i["run_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids[0], newest_done.id);
    assert!(ids.contains(&old_active.id.as_str()));
    assert!(!ids.contains(&mid_done.id.as_str()));
    // Note: f.run from fixture is also active (Running), so it is included too.
    assert!(ids.contains(&f.run.as_str()));

    // Check newest-first ordering across all returned items.
    let created: Vec<&str> = items
        .iter()
        .map(|i| i["created_at"].as_str().unwrap())
        .collect();
    let mut sorted = created.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(created, sorted);

    // Check fields on old_active in list response.
    let old_item = items
        .iter()
        .find(|i| i["run_id"] == old_active.id.as_str())
        .unwrap();
    assert_eq!(old_item["level"], "mid");
    assert_eq!(old_item["parent_run"], f.run.as_str());
    assert_eq!(old_item["cwd"], "/work/old-active");
    assert!(old_item["usage"].is_object());
    assert!(old_item["recent_events"].is_array());

    // Run without a route omits the `level` key.
    let newest_item = items
        .iter()
        .find(|i| i["run_id"] == newest_done.id.as_str())
        .unwrap();
    assert!(newest_item.as_object().unwrap().get("level").is_none());

    // limit=0 clamps to 1 (still includes active runs, but only 1 from recent).
    let (status, clamped_zero) = get(&f.app, "/api/v1/runs?limit=0").await;
    assert_eq!(status, StatusCode::OK);
    let zero_ids: Vec<&str> = clamped_zero["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["run_id"].as_str().unwrap())
        .collect();
    assert!(zero_ids.contains(&newest_done.id.as_str()));
    assert!(!zero_ids.contains(&mid_done.id.as_str()));

    // limit=9999 clamps to 500 and succeeds.
    let (status, _) = get(&f.app, "/api/v1/runs?limit=9999").await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn get_run_carries_level_when_route_present_and_omits_when_absent() {
    let f = fx().await;
    let store = &f.handle.state().store;

    // A run with no route_decision event omits `level`.
    let no_route = run_row(&f.session, RunState::Succeeded);
    store.insert_run(&no_route).unwrap();
    let (status, body) = get(&f.app, &format!("/api/v1/runs/{}", no_route.id)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_object().unwrap().get("level").is_none());

    // Fixture run has a route_decision event with level=None -> no `level` key.
    let (status, body) = get(&f.app, &format!("/api/v1/runs/{}", f.run)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.as_object().unwrap().get("level").is_none());

    // Append a newer route_decision event with a level -> `level` is returned.
    store
        .append_event(&event(
            &f.session,
            Some(&f.run),
            EventType::RouteDecision,
            json!({"complexity": 80, "level": "high", "source": "llm"}),
            0,
        ))
        .unwrap();
    let (status, body) = get(&f.app, &format!("/api/v1/runs/{}", f.run)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["level"], "high");

    // Sessions detail and dashboard live_runs also carry `level`.
    let (status, sess) = get(&f.app, &format!("/api/v1/sessions/{}", f.session)).await;
    assert_eq!(status, StatusCode::OK);
    let sess_run = sess["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == f.run.as_str())
        .unwrap();
    assert_eq!(sess_run["level"], "high");

    let (status, dash) = get(&f.app, "/api/v1/dashboard").await;
    assert_eq!(status, StatusCode::OK);
    let dash_run = dash["live_runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == f.run.as_str())
        .unwrap();
    assert_eq!(dash_run["level"], "high");
}
