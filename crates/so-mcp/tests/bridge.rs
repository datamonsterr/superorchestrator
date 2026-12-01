#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientRequest, ProgressNotificationParam, Request,
    RequestMetaObject,
};
use rmcp::service::{NotificationContext, PeerRequestOptions, RunningService};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::json;
use so_core::proto::{DECIDER_UNREACHABLE, DEPTH_LIMIT, HarnessesView, RpcError};
use so_core::{Config, Paths};
use so_mcp::McpBridge;
use so_supervisor::{Supervisor, SupervisorClient, SupervisorHandle, SupervisorOptions};
use tempfile::TempDir;

#[derive(Clone, Default)]
struct Collector {
    progress: Arc<Mutex<Vec<ProgressNotificationParam>>>,
}

impl ClientHandler for Collector {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.progress.lock().unwrap().push(params);
    }
}

struct Fixture {
    _dir: TempDir,
    sup: SupervisorHandle,
    client: RunningService<RoleClient, Collector>,
    collector: Collector,
}

fn fixed_view() -> HarnessesView {
    HarnessesView::default()
}

async fn fixture(subagent: bool) -> Fixture {
    fixture_with(subagent, None).await
}

async fn fixture_with(subagent: bool, notice: Option<&str>) -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix("somcp-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let sock = dir.path().join("run/s.sock");
    let opts = SupervisorOptions::new(Paths::from_dir(cfg), Config::default(), sock.clone())
        .with_idle_exit(Duration::from_secs(600))
        .with_setup(|st| {
            st.router.register("list_harnesses", |_c, _p| async {
                Ok(serde_json::to_value(fixed_view()).unwrap())
            });
            st.router.register("route", |_c, _p| async {
                Err(RpcError::new(
                    DECIDER_UNREACHABLE,
                    "decider unreachable: model `m`: HTTP 503",
                ))
            });
            // Echo the params so a test can see what reached the supervisor.
            st.router.register("accept_run", |_c, p| async move {
                Ok(json!({"ok": true, "merged": p["merge"], "note": p["run"]}))
            });
            st.router.register("get_run", |_c, p| async move {
                Ok(json!({"params": p, "run_id": p["run"], "state": "succeeded", "result": "ok"}))
            });
            st.router.register("fork_agent", |_c, _p| async {
                Err(RpcError::new(DEPTH_LIMIT, "depth limit reached"))
            });
            st.router
                .register("list_agents", |_c, _p| async { Ok(json!([1, 2])) });
            st.router.register("workflow_status", |_c, _p| async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(json!({}))
            });
            st.router.register("spawn_agent", |ctx, _p| async move {
                ctx.notifier
                    .notify(
                        "event",
                        json!({"type": "progress", "run_id": "abcdefgh1234"}),
                    )
                    .await;
                Ok(json!({"run_id": "abcdefgh1234", "state": "running"}))
            });
            st.router.register("run_workflow", |ctx, _p| async move {
                // The way the supervisor reports a workflow: session events with no run.
                for (step, status) in [("build", "started"), ("build", "running")] {
                    ctx.notifier
                        .notify(
                            "event",
                            json!({"id":"e","session_id":"s","run_id":null,
                                   "ts":"2026-01-01T00:00:00Z","type":"progress",
                                   "data":{"step":step,"status":status}}),
                        )
                        .await;
                }
                Ok(json!({"id": "w1", "state": "succeeded", "result": 7}))
            });
            st.router.register("wait_agent", |ctx, p| async move {
                for step in ["a", "b"] {
                    ctx.notifier
                        .notify(
                            "event",
                            json!({"id":"e","session_id":"s","run_id":"abcdefgh1234",
                                   "ts":"2026-01-01T00:00:00Z","type":"progress",
                                   "data":{"step":step,"status":"running"}}),
                        )
                        .await;
                }
                Ok(json!({"finished": p["runs"], "updates": [], "timed_out": false}))
            });
        });
    let sup = Supervisor::start(opts).await.unwrap();
    let (sc, _) = SupervisorClient::connect_or_spawn_hello(
        &sock,
        || Ok(()),
        "test",
        "/tmp",
        None, // the subagent flag only gates the tool list
        None,
    )
    .await
    .unwrap();
    let (st, ct) = tokio::io::duplex(65536);
    let bridge = McpBridge::new(sc, subagent);
    if let Some(n) = notice {
        bridge.set_daemon_notice(n.to_string());
    }
    tokio::spawn(async move {
        let svc = bridge.serve(st).await.unwrap();
        let _ = svc.waiting().await;
    });
    let collector = Collector::default();
    let client = collector.clone().serve(ct).await.unwrap();
    Fixture {
        _dir: dir,
        sup,
        client,
        collector,
    }
}

fn text(r: &CallToolResult) -> String {
    serde_json::to_string(&r.content).unwrap()
}

#[tokio::test]
async fn daemon_build_mismatch_is_in_the_instructions() {
    use so_core::proto::HelloResult;
    let hello = |build: Option<&str>, stale| HelloResult {
        session_id: "s".into(),
        run_id: None,
        depth: 0,
        build_id: build.map(String::from),
        stale,
    };
    let me = so_core::buildinfo::build_id();
    assert_eq!(so_mcp::daemon_notice(&hello(Some(me), false)), None);
    let notice = so_mcp::daemon_notice(&hello(Some("other"), false)).unwrap();
    assert!(notice.contains("other") && notice.contains("Restart the daemon"));
    assert!(so_mcp::daemon_notice(&hello(None, false)).is_some());
    assert!(so_mcp::daemon_notice(&hello(Some(me), true)).is_some());

    let f = fixture_with(false, Some(&notice)).await;
    let text = f.client.peer_info().unwrap().instructions.clone().unwrap();
    assert!(text.contains("spawn_agent"));
    assert!(text.starts_with("WARNING: "), "{text}");
    assert!(text.contains("Restart the daemon"), "{text}");
    f.sup.shutdown().await;

    let clean = fixture(false).await;
    let text = clean
        .client
        .peer_info()
        .unwrap()
        .instructions
        .clone()
        .unwrap();
    assert!(!text.contains("WARNING"));
    clean.sup.shutdown().await;
}

#[tokio::test]
async fn server_info_and_tool_counts() {
    let f = fixture(false).await;
    let info = f.client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "superorchestrator");
    assert_eq!(
        info.server_info.as_ref().unwrap().version,
        env!("CARGO_PKG_VERSION")
    );
    assert!(
        info.instructions
            .as_deref()
            .unwrap()
            .contains("list_harnesses")
    );
    let tools = f.client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 14);
    let spawn = tools.iter().find(|t| t.name == "spawn_agent").unwrap();
    assert!(spawn.input_schema.contains_key("properties"));
    assert!(tools.iter().all(|t| t.name != "ask_parent"));
    f.sup.shutdown().await;

    let f = fixture(true).await;
    let tools = f.client.list_all_tools().await.unwrap();
    assert_eq!(tools.len(), 16);
    for n in ["report_progress", "ask_parent", "spawn_agent", "fork_agent"] {
        assert!(tools.iter().any(|t| t.name == n), "missing {n}");
    }
    f.sup.shutdown().await;
}

#[tokio::test]
async fn forwards_result_and_maps_rpc_error_to_tool_error() {
    let f = fixture(false).await;
    let r = f
        .client
        .call_tool(CallToolRequestParams::new("list_harnesses"))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    assert_eq!(
        r.structured_content,
        Some(json!({"accounts":[],"choices":[]}))
    );

    let args = json!({"run": "r0", "prompt": "x"});
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("fork_agent")
                .with_arguments(args.as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text(&r).contains("depth limit reached"));

    // An unreachable decider is a tool error that carries the message.
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("route")
                .with_arguments(json!({"task": "x"}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    assert!(text(&r).contains("decider unreachable"), "{}", text(&r));

    // Unknown tool is a protocol error.
    assert!(
        f.client
            .call_tool(CallToolRequestParams::new("ask_parent"))
            .await
            .is_err()
    );
    f.sup.shutdown().await;
}

#[tokio::test]
async fn wait_agent_streams_progress() {
    let f = fixture(false).await;
    let mut meta = RequestMetaObject::default();
    let mut params = CallToolRequestParams::new("wait_agent").with_arguments(
        json!({"runs": ["abcdefgh1234"]})
            .as_object()
            .unwrap()
            .clone(),
    );
    params.meta = Some(std::mem::take(&mut meta));
    let handle = f
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(params)),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    let resp = handle.await_response().await.unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    // Each finished run comes back as a short view from `get_run`.
    assert_eq!(
        v["structuredContent"]["finished"],
        json!([{"run_id": "abcdefgh1234", "state": "succeeded", "result": "ok"}])
    );
    assert!(v["structuredContent"].get("timed_out").is_none());
    let got = f.collector.progress.lock().unwrap().clone();
    assert!(got.len() >= 2, "got {got:?}");
    assert!(got[1].progress > got[0].progress);
    assert_eq!(
        got[0].message.as_deref(),
        Some("run abcdefgh: progress step=a status=running")
    );
    f.sup.shutdown().await;
}

#[tokio::test]
async fn wait_agent_quiet_mode_streams_progress_and_omits_it_from_updates() {
    let f = fixture(false).await;
    let mut meta = RequestMetaObject::default();
    let mut params = CallToolRequestParams::new("wait_agent").with_arguments(
        json!({"runs": ["abcdefgh1234"], "include_progress": false})
            .as_object()
            .unwrap()
            .clone(),
    );
    params.meta = Some(std::mem::take(&mut meta));
    let handle = f
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(params)),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    let resp = handle.await_response().await.unwrap();
    let v = serde_json::to_value(&resp).unwrap();
    assert_eq!(
        v["structuredContent"]["finished"],
        json!([{"run_id": "abcdefgh1234", "state": "succeeded", "result": "ok"}])
    );
    assert!(v["structuredContent"].get("updates").is_none());
    let got = f.collector.progress.lock().unwrap().clone();
    assert!(got.len() >= 2, "got {got:?}");
    assert_eq!(
        got[0].message.as_deref(),
        Some("run abcdefgh: progress step=a status=running")
    );
    f.sup.shutdown().await;
}

#[tokio::test]
async fn no_progress_without_token_and_calls_are_concurrent() {
    let f = fixture(false).await;
    let a = f.client.call_tool(
        CallToolRequestParams::new("wait_agent")
            .with_arguments(json!({"runs": ["r"]}).as_object().unwrap().clone()),
    );
    let b = f
        .client
        .call_tool(CallToolRequestParams::new("list_harnesses"));
    let (a, b) = tokio::join!(a, b);
    assert_eq!(a.unwrap().is_error, Some(false));
    assert_eq!(b.unwrap().is_error, Some(false));
    assert!(f.collector.progress.lock().unwrap().is_empty());
    f.sup.shutdown().await;
}

async fn call_with_token(f: &Fixture, name: &'static str, args: serde_json::Value) -> Value {
    let params = CallToolRequestParams::new(name).with_arguments(args.as_object().unwrap().clone());
    let handle = f
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(params)),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    serde_json::to_value(handle.await_response().await.unwrap()).unwrap()
}

use serde_json::Value;

#[tokio::test]
async fn every_schema_is_an_object_schema() {
    let f = fixture(true).await;
    for t in f.client.list_all_tools().await.unwrap() {
        assert_eq!(
            t.input_schema.get("type"),
            Some(&json!("object")),
            "{}",
            t.name
        );
    }
    f.sup.shutdown().await;
}

#[tokio::test]
async fn wait_agent_ignores_events_of_other_runs() {
    let f = fixture(false).await;
    call_with_token(&f, "wait_agent", json!({"runs": ["zzzzzzzz"]})).await;
    assert!(f.collector.progress.lock().unwrap().is_empty());
    f.sup.shutdown().await;
}

#[tokio::test]
async fn non_object_result_is_text_only() {
    let f = fixture(false).await;
    let r = f
        .client
        .call_tool(CallToolRequestParams::new("list_agents"))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    assert!(r.structured_content.is_none());
    assert!(text(&r).contains("[1,2]"));
    f.sup.shutdown().await;
}

#[tokio::test]
async fn spawn_agent_progress_only_when_waiting() {
    let f = fixture(false).await;
    call_with_token(&f, "spawn_agent", json!({"prompt": "x"})).await;
    assert!(f.collector.progress.lock().unwrap().is_empty());
    call_with_token(&f, "spawn_agent", json!({"prompt": "x", "wait": true})).await;
    assert!(!f.collector.progress.lock().unwrap().is_empty());
    f.sup.shutdown().await;
}

#[tokio::test]
async fn run_workflow_streams_the_workflows_progress() {
    let f = fixture(false).await;
    let v = call_with_token(&f, "run_workflow", json!({"script": "return 7;"})).await;
    assert_eq!(v["structuredContent"]["result"], json!(7));
    let got: Vec<String> = f
        .collector
        .progress
        .lock()
        .unwrap()
        .iter()
        .filter_map(|p| p.message.clone())
        .collect();
    assert_eq!(
        got,
        [
            "progress step=build status=started",
            "progress step=build status=running"
        ]
    );
    f.sup.shutdown().await;
}

#[tokio::test]
async fn cancelling_a_blocked_call_leaves_the_bridge_usable() {
    let f = fixture(false).await;
    let params = CallToolRequestParams::new("workflow_status")
        .with_arguments(json!({"id": "w"}).as_object().unwrap().clone());
    let handle = f
        .client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(params)),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    handle.cancel(Some("test".into())).await.unwrap();
    let r = f
        .client
        .call_tool(CallToolRequestParams::new("list_harnesses"))
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(false));
    f.sup.shutdown().await;
}

#[tokio::test]
async fn accept_merge_and_get_run_diff_reach_the_supervisor() {
    let f = fixture(false).await;
    let call = |name: &'static str, args: serde_json::Value| {
        let f = &f;
        async move {
            f.client
                .call_tool(
                    CallToolRequestParams::new(name)
                        .with_arguments(args.as_object().unwrap().clone()),
                )
                .await
                .unwrap()
        }
    };
    let r = call("accept_run", json!({"run": "r1", "merge": true})).await;
    assert_eq!(r.is_error, Some(false));
    assert_eq!(
        r.structured_content,
        Some(json!({"merged": true, "note": "r1"}))
    );
    // Verbose is the supervisor's full reply.
    let r = call(
        "get_run",
        json!({"run": "r1", "diff": true, "verbose": true}),
    )
    .await;
    assert_eq!(
        r.structured_content.unwrap()["params"],
        json!({"run": "r1", "diff": true, "verbose": true})
    );
    // The default is the short view.
    let r = call("get_run", json!({"run": "r1"})).await;
    assert_eq!(
        r.structured_content,
        Some(json!({"run_id": "r1", "state": "succeeded", "result": "ok"}))
    );
    // The schemas advertise the flags.
    let tools = f.client.list_all_tools().await.unwrap();
    for (tool, flag) in [
        ("accept_run", "merge"),
        ("get_run", "diff"),
        ("get_run", "verbose"),
        ("wait_agent", "verbose"),
    ] {
        let t = tools.iter().find(|t| t.name == tool).unwrap();
        assert!(
            serde_json::to_string(&t.input_schema)
                .unwrap()
                .contains(flag),
            "{tool} schema lacks {flag}"
        );
    }
    f.sup.shutdown().await;
}

#[tokio::test]
async fn wait_agent_default_omits_result_when_report_present_and_verbose_includes_both() {
    let dir = tempfile::Builder::new()
        .prefix("somcp-wait-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let sock = dir.path().join("run/s.sock");
    let opts = SupervisorOptions::new(Paths::from_dir(cfg), Config::default(), sock.clone())
        .with_idle_exit(Duration::from_secs(600))
        .with_setup(|st| {
            st.router.register("wait_agent", |_c, p| async move {
                Ok(json!({"finished": p["runs"], "updates": [], "timed_out": false}))
            });
            st.router.register("get_run", |_c, p| async move {
                Ok(json!({
                    "run_id": p["run"],
                    "state": "succeeded",
                    "result": "full free-text result that is omitted by default",
                    "report": {
                        "status": "done",
                        "checkpoints": [{"id": "c1", "met": true, "evidence": "ok"}],
                        "blockers": [],
                        "changed_files": ["a.rs"],
                        "source": "child"
                    }
                }))
            });
        });
    let sup = Supervisor::start(opts).await.unwrap();
    let (sc, _) =
        SupervisorClient::connect_or_spawn_hello(&sock, || Ok(()), "test", "/tmp", None, None)
            .await
            .unwrap();
    let (st, ct) = tokio::io::duplex(65536);
    let bridge = McpBridge::new(sc, false);
    tokio::spawn(async move {
        let svc = bridge.serve(st).await.unwrap();
        let _ = svc.waiting().await;
    });
    let client = Collector::default().serve(ct).await.unwrap();

    // Default wait_agent: finished entry has report (without source: child) and omits result.
    let def = client
        .call_tool(
            CallToolRequestParams::new("wait_agent")
                .with_arguments(json!({"runs": ["r1"]}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    let def_json = def.structured_content.unwrap();
    assert_eq!(def_json["finished"][0]["report"]["status"], "done");
    assert!(def_json["finished"][0]["report"].get("source").is_none());
    assert!(def_json["finished"][0].get("result").is_none());

    // verbose: true includes full result and report.
    let verb = client
        .call_tool(
            CallToolRequestParams::new("wait_agent").with_arguments(
                json!({"runs": ["r1"], "verbose": true})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    let verb_json = verb.structured_content.unwrap();
    assert_eq!(
        verb_json["finished"][0]["result"],
        "full free-text result that is omitted by default"
    );
    assert_eq!(verb_json["finished"][0]["report"]["status"], "done");

    sup.shutdown().await;
}

async fn real_fixture() -> Fixture {
    let dir = tempfile::Builder::new()
        .prefix("somcp-real-")
        .tempdir_in("/tmp")
        .unwrap();
    let cfg = dir.path().join("cfg");
    std::fs::create_dir_all(&cfg).unwrap();
    let sock = dir.path().join("run/s.sock");
    let opts = SupervisorOptions::new(Paths::from_dir(cfg), Config::default(), sock.clone())
        .with_idle_exit(Duration::from_secs(600))
        .with_setup(so_supervisor::default_handlers);
    let sup = Supervisor::start(opts).await.unwrap();
    let (sc, _) = SupervisorClient::connect_or_spawn_hello(
        &sock,
        || Ok(()),
        "test",
        dir.path().to_str().unwrap(),
        None,
        None,
    )
    .await
    .unwrap();
    let (st, ct) = tokio::io::duplex(65536);
    let bridge = McpBridge::new(sc, false);
    tokio::spawn(async move {
        let svc = bridge.serve(st).await.unwrap();
        let _ = svc.waiting().await;
    });
    let collector = Collector::default();
    let client = collector.clone().serve(ct).await.unwrap();
    Fixture {
        _dir: dir,
        sup,
        client,
        collector,
    }
}

#[tokio::test]
async fn mcp_actionable_errors_for_unknown_run_refs_and_unavailable_pins() {
    let f = real_fixture().await;

    // 1. get_run: unknown run ref
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("get_run")
                .with_arguments(json!({"run": "nonexistent"}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let t = text(&r);
    assert!(
        t.contains("run not found; use exact run_id emitted by spawn or a longer prefix"),
        "{t}"
    );
    assert!(t.contains("(code -32003)"), "{t}");

    // 2. wait_agent: unknown run ref
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("wait_agent").with_arguments(
                json!({"runs": ["nonexistent"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let t = text(&r);
    assert!(
        t.contains("run not found; use exact run_id emitted by spawn or a longer prefix"),
        "{t}"
    );
    assert!(t.contains("(code -32003)"), "{t}");

    // 3. route: unavailable pin (no matching account)
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("route").with_arguments(
                json!({"prompt": "test task", "harness": "claude"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let t = text(&r);
    assert!(
        t.contains("nothing matches the pinned `harness` with an available account: drop or relax the `harness` pin, run `superorchestrator status` for accounts and headroom, or pin `model` with a ref from `superorchestrator levels list`"),
        "{t}"
    );
    assert!(t.contains("(code -32004)"), "{t}");

    // 4. spawn_agent: account not found (pinned harness + account)
    let r = f
        .client
        .call_tool(
            CallToolRequestParams::new("spawn_agent").with_arguments(
                json!({"prompt": "test task", "harness": "claude", "account": "missing-acc"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(r.is_error, Some(true));
    let t = text(&r);
    assert!(
        t.contains("account not found: `missing-acc`: run `superorchestrator account list` for configured accounts, or drop the `account` pin"),
        "{t}"
    );
    assert!(t.contains("(code -32003)"), "{t}");

    f.sup.shutdown().await;
}
